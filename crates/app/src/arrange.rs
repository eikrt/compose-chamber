//! Track view: every track as a lane on a timeline, with its segments as blocks to
//! move, stretch, split, join and copy.

use crate::clips::Waves;
use crate::doc::Doc;
use crate::pianoroll::{PianoRoll, RollEvent, snap_tick};
use cc_score::{Command, Composition, Id, Note, Segment, Tick};
use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

const HEAD_W: f32 = 150.0;
const RULER_H: f32 = 22.0;
/// The strip under the ruler that shows the form of the piece.
const BAND_H: f32 = 22.0;
const LANE_H: f32 = 64.0;
const EDGE: f32 = 7.0;
/// Side of the square handles of a segment's fades.
const HANDLE: f32 = 9.0;
/// Thickness of the scroll bars along the bottom and the right.
pub(crate) const BAR_W: f32 = 14.0;

/// A scroll bar: a thumb as long as the part in view, dragged to move the view. A
/// press beside the thumb brings it under the pointer first.
pub(crate) fn scroll_bar(ui: &Ui, painter: &egui::Painter, id: egui::Id, track: Rect, across: bool, view: f32, room: f32, scroll: &mut f32) {
    let axis = if across { 0 } else { 1 };
    let response = ui.interact(track, id, Sense::click_and_drag());
    let long = track.size()[axis];
    let thumb = (long * view / (view + room.max(0.0))).clamp(24.0_f32.min(long), long);
    let travel = long - thumb;
    if room > 0.0 && travel > 0.0 {
        let at = |scroll: f32| track.min[axis] + scroll / room * travel;
        if let Some(p) = response.interact_pointer_pos().filter(|_| response.drag_started() || response.clicked()) {
            if !(at(*scroll)..=at(*scroll) + thumb).contains(&p[axis]) {
                *scroll = (p[axis] - thumb / 2.0 - track.min[axis]) / travel * room;
            }
        }
        if response.dragged() {
            *scroll += response.drag_delta()[axis] / travel * room;
        }
        *scroll = scroll.clamp(0.0, room);
    }
    painter.rect_filled(track, 0.0, Color32::from_gray(22));
    let start = track.min[axis] + if room > 0.0 { *scroll / room * travel } else { 0.0 };
    let mut knob = track.shrink(3.0);
    knob.min[axis] = start + 1.0;
    knob.max[axis] = start + thumb - 1.0;
    let gray = if room <= 0.0 { 44 } else if response.dragged() { 150 } else if response.hovered() { 120 } else { 90 };
    painter.rect_filled(knob, 4.0, Color32::from_gray(gray));
}

enum Drag {
    /// `grab` is how far into the segment it was taken hold of.
    Move { segment: Id, grab: Tick, last: (Tick, usize) },
    Resize { segment: Id, last: Tick },
    /// A fade's handle, taken hold of with the pointer at the x `from`.
    Fade { segment: Id, out: bool, from: f32, last: Tick },
}

/// Where the last frame drew the lanes.
#[derive(Clone, Copy)]
pub struct Geom {
    pub lanes: Rect,
    pub px_per_tick: f64,
    pub scroll: Vec2,
}

impl Geom {
    pub fn x(&self, tick: Tick) -> f32 {
        self.lanes.left() + (tick as f64 * self.px_per_tick) as f32 - self.scroll.x
    }

    pub fn tick(&self, x: f32) -> Tick {
        ((x - self.lanes.left() + self.scroll.x) as f64 / self.px_per_tick).round() as Tick
    }

    pub fn lane_top(&self, track: usize) -> f32 {
        self.lanes.top() + track as f32 * LANE_H - self.scroll.y
    }

    fn lane_at(&self, y: f32) -> usize {
        ((y - self.lanes.top() + self.scroll.y) / LANE_H).floor().max(0.0) as usize
    }

    /// One pass of a segment on its lane.
    pub fn block(&self, track: usize, start: Tick, len: Tick) -> Rect {
        let top = self.lane_top(track);
        Rect::from_min_max(pos2(self.x(start), top + 3.0), pos2(self.x(start + len), top + LANE_H - 3.0))
    }
}

/// The handles of the fades of a segment of recorded sound: squares in the upper
/// corners of its block, the fade in's first. Each sits where its fade meets the
/// sound at full level, so with no fade it is in the corner itself.
fn fade_handles(g: &Geom, track: usize, seg: &Segment) -> Option<[Rect; 2]> {
    seg.audio.as_ref()?;
    let (left, right) = (g.x(seg.start), g.x(seg.end()));
    if right - left < 3.0 * HANDLE {
        return None;
    }
    let (fade_in, fade_out) = seg.fades();
    let square = |x: f32| Rect::from_min_size(pos2(x.clamp(left, right - HANDLE), g.lane_top(track) + 3.0), Vec2::splat(HANDLE));
    Some([square(g.x(seg.start + fade_in) - HANDLE / 2.0), square(g.x(seg.end() - fade_out) - HANDLE / 2.0)])
}

/// The fade handle of a segment at a point, if any: false for the fade in, true for
/// the fade out.
fn fade_handle_at(g: &Geom, track: usize, seg: &Segment, p: Pos2) -> Option<bool> {
    let handles = fade_handles(g, track, seg)?;
    let on = handles.map(|h| h.expand(2.0).contains(p));
    let off = handles.map(|h| (p.x - h.center().x).abs());
    match on {
        // Where the two are on top of each other, each is taken from its own side.
        [true, true] if off[0] == off[1] => Some(p.x >= handles[0].center().x),
        [true, true] => Some(off[1] < off[0]),
        [true, false] => Some(false),
        [false, true] => Some(true),
        _ => None,
    }
}

pub struct Arrange {
    pub px_per_tick: f64,
    scroll: Vec2,
    drag: Option<Drag>,
    /// The segment a context menu is open for.
    menu: Option<Id>,
    /// The pass of that segment the menu was opened on.
    menu_pass: u32,
    /// The segment being copy-stretched: its passes follow the pointer until a click.
    stretch: Option<Id>,
    pub geom: Option<Geom>,
}

impl Default for Arrange {
    fn default() -> Self {
        Arrange { px_per_tick: 0.03, scroll: Vec2::ZERO, drag: None, menu: None, menu_pass: 0, stretch: None, geom: None }
    }
}

/// Sections of one name share a colour.
fn section_color(name: &str) -> Color32 {
    const HUES: [(u8, u8, u8); 8] =
        [(96, 140, 200), (200, 140, 80), (110, 175, 120), (185, 115, 180), (200, 185, 90), (100, 175, 185), (205, 120, 120), (150, 150, 200)];
    let hash = name.to_lowercase().bytes().fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
    let (r, g, b) = HUES[hash % HUES.len()];
    Color32::from_rgb(r, g, b)
}

fn lane_color(track: usize) -> Color32 {
    const HUES: [(u8, u8, u8); 6] = [(70, 130, 200), (200, 130, 60), (90, 170, 110), (180, 100, 180), (200, 180, 70), (90, 170, 180)];
    let (r, g, b) = HUES[track % HUES.len()];
    Color32::from_rgb(r, g, b)
}

/// Snap to the bar line, or to the snap grid when `fine`.
fn snapped(comp: &Composition, tick: Tick, fine: Option<Tick>) -> Tick {
    match fine {
        Some(grid) => snap_tick(comp, tick, grid, false),
        None => {
            let (bar, start, sig) = comp.meter().bar_at(tick.max(0));
            if tick - start < sig.bar_ticks() / 2 { start } else { comp.meter().bar_start(bar + 1) }
        }
    }
}

// ---- segment operations, also used by the toolbar ----

/// Labels to offer for a segment: the names in the form, or the usual ones without a form.
pub fn label_choices(comp: &Composition) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for section in comp.sections() {
        if !names.contains(&section.name) {
            names.push(section.name.clone());
        }
    }
    if names.is_empty() {
        names = ["Intro", "A", "B", "C", "Bridge", "Outro"].map(String::from).to_vec();
    }
    names
}

/// Whether a segment can be unlinked: any can that is not unlinked already.
pub fn can_unlink(comp: &Composition, segment: Id) -> bool {
    comp.segment(segment).is_some_and(|s| !s.free)
}

/// Whether a segment has been unlinked.
pub fn is_free(comp: &Composition, segment: Id) -> bool {
    comp.segment(segment).is_some_and(|s| s.free)
}

/// Cut a segment loose from its linked copies and from the form. It keeps the notes,
/// length, place and repeats it has, and from then on they are its own.
pub fn unlink(doc: &mut Doc, segment: Id) -> bool {
    let Some(seg) = doc.comp().segment(segment) else { return false };
    let mut commands = Vec::new();
    if seg.link.is_some() {
        commands.push(Command::SetLink { segment, link: None });
    }
    commands.push(Command::SetFree { segment, free: true });
    doc.apply(Command::Batch { label: "Unlink segment".into(), commands })
}

/// Unlink one pass of a repeated segment: the pass becomes an unlinked segment of its
/// own, with the passes before and after it still one linked piece of music around
/// it. Returns the segment that is the pass.
pub fn unlink_pass(doc: &mut Doc, segment: Id, pass: u32) -> Option<Id> {
    let comp = doc.comp();
    let (track, _) = comp.locate_segment(segment)?;
    let seg = comp.segment(segment)?.clone();
    if seg.repeats == 0 {
        return unlink(doc, segment).then_some(segment);
    }
    let pass = pass.min(seg.repeats);
    let track = comp.tracks()[track].id;
    let at = |pass: u32| seg.start + pass as Tick * seg.len;
    let fresh = || seg.notes().iter().map(|n| Note { id: Id::NEW, ..*n }).collect::<Vec<Note>>();
    let mut tail = Segment::new(seg.name.clone(), at(pass + 1), seg.len);
    tail.audio = seg.audio.clone();
    tail.repeats = seg.repeats.saturating_sub(pass + 1);
    tail.free = seg.free;
    let mut commands = Vec::new();
    let id = if pass == 0 {
        // The segment itself is the pass; the rest goes on after it.
        commands.push(Command::SetSegment { segment, name: None, len: None, repeats: Some(0) });
        if seg.link.is_some() {
            commands.push(Command::SetLink { segment, link: None });
        }
        commands.push(Command::SetFree { segment, free: true });
        tail.link = seg.link;
        if seg.link.is_none() {
            tail = tail.with_notes(fresh());
        }
        segment
    } else {
        let link = seg.link.unwrap_or(seg.id);
        if seg.link.is_none() && pass < seg.repeats {
            commands.push(Command::SetLink { segment, link: Some(link) });
        }
        commands.push(Command::SetSegment { segment, name: None, len: None, repeats: Some(pass - 1) });
        let mut own = Segment::new(seg.name.clone(), at(pass), seg.len).with_notes(fresh());
        own.audio = seg.audio.clone();
        own.free = true;
        commands.push(Command::AddSegment { track, segment: own });
        // Joining the link gives the rest the segment's notes.
        tail.link = Some(link);
        comp.next_id()
    };
    if pass < seg.repeats {
        commands.push(Command::AddSegment { track, segment: tail });
    }
    doc.apply(Command::Batch { label: "Unlink pass".into(), commands }).then_some(id)
}

/// Give an unlinked segment back to the form. If its track has another segment with
/// its label, it joins that one and takes over its music.
pub fn relink(doc: &mut Doc, segment: Id) -> bool {
    let comp = doc.comp();
    let Some((track, _)) = comp.locate_segment(segment) else { return false };
    let Some(seg) = comp.segment(segment) else { return false };
    let alike = |s: &&std::sync::Arc<Segment>| s.id != segment && !s.free && crate::form::same_labels(&s.name, &seg.name);
    let others = comp.tracks()[track].segments();
    let other = others.iter().filter(alike).find(|s| s.link.is_some()).or_else(|| others.iter().find(alike));
    let mut commands = vec![Command::SetFree { segment, free: false }];
    if let Some(other) = other {
        let link = other.link.unwrap_or(other.id);
        if other.link.is_none() {
            commands.push(Command::SetLink { segment: other.id, link: Some(link) });
        }
        commands.push(Command::SetLink { segment, link: Some(link) });
    }
    crate::form::apply_placed(doc, Some(Command::Batch { label: "Relink segment".into(), commands }))
}

/// Give a segment a label such as "A" or "Intro".
pub fn set_label(doc: &mut Doc, segment: Id, label: &str) -> bool {
    // With a form, the label also says where the segment goes.
    crate::form::apply_placed(doc, Some(Command::SetSegment { segment, name: Some(label.to_string()), len: None, repeats: None }))
}

/// Whether a segment has a label among its labels.
pub fn has_label(comp: &Composition, segment: Id, label: &str) -> bool {
    comp.segment(segment).is_some_and(|s| crate::form::labelled(&s.name, label))
}

/// Add a label to those a segment has, or take it away if it is one of them. Words of
/// its name that are no labels to pick (see [`label_choices`]) make way for an added one.
pub fn toggle_label(doc: &mut Doc, segment: Id, label: &str) -> bool {
    use crate::form::{labels, same};
    let Some(seg) = doc.comp().segment(segment) else { return false };
    let mut kept: Vec<&str> = labels(&seg.name).filter(|l| !same(l, label)).collect();
    if !has_label(doc.comp(), segment, label) {
        let choices = label_choices(doc.comp());
        kept.retain(|l| choices.iter().any(|c| same(c, l)));
        kept.push(label);
    }
    let name = kept.join(" ");
    set_label(doc, segment, &name)
}

/// A menu of the labels to pick, each ticked if the segment has it. It stays open, to
/// tick several.
pub fn label_menu(ui: &mut Ui, doc: &mut Doc, segment: Id) {
    for name in label_choices(doc.comp()) {
        let mut on = has_label(doc.comp(), segment, &name);
        if ui.checkbox(&mut on, &name).changed() {
            toggle_label(doc, segment, &name);
        }
    }
}

/// Cut the segment in two at the play cursor.
pub fn split(doc: &mut Doc, segment: Id, cursor: Tick) -> bool {
    doc.apply(Command::SplitSegment { segment, at: cursor })
}

/// Put a copy straight after the segment. Returns the copy's id.
pub fn duplicate(doc: &mut Doc, segment: Id) -> Option<Id> {
    let comp = doc.comp();
    let (track, _) = comp.locate_segment(segment)?;
    let seg = comp.segment(segment)?;
    let notes: Vec<Note> = seg.notes().iter().map(|n| Note { id: Id::NEW, ..*n }).collect();
    let mut copy = Segment::new(seg.name.clone(), seg.end(), seg.len).with_notes(notes);
    copy.repeats = seg.repeats;
    copy.audio = seg.audio.clone();
    (copy.fade_in, copy.fade_out) = (seg.fade_in, seg.fade_out);
    let id = comp.next_id();
    let track = comp.tracks()[track].id;
    let cmd = Command::AddSegment { track, segment: copy };
    doc.apply(Command::Batch { label: "Duplicate segment".into(), commands: vec![cmd] }).then_some(id)
}

/// Merge the segment with the next one on its track.
pub fn join_next(doc: &mut Doc, segment: Id) -> bool {
    let comp = doc.comp();
    let Some((track, index)) = comp.locate_segment(segment) else { return false };
    match comp.tracks()[track].segments().get(index + 1) {
        Some(next) => doc.apply(Command::JoinSegments { first: segment, second: next.id }),
        None => false,
    }
}

impl Arrange {
    /// Start a copy stretch: from now the segment repeats as far as the pointer is,
    /// in whole passes, until a click (or the end of a drag) settles it or Escape
    /// gives it up.
    pub fn copy_stretch(&mut self, doc: &mut Doc, segment: Id) {
        doc.begin_gesture();
        self.stretch = Some(segment);
    }

    /// Show the lanes. `cursor` is the play position in ticks. Returns a segment that
    /// was double-clicked, to be opened in an editor.
    pub fn ui(&mut self, ui: &mut Ui, doc: &mut Doc, roll: &mut PianoRoll, waves: &Waves, cursor: f64, playing: bool, out: &mut Vec<RollEvent>) -> Option<Id> {
        let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        // The lanes, with a scroll bar under them and one to their right.
        let rect = Rect::from_min_max(response.rect.min, (response.rect.max - Vec2::splat(BAR_W)).max(response.rect.min));
        let comp = doc.comp().clone();
        let lanes = Rect::from_min_max(pos2(rect.left() + HEAD_W, rect.top() + RULER_H + BAND_H), rect.max);
        let spans = comp.section_spans();
        let tracks = comp.tracks();
        let mut open = None;

        // ---- view ----
        let pointer = ui.input(|i| i.pointer.interact_pos());
        if response.hovered() {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta(), i.zoom_delta()));
            if zoom != 1.0 {
                // Keep the tick under the pointer in place.
                let x = pointer.map_or(0.0, |p| p.x - lanes.left());
                let tick = (x + self.scroll.x) as f64 / self.px_per_tick;
                self.px_per_tick = (self.px_per_tick * zoom as f64).clamp(0.002, 0.5);
                self.scroll.x = (tick * self.px_per_tick) as f32 - x;
            }
            self.scroll -= scroll;
        }
        let bar_len = comp.meter().sig_at(0).bar_ticks();
        let end = comp.end() + 16 * bar_len;
        let cursor_x = (cursor * self.px_per_tick) as f32;
        if playing && (cursor_x < self.scroll.x || cursor_x > self.scroll.x + lanes.width() - 40.0) {
            self.scroll.x = cursor_x - 40.0;
        }
        let room = vec2((end as f64 * self.px_per_tick) as f32 - lanes.width(), (tracks.len() + 1) as f32 * LANE_H - lanes.height());
        self.scroll = self.scroll.clamp(Vec2::ZERO, room.max(Vec2::ZERO));
        painter.rect_filled(response.rect, 0.0, Color32::from_gray(22));
        let along = Rect::from_min_max(pos2(lanes.left(), rect.bottom()), pos2(lanes.right(), response.rect.bottom()));
        scroll_bar(ui, &painter, response.id.with("time"), along, true, lanes.width(), room.x, &mut self.scroll.x);
        let down = Rect::from_min_max(pos2(rect.right(), lanes.top()), pos2(response.rect.right(), lanes.bottom()));
        scroll_bar(ui, &painter, response.id.with("tracks"), down, false, lanes.height(), room.y, &mut self.scroll.y);
        let g = Geom { lanes, px_per_tick: self.px_per_tick, scroll: self.scroll };
        self.geom = Some(g);

        // ---- paint ----
        painter.rect_filled(rect, 0.0, Color32::from_gray(28));
        let lane_painter = painter.with_clip_rect(lanes);
        let time_painter = painter.with_clip_rect(rect.with_min_x(lanes.left()));
        for ti in 0..tracks.len() {
            let top = g.lane_top(ti);
            let lane = Rect::from_min_max(pos2(lanes.left(), top), pos2(lanes.right(), top + LANE_H));
            lane_painter.rect_filled(lane, 0.0, Color32::from_gray(if ti % 2 == 0 { 36 } else { 32 }));
        }
        // Bar lines, numbered as densely as fits.
        let (first_bar, ..) = comp.meter().bar_at(g.tick(lanes.left()).max(0));
        let every = ((50.0 / (bar_len as f64 * self.px_per_tick)).ceil() as i64).max(1);
        let mut bar = first_bar;
        loop {
            let x = g.x(comp.meter().bar_start(bar));
            if x > lanes.right() {
                break;
            }
            let strong = bar % every == 0;
            time_painter.vline(x, rect.y_range(), Stroke::new(1.0, Color32::from_gray(if strong { 70 } else { 46 })));
            if strong {
                let at = pos2(x + 4.0, rect.top() + RULER_H / 2.0);
                time_painter.text(at, Align2::LEFT_CENTER, (bar + 1).to_string(), FontId::proportional(12.0), Color32::from_gray(170));
            }
            bar += 1;
        }
        // The form: a block per section under the ruler, and its edges down the lanes.
        let band_top = rect.top() + RULER_H;
        if spans.is_empty() {
            let hint = "No structure yet: type a form in the toolbar, such as  Intro A:4 B A:2 Outro";
            time_painter.text(pos2(lanes.left() + 6.0, band_top + BAND_H / 2.0), Align2::LEFT_CENTER, hint, FontId::proportional(12.0), Color32::from_gray(110));
        }
        for span in &spans {
            let block = Rect::from_min_max(pos2(g.x(span.start), band_top + 1.0), pos2(g.x(span.end) - 1.0, band_top + BAND_H - 2.0));
            if block.right() < lanes.left() || block.left() > lanes.right() {
                continue;
            }
            let color = section_color(&span.section.name);
            time_painter.rect_filled(block, 3.0, color.gamma_multiply(0.8));
            time_painter.with_clip_rect(block.intersect(rect.with_min_x(lanes.left()))).text(
                block.left_center() + vec2(5.0, 0.0),
                Align2::LEFT_CENTER,
                if span.section.times > 1 { format!("{} ×{}", span.section.name, span.section.times) } else { span.section.name.clone() },
                FontId::proportional(12.0),
                Color32::from_gray(15),
            );
            lane_painter.vline(block.left(), lanes.y_range(), Stroke::new(1.5, color.gamma_multiply(0.7)));
            lane_painter.vline(g.x(span.end), lanes.y_range(), Stroke::new(1.5, color.gamma_multiply(0.7)));
        }
        // The first segment of each linked group. The others are copies of it, and
        // look like the later passes of a repeated segment: the same music again.
        let mut firsts: std::collections::HashMap<Id, (Tick, Id)> = std::collections::HashMap::new();
        for seg in tracks.iter().flat_map(|t| t.segments()) {
            if let Some(link) = seg.link {
                let at = firsts.entry(link).or_insert((seg.start, seg.id));
                if (seg.start, seg.id.0) < (at.0, at.1.0) {
                    *at = (seg.start, seg.id);
                }
            }
        }
        for (ti, track) in tracks.iter().enumerate() {
            let color = lane_color(ti);
            for seg in track.segments() {
                let linked_copy = seg.link.is_some_and(|link| firsts.get(&link).is_some_and(|(_, first)| *first != seg.id));
                for pass in 0..=seg.repeats as Tick {
                    let copy = linked_copy || pass > 0;
                    let block = g.block(ti, seg.start + pass * seg.len, seg.len);
                    if block.right() < lanes.left() {
                        continue;
                    }
                    if block.left() > lanes.right() {
                        break;
                    }
                    let selected = roll.segment == Some(seg.id);
                    let fill = color.gamma_multiply(if copy { 0.3 } else if selected { 0.95 } else { 0.65 });
                    lane_painter.rect_filled(block, 4.0, fill);
                    if selected && pass == 0 {
                        lane_painter.rect_stroke(block, 4.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Inside);
                    }
                    // The notes in miniature.
                    let notes = seg.notes();
                    let (lo, hi) = notes.iter().fold((127u8, 0u8), |(lo, hi), n| (lo.min(n.pitch), hi.max(n.pitch)));
                    let span = (hi.saturating_sub(lo)).max(11) as f32;
                    let inner = block.shrink2(vec2(0.0, 15.0)).translate(vec2(0.0, 6.0));
                    let ink = if copy { Color32::from_black_alpha(70) } else { Color32::from_black_alpha(150) };
                    if let Some(clip) = &seg.audio {
                        // The sound's outline, a column a pixel.
                        let clipped = lane_painter.with_clip_rect(block.intersect(lanes));
                        let tempo = comp.tempo();
                        let from = tempo.tick_to_secs(seg.start + pass * seg.len) - clip.offset;
                        let secs = |x: f32| tempo.tick_to_secs(g.tick(x)) - from;
                        match waves.get(&clip.file) {
                            Some(wave) => {
                                let mid = inner.center().y;
                                let mut x = block.left().max(lanes.left()).floor();
                                let mut t = secs(x);
                                while x < block.right().min(lanes.right()) {
                                    let next = secs(x + 1.0);
                                    if let Some(peak) = wave.peak(t, next) {
                                        let gain = seg.fade_gain(g.tick(x) - seg.start);
                                        let half = (peak.min(1.0) * gain * inner.height() / 2.0).max(0.5);
                                        clipped.vline(x + 0.5, mid - half..=mid + half, Stroke::new(1.0, ink));
                                    }
                                    (x, t) = (x + 1.0, next);
                                }
                            }
                            None => {
                                clipped.text(inner.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER, format!("{} is missing", clip.file), FontId::proportional(12.0), ink);
                            }
                        }
                    }
                    for n in notes.iter().take(4000).filter(|n| n.start < seg.len) {
                        let y = inner.bottom() - (n.pitch.saturating_sub(lo)) as f32 / span * inner.height();
                        let x0 = g.x(seg.start + pass * seg.len + n.start);
                        let x1 = g.x(seg.start + pass * seg.len + n.end().min(seg.len)).max(x0 + 1.5);
                        lane_painter.with_clip_rect(block.intersect(lanes)).hline(x0..=x1, y, Stroke::new(1.5, ink));
                    }
                    if !copy && (seg.link.is_some() || seg.repeats > 0) {
                        // Two rings in the corner: this music is heard again, in the
                        // dimmed passes and linked copies after it.
                        let clipped = lane_painter.with_clip_rect(block.intersect(lanes));
                        let at = block.right_top() + vec2(-15.0, 9.0);
                        for dx in [0.0, 5.0] {
                            clipped.circle_stroke(at + vec2(dx, 0.0), 4.0, Stroke::new(1.5, Color32::from_gray(15)));
                        }
                    }
                    if pass == 0 && !seg.name.is_empty() {
                        // The label, on a tag in the colour its name has in the form.
                        let clipped = lane_painter.with_clip_rect(block.intersect(lanes));
                        // A name that is a section's as a whole is one label; otherwise each word is.
                        let whole = comp.sections().iter().any(|s| crate::form::same(&s.name, &seg.name));
                        let words: Vec<&str> = if whole { vec![seg.name.trim()] } else { crate::form::labels(&seg.name).collect() };
                        let mut at = block.left_top() + vec2(3.0, 2.0);
                        for word in words {
                            let text = clipped.layout_no_wrap(word.to_string(), FontId::proportional(12.0), Color32::from_gray(15));
                            let tag = Rect::from_min_size(at, text.size() + vec2(8.0, 2.0));
                            clipped.rect_filled(tag, 3.0, section_color(word));
                            clipped.galley(tag.min + vec2(4.0, 1.0), text, Color32::from_gray(15));
                            at.x = tag.right() + 2.0;
                        }
                    }
                }
                // The fades: what they take away is shaded, under a line that is the
                // level. Their handles show while the pointer is on the segment.
                let Some(handles) = fade_handles(&g, ti, seg) else { continue };
                let whole = g.block(ti, seg.start, seg.span());
                let (fade_in, fade_out) = seg.fades();
                for (from, to) in [(seg.start, seg.start + fade_in), (seg.end() - fade_out, seg.end())] {
                    let (x0, x1) = (g.x(from).max(lanes.left()).floor(), g.x(to).min(lanes.right()));
                    if to == from || x1 <= x0 {
                        continue;
                    }
                    let level = |x: f32| whole.bottom() - seg.fade_gain(g.tick(x) - seg.start) * whole.height();
                    let mut line = Vec::new();
                    let mut x = x0;
                    while x <= x1 {
                        lane_painter.vline(x + 0.5, whole.top()..=level(x + 0.5), Stroke::new(1.0, Color32::from_black_alpha(70)));
                        line.push(pos2(x + 0.5, level(x + 0.5)));
                        x += 1.0;
                    }
                    lane_painter.add(egui::Shape::line(line, Stroke::new(1.0, Color32::from_white_alpha(170))));
                }
                let held = match self.drag {
                    Some(Drag::Fade { segment, out, .. }) if segment == seg.id => Some(out),
                    _ => None,
                };
                let over = self.drag.is_none() && response.hovered() && pointer.is_some_and(|p| lanes.contains(p) && whole.contains(p));
                if over || held.is_some() {
                    for (out, handle) in handles.into_iter().enumerate() {
                        let lit = held == Some(out == 1) || (over && pointer.and_then(|p| fade_handle_at(&g, ti, seg, p)) == Some(out == 1));
                        lane_painter.rect_filled(handle, 2.0, if lit { Color32::WHITE } else { Color32::from_gray(215) });
                        lane_painter.rect_stroke(handle, 2.0, Stroke::new(1.0, Color32::from_gray(15)), StrokeKind::Inside);
                    }
                }
                if let Some(out) = held {
                    // How long the fade being pulled is, beside its handle.
                    let (from, to) = if out { (seg.end() - fade_out, seg.end()) } else { (seg.start, seg.start + fade_in) };
                    let secs = comp.tempo().tick_to_secs(to) - comp.tempo().tick_to_secs(from);
                    let handle = handles[out as usize];
                    let (at, align) = if out { (handle.left_bottom() + vec2(-3.0, 2.0), Align2::RIGHT_TOP) } else { (handle.right_bottom() + vec2(3.0, 2.0), Align2::LEFT_TOP) };
                    let text = format!("Fade {} {secs:.2} s", if out { "out" } else { "in" });
                    let text = lane_painter.layout_no_wrap(text, FontId::proportional(12.0), Color32::WHITE);
                    let at = align.anchor_size(at, text.size()).min;
                    lane_painter.rect_filled(Rect::from_min_size(at, text.size()).expand(2.0), 3.0, Color32::from_black_alpha(190));
                    lane_painter.galley(at, text, Color32::WHITE);
                }
            }
        }
        let heads = painter.with_clip_rect(Rect::from_min_max(pos2(rect.left(), lanes.top()), pos2(lanes.left(), rect.bottom())));
        let button = |ti: usize, slot: usize| {
            let top = g.lane_top(ti);
            Rect::from_min_size(pos2(rect.left() + 10.0 + slot as f32 * 26.0, top + 34.0), vec2(22.0, 20.0))
        };
        for (ti, track) in tracks.iter().enumerate() {
            let top = g.lane_top(ti);
            let head = Rect::from_min_max(pos2(rect.left(), top), pos2(lanes.left(), top + LANE_H)).shrink(2.0);
            heads.rect_filled(head, 3.0, Color32::from_gray(46));
            heads.rect_filled(Rect::from_min_size(head.min, vec2(4.0, head.height())), 2.0, lane_color(ti));
            heads.with_clip_rect(head).text(head.min + vec2(10.0, 6.0), Align2::LEFT_TOP, &track.name, FontId::proportional(14.0), Color32::from_gray(220));
            for (slot, (label, on, lit)) in [("M", track.mute, Color32::from_rgb(220, 150, 50)), ("S", track.solo, Color32::from_rgb(90, 190, 120))].into_iter().enumerate() {
                let r = button(ti, slot);
                heads.rect_filled(r, 3.0, if on { lit } else { Color32::from_gray(64) });
                heads.text(r.center(), Align2::CENTER_CENTER, label, FontId::proportional(12.0), if on { Color32::BLACK } else { Color32::from_gray(200) });
            }
        }
        if cursor_x >= self.scroll.x {
            let x = lanes.left() + cursor_x - self.scroll.x;
            time_painter.vline(x, rect.y_range(), Stroke::new(1.5, Color32::from_rgb(255, 90, 70)));
        }

        // ---- edit ----
        // The segment under a point, and whether the point is on its right edge.
        let hit = |p: Pos2| {
            if !lanes.contains(p) {
                return None;
            }
            let ti = g.lane_at(p.y);
            let track = tracks.get(ti)?;
            track.segments().iter().rev().find_map(|seg| {
                let block = g.block(ti, seg.start, seg.len);
                block.contains(p).then(|| (seg.clone(), p.x >= block.right() - EDGE.min(block.width() / 3.0)))
            })
        };
        // The fade handle under a point: its segment, and whether it is the fade out's.
        let fade_hit = |p: Pos2| {
            if !lanes.contains(p) {
                return None;
            }
            let ti = g.lane_at(p.y);
            tracks.get(ti)?.segments().iter().rev().find_map(|seg| Some((seg.clone(), fade_handle_at(&g, ti, seg, p)?)))
        };
        let (pressed, down, fine) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.modifiers.shift));
        let fine = fine.then_some(if roll.snap > 1 { roll.snap } else { 1 });
        if let Some(p) = pointer.filter(|_| response.hovered() && self.drag.is_none()) {
            if fade_hit(p).is_some() {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            } else if let Some((_, edge)) = hit(p) {
                ui.ctx().set_cursor_icon(if edge { CursorIcon::ResizeHorizontal } else { CursorIcon::Grab });
            }
        }

        // A copy stretch has the pointer until it is settled.
        let mut pressed = pressed;
        if let Some(id) = self.stretch {
            let (cancel, hover, released) = ui.input(|i| (i.key_pressed(egui::Key::Escape) || i.pointer.secondary_pressed(), i.pointer.latest_pos(), i.pointer.primary_released()));
            match doc.base().segment(id).cloned() {
                Some(seg) if !cancel => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    if let Some(p) = hover {
                        let passes = ((g.tick(p.x) - seg.start) as f64 / seg.len as f64).round().clamp(1.0, 10_000.0) as u32;
                        if doc.comp().segment(id).is_some_and(|now| now.repeats != passes - 1) {
                            doc.gesture(&Command::SetSegment { segment: id, name: None, len: None, repeats: Some(passes - 1) });
                        }
                    }
                    // Letting go settles it: after a click, or after pulling the end
                    // along with the button held.
                    pressed = false;
                    if released {
                        doc.end_gesture();
                        self.stretch = None;
                    }
                }
                _ => {
                    doc.cancel_gesture();
                    self.stretch = None;
                }
            }
        }

        if pressed && response.hovered() {
            if let Some(p) = pointer {
                if let Some((seg, out)) = fade_hit(p) {
                    roll.open(Some(seg.id));
                    doc.begin_gesture();
                    let (fade_in, fade_out) = seg.fades();
                    self.drag = Some(Drag::Fade { segment: seg.id, out, from: p.x, last: if out { fade_out } else { fade_in } });
                } else if let Some((seg, edge)) = hit(p) {
                    roll.open(Some(seg.id));
                    doc.begin_gesture();
                    self.drag = Some(if edge {
                        Drag::Resize { segment: seg.id, last: seg.len }
                    } else {
                        let lane = g.lane_at(p.y);
                        Drag::Move { segment: seg.id, grab: g.tick(p.x) - seg.start, last: (seg.start, lane) }
                    });
                } else if p.x < lanes.left() && p.y >= lanes.top() {
                    let ti = g.lane_at(p.y);
                    if let Some(track) = tracks.get(ti) {
                        let (mute, solo) = (button(ti, 0).contains(p), button(ti, 1).contains(p));
                        if mute || solo {
                            doc.apply(Command::SetTrack {
                                track: track.id,
                                name: None,
                                instrument: None,
                                gain: None,
                                pan: None,
                                mute: mute.then_some(!track.mute),
                                solo: solo.then_some(!track.solo),
                            });
                        }
                    }
                } else if p.y >= band_top && p.y < lanes.top() && p.x >= lanes.left() {
                    // A section's block takes the cursor to its start.
                    let tick = g.tick(p.x);
                    if let Some(span) = spans.iter().find(|s| (s.start..s.end).contains(&tick)) {
                        out.push(RollEvent::Seek(span.start));
                    }
                } else if p.y < band_top && p.x >= lanes.left() {
                    out.push(RollEvent::Seek(snapped(&comp, g.tick(p.x), fine.or(Some(roll.snap.max(1)))).max(0)));
                }
            }
        }
        if let (true, Some(drag), Some(p)) = (down, &mut self.drag, pointer) {
            match drag {
                Drag::Move { segment, grab, last } => {
                    let start = snapped(&comp, g.tick(p.x) - *grab, fine).max(0);
                    let lane = g.lane_at(p.y).min(tracks.len().saturating_sub(1));
                    if (start, lane) != *last {
                        *last = (start, lane);
                        let track = tracks.get(lane).map(|t| t.id);
                        doc.gesture(&Command::MoveSegment { segment: *segment, start, track });
                    }
                }
                Drag::Fade { segment, out, from, last } => {
                    if let Some(seg) = doc.base().segment(*segment) {
                        // As far as the pointer has gone, whatever the grid: a fade is
                        // a matter of the ear, not of the bar.
                        let pulled = ((p.x - *from) as f64 / g.px_per_tick).round() as Tick;
                        let (fade_in, fade_out) = seg.fades();
                        let fade = if *out { fade_out - pulled } else { fade_in + pulled }.clamp(0, seg.span());
                        if fade != *last {
                            *last = fade;
                            let (out, segment) = (*out, *segment);
                            doc.gesture(&Command::SetFade { segment, fade_in: (!out).then_some(fade), fade_out: out.then_some(fade) });
                        }
                    }
                }
                Drag::Resize { segment, last } => {
                    if let Some(seg) = doc.base().segment(*segment) {
                        let end = snapped(&comp, g.tick(p.x), fine);
                        let least = fine.unwrap_or(comp.meter().sig_at(seg.start).beat_ticks());
                        let len = (end - seg.start).max(least);
                        if len != *last {
                            *last = len;
                            doc.gesture(&Command::SetSegment { segment: *segment, name: None, len: Some(len), repeats: None });
                        }
                    }
                }
            }
        }
        if !down && self.drag.take().is_some() {
            doc.end_gesture();
        }

        if response.double_clicked() {
            if let Some(p) = pointer {
                match hit(p) {
                    Some((seg, _)) => open = Some(seg.id),
                    None if lanes.contains(p) => {
                        // An empty stretch of lane: a new segment filling the section
                        // there, or four bars from this bar outside the form.
                        if let Some(track) = tracks.get(g.lane_at(p.y)) {
                            let tick = g.tick(p.x).max(0);
                            let (bar, bar_start, _) = comp.meter().bar_at(tick);
                            let (name, start, len) = match spans.iter().find(|s| (s.start..s.end).contains(&tick)) {
                                Some(span) => (format!("{} {}", track.name, span.section.name), span.start, span.end - span.start),
                                None => (track.name.clone(), bar_start, comp.meter().bar_start(bar + 4) - bar_start),
                            };
                            let id = comp.next_id();
                            let segment = Segment::new(name, start, len);
                            if doc.apply(Command::AddSegment { track: track.id, segment }) {
                                roll.open(Some(id));
                            }
                        }
                    }
                    None => {}
                }
            }
        }

        if response.secondary_clicked() {
            // Any pass of a segment opens its menu, and the menu knows which pass it was.
            let on_pass = response.interact_pointer_pos().filter(|p| lanes.contains(*p)).and_then(|p| {
                let tick = g.tick(p.x);
                tracks.get(g.lane_at(p.y))?.segments().iter().rev().find_map(|seg| {
                    let pass = (tick - seg.start).div_euclid(seg.len);
                    (0..=seg.repeats as Tick).contains(&pass).then_some((seg.id, pass as u32))
                })
            });
            self.menu = on_pass.map(|(id, _)| id);
            self.menu_pass = on_pass.map_or(0, |(_, pass)| pass);
            if let Some(id) = self.menu {
                roll.open(Some(id));
            }
        }
        if let Some(id) = self.menu.filter(|id| comp.segment(*id).is_some()) {
            response.context_menu(|ui| {
                if ui.button("Open").clicked() {
                    open = Some(id);
                }
                let repeated = comp.segment(id).is_some_and(|s| s.repeats > 0);
                if repeated && ui.button("Unlink this pass").on_hover_text("Make this one pass a segment of its own, to edit apart from the others").clicked() {
                    if let Some(own) = unlink_pass(doc, id, self.menu_pass) {
                        roll.open(Some(own));
                    }
                }
                let whole = if repeated { "Unlink all passes" } else { "Unlink" };
                if can_unlink(&comp, id) && ui.button(whole).on_hover_text("Edit this segment on its own: no longer a linked copy, and left alone by the form").clicked() {
                    unlink(doc, id);
                }
                if is_free(&comp, id) && ui.button("Relink").on_hover_text("Let the form place this segment again; it takes the music of the others with its label").clicked() {
                    relink(doc, id);
                }
                let stay = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
                egui::containers::menu::SubMenuButton::new("Label as").config(stay).ui(ui, |ui| label_menu(ui, doc, id));
                if ui.button("Split at cursor").clicked() {
                    split(doc, id, cursor as Tick);
                }
                if ui.button("Copy stretch").on_hover_text("Loop it: move or drag the pointer as far as it should repeat, then click or let go. Escape gives it up").clicked() {
                    self.copy_stretch(doc, id);
                }
                if ui.button("Duplicate").clicked() {
                    if let Some(copy) = duplicate(doc, id) {
                        roll.open(Some(copy));
                    }
                }
                if comp.segment(id).is_some_and(|s| s.fades() != (0, 0)) && ui.button("Remove fades").clicked() {
                    doc.apply(Command::SetFade { segment: id, fade_in: Some(0), fade_out: Some(0) });
                }
                if ui.button("Join with next").clicked() {
                    join_next(doc, id);
                }
                if ui.button("Delete").clicked() {
                    doc.apply(Command::RemoveSegment { segment: id });
                }
            });
        }

        if !ui.ctx().egui_wants_keyboard_input() {
            let delete = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Delete));
            if let (true, Some(id)) = (delete, roll.segment) {
                doc.apply(Command::RemoveSegment { segment: id });
            }
        }
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_score::{Instrument, PPQ, Track};
    use egui::{Event, Modifiers, PointerButton, RawInput};

    const BAR: Tick = 4 * PPQ;

    /// Drives the track view without a window.
    struct Rig {
        ctx: egui::Context,
        view: Arrange,
        roll: PianoRoll,
        doc: Doc,
        out: Vec<RollEvent>,
        opened: Option<Id>,
        time: f64,
    }

    impl Rig {
        /// Two tracks; the first has a two-bar segment from bar 1 with one note.
        fn new() -> Rig {
            let seg = Segment::new("a", 0, 2 * BAR).with_notes(vec![Note::new(BAR, PPQ, 60, 100)]);
            let mut comp = Composition::default();
            for track in [Track::new("one", Instrument::None).with_segment(seg), Track::new("two", Instrument::None)] {
                comp = Command::AddTrack { track, index: None }.apply(&comp).unwrap();
            }
            let mut rig = Rig {
                ctx: egui::Context::default(),
                view: Arrange::default(),
                roll: PianoRoll::default(),
                doc: Doc::new(comp),
                out: Vec::new(),
                opened: None,
                time: 0.0,
            };
            rig.frame(vec![]);
            rig.frame(vec![]);
            rig
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 600.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (view, roll, doc, out, opened) = (&mut self.view, &mut self.roll, &mut self.doc, &mut self.out, &mut self.opened);
            let mut output = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    if let Some(id) = view.ui(ui, doc, roll, &Waves::default(), 0.0, false, out) {
                        *opened = Some(id);
                    }
                });
            });
            output.textures_delta.clear();
        }

        /// A point on a lane at a tick.
        fn at(&self, track: usize, tick: Tick) -> Pos2 {
            let g = self.view.geom.unwrap();
            pos2(g.x(tick), g.lane_top(track) + LANE_H / 2.0)
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(from)]);
            self.frame(vec![button(from, true)]);
            for i in 1..=6 {
                self.frame(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 6.0))]);
            }
            self.frame(vec![button(to, false)]);
            self.frame(vec![]);
        }

        /// `(track index, start, length)` of every segment.
        fn segments(&self) -> Vec<(usize, Tick, Tick)> {
            let comp = self.doc.comp();
            comp.tracks().iter().enumerate().flat_map(|(i, t)| t.segments().iter().map(move |s| (i, s.start, s.len))).collect()
        }

        fn undo_steps(&self) -> usize {
            let mut h = self.doc.history().clone();
            let mut n = 0;
            while h.undo() {
                n += 1;
            }
            n
        }
    }

    #[test]
    fn dragging_a_segment_moves_it_by_bars_and_between_tracks() {
        let mut rig = Rig::new();
        // Taken a little into the block, dropped a bit past bar 3 on the other lane.
        let (from, to) = (rig.at(0, PPQ), rig.at(1, 2 * BAR + PPQ + 100));
        rig.drag(from, to);
        assert_eq!(rig.segments(), [(1, 2 * BAR, 2 * BAR)]);
        assert_eq!(rig.undo_steps(), 1);
        assert!(rig.roll.segment.is_some(), "the segment taken hold of is the open one");
        // Its notes came along.
        let seg = rig.doc.comp().segment(rig.roll.segment.unwrap()).unwrap();
        assert_eq!(seg.notes().len(), 1);
    }

    #[test]
    fn dragging_the_right_edge_changes_the_length() {
        let mut rig = Rig::new();
        let from = rig.at(0, 2 * BAR) - vec2(2.0, 0.0);
        let to = rig.at(0, 3 * BAR + 30);
        rig.drag(from, to);
        assert_eq!(rig.segments(), [(0, 0, 3 * BAR)]);
    }

    #[test]
    fn the_upper_corners_of_recorded_sound_pull_its_fades() {
        let mut rig = Rig::new();
        let track = rig.doc.comp().tracks()[1].id;
        let id = rig.doc.comp().next_id();
        let take = Segment::new("take", BAR, 4 * BAR).with_audio(cc_score::AudioClip::new("take.wav"));
        assert!(rig.doc.apply(Command::AddSegment { track, segment: take }));
        rig.frame(vec![]);
        let fades = |rig: &Rig| rig.doc.comp().segment(id).unwrap().fades();
        let near = |got: Tick, want: Tick| assert!((got - want).abs() <= 40, "{got} vs {want}");
        let top = rig.view.geom.unwrap().lane_top(1) + 3.0 + HANDLE / 2.0;
        // The left corner, pulled a bar into the block.
        let corner = pos2(rig.at(1, BAR).x + 3.0, top);
        rig.drag(corner, corner + vec2(rig.at(1, 2 * BAR).x - rig.at(1, BAR).x, 20.0));
        near(fades(&rig).0, BAR);
        assert_eq!(fades(&rig).1, 0);
        // The right corner, pulled half a bar back; then the fade in's handle is
        // where that fade ends, and goes back past the corner to nothing.
        let corner = pos2(rig.at(1, 5 * BAR).x - 3.0, top);
        rig.drag(corner, corner - vec2(rig.at(1, BAR).x - rig.at(1, BAR / 2).x, 0.0));
        near(fades(&rig).1, BAR / 2);
        near(fades(&rig).0, BAR);
        let handle = pos2(rig.at(1, 2 * BAR).x, top);
        rig.drag(handle, handle - vec2(400.0, 0.0));
        assert_eq!(fades(&rig).0, 0);
        // The segment stayed where and as long as it was; each pull is one step.
        assert_eq!(rig.segments(), [(0, 0, 2 * BAR), (1, BAR, 4 * BAR)]);
        assert_eq!(rig.undo_steps(), 4);
        // Notes have no fades to take hold of: their corner moves the segment.
        let corner = pos2(rig.at(0, 0).x + 3.0, rig.view.geom.unwrap().lane_top(0) + 3.0 + HANDLE / 2.0);
        rig.drag(corner, corner + vec2(rig.at(0, BAR).x - rig.at(0, 0).x, 0.0));
        assert_eq!(rig.segments()[0], (0, BAR, 2 * BAR));
    }

    #[test]
    fn a_copy_stretch_repeats_the_segment_as_far_as_the_pointer() {
        let mut rig = Rig::new();
        let id = rig.doc.comp().tracks()[0].segments()[0].id;
        rig.view.copy_stretch(&mut rig.doc, id);
        // The pointer a little short of bar 9: four passes of two bars.
        let p = rig.at(0, 8 * BAR - 200);
        rig.frame(vec![Event::PointerMoved(rig.at(0, 5 * BAR))]);
        rig.frame(vec![Event::PointerMoved(p)]);
        assert_eq!(rig.doc.comp().segment(id).unwrap().repeats, 3);
        // A click settles it and does nothing else; the length is as it was.
        rig.drag(p, p);
        rig.frame(vec![Event::PointerMoved(rig.at(0, 2 * BAR))]);
        assert_eq!(rig.doc.comp().segment(id).unwrap().repeats, 3);
        assert_eq!(rig.segments(), [(0, 0, 2 * BAR)]);
        assert_eq!(rig.undo_steps(), 1);
        // The end can as well be dragged out: it follows until the button is let go.
        rig.view.copy_stretch(&mut rig.doc, id);
        rig.drag(rig.at(0, 8 * BAR) - vec2(2.0, 0.0), rig.at(0, 12 * BAR + 100));
        assert_eq!(rig.doc.comp().segment(id).unwrap().repeats, 5);
        assert!(rig.view.stretch.is_none() && rig.view.drag.is_none());
        assert_eq!(rig.segments(), [(0, 0, 2 * BAR)]);
        assert_eq!(rig.undo_steps(), 2);
        assert!(rig.doc.apply(Command::SetSegment { segment: id, name: None, len: None, repeats: Some(3) }));
        rig.doc.undo();
        rig.doc.undo();
        // Escape puts it back as it was.
        rig.view.copy_stretch(&mut rig.doc, id);
        rig.frame(vec![Event::PointerMoved(rig.at(0, 12 * BAR))]);
        assert_eq!(rig.doc.comp().segment(id).unwrap().repeats, 5);
        rig.frame(vec![Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert_eq!(rig.doc.comp().segment(id).unwrap().repeats, 3);
        assert_eq!(rig.undo_steps(), 1);
    }

    #[test]
    fn double_click_in_a_section_makes_a_segment_that_fills_it() {
        let mut rig = Rig::new();
        let form = vec![cc_score::Section::new("Intro", 2), cc_score::Section::new("A", 6)];
        rig.doc.apply(Command::SetStructure { sections: form });
        rig.frame(vec![]);
        // Twice on the second track, somewhere in A.
        let p = rig.at(1, 5 * BAR + 100);
        for _ in 0..2 {
            let button = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            rig.frame(vec![Event::PointerMoved(p), button(true)]);
            rig.frame(vec![button(false)]);
        }
        rig.frame(vec![]);
        assert_eq!(rig.segments(), [(0, 0, 2 * BAR), (1, 2 * BAR, 6 * BAR)]);
        assert_eq!(rig.doc.comp().tracks()[1].segments()[0].name, "two A");
    }

    #[test]
    fn the_scroll_bar_moves_the_view_and_edits_nothing() {
        let mut rig = Rig::new();
        let before = rig.segments();
        // Along the bottom, from the thumb at the left end towards the right.
        rig.drag(pos2(HEAD_W + 10.0, 593.0), pos2(HEAD_W + 200.0, 593.0));
        let scrolled = rig.view.scroll.x;
        assert!(scrolled > 0.0);
        // A press far along the bar brings the view there.
        rig.drag(pos2(1300.0, 593.0), pos2(1300.0, 593.0));
        assert!(rig.view.scroll.x > scrolled);
        assert_eq!(rig.segments(), before);
        assert_eq!(rig.undo_steps(), 0);
    }

    #[test]
    fn labels_come_from_the_form() {
        let mut rig = Rig::new();
        assert_eq!(label_choices(rig.doc.comp())[..2], ["Intro", "A"]);
        let form = ["Verse", "Chorus", "Verse"].map(|n| cc_score::Section::new(n, 4)).to_vec();
        rig.doc.apply(Command::SetStructure { sections: form });
        assert_eq!(label_choices(rig.doc.comp()), ["Verse", "Chorus"]);
        let id = rig.doc.comp().tracks()[0].segments()[0].id;
        assert!(set_label(&mut rig.doc, id, "Chorus"));
        assert_eq!(rig.doc.comp().segment(id).unwrap().name, "Chorus");
        // Another label is added to the first, and taken away again.
        assert!(toggle_label(&mut rig.doc, id, "Verse"));
        assert_eq!(rig.doc.comp().segment(id).unwrap().name, "Chorus Verse");
        assert!(has_label(rig.doc.comp(), id, "verse") && has_label(rig.doc.comp(), id, "Chorus"));
        assert!(toggle_label(&mut rig.doc, id, "chorus"));
        assert_eq!(rig.doc.comp().segment(id).unwrap().name, "Verse");
        // A name that is no label makes way for one.
        assert!(set_label(&mut rig.doc, id, "take 3"));
        assert!(toggle_label(&mut rig.doc, id, "Chorus"));
        assert_eq!(rig.doc.comp().segment(id).unwrap().name, "Chorus");
    }

    #[test]
    fn split_duplicate_and_join() {
        let mut rig = Rig::new();
        let id = rig.doc.comp().tracks()[0].segments()[0].id;
        assert!(split(&mut rig.doc, id, BAR));
        assert_eq!(rig.segments(), [(0, 0, BAR), (0, BAR, BAR)]);
        assert!(join_next(&mut rig.doc, id));
        assert_eq!(rig.segments(), [(0, 0, 2 * BAR)]);
        let copy = duplicate(&mut rig.doc, id).unwrap();
        assert_eq!(rig.segments(), [(0, 0, 2 * BAR), (0, 2 * BAR, 2 * BAR)]);
        let copied = rig.doc.comp().segment(copy).unwrap();
        assert_eq!(copied.notes().len(), 1);
        assert_ne!(copied.notes()[0].id, rig.doc.comp().segment(id).unwrap().notes()[0].id);
    }
}
