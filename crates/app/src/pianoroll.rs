//! Piano roll: draw, move, resize, select, copy, velocity lane, snap, zoom, scrollbars.

use crate::doc::Doc;
use cc_score::{Command, Composition, Id, Note, PPQ, Quantize, Segment, Tick, quantize_tick};
use eframe::egui::{self};
use egui::{
    Align2, Color32, CursorIcon, Event, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke,
    StrokeKind, Ui, pos2, vec2,
};
use std::collections::{HashMap, HashSet};

const KEYS_W: f32 = 52.0;
const RULER_H: f32 = 22.0;
const VEL_H: f32 = 84.0;
const EDGE: f32 = 6.0;
/// Scrollbar thickness.
const BAR: f32 = 12.0;
/// Shortest scrollbar thumb.
const THUMB_MIN: f32 = 18.0;

pub const SNAPS: &[(&str, Tick)] = &[
    ("1/1", PPQ * 4),
    ("1/2", PPQ * 2),
    ("1/4", PPQ),
    ("1/8", PPQ / 2),
    ("1/16", PPQ / 4),
    ("1/32", PPQ / 8),
    ("1/8 triplet", PPQ / 3),
    ("1/16 triplet", PPQ / 6),
    ("Off", 1),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Draw,
}

/// What the roll asks of the application.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RollEvent {
    Seek(Tick),
    /// Sound a note briefly.
    Audition { pitch: u8, vel: u8 },
    /// Keyboard strip pressed and released.
    KeyDown(u8),
    KeyUp(u8),
}

enum Drag {
    Draw { start: Tick, pitch: u8, press_x: f32, stretched: bool },
    Move { grab_tick: f64, grab_pitch: i32, grabbed: Note, originals: Vec<Note>, copy: bool, last: (Tick, i32) },
    Resize { grabbed: Note, originals: Vec<Note> },
    /// Rubber band from `from` (tick, y in the roll); `live` once the pointer has left `press`.
    Band { from: (f64, f32), keep: HashSet<Id>, press: Pos2, live: bool },
    Velocity { changed: HashMap<Id, u8>, last_x: f32 },
    Scrub,
    Keys { pitch: u8 },
    /// Horizontal scrollbar thumb; the scrollable range is frozen while dragging.
    HScroll { grab: f32, lo: f64, hi: f64 },
    /// Vertical scrollbar thumb.
    VScroll { grab: f32 },
}

/// One scrollbar: a track in pixels showing `view` out of `span` units.
#[derive(Clone, Copy)]
struct Bar {
    track: (f32, f32),
    view: f64,
    span: f64,
}

impl Bar {
    fn track_len(&self) -> f32 {
        self.track.1 - self.track.0
    }

    fn thumb_len(&self) -> f32 {
        let len = self.track_len();
        if self.span <= 0.0 {
            return len;
        }
        (len * (self.view / self.span) as f32).clamp(THUMB_MIN.min(len), len)
    }

    /// Pixel extent of the thumb when the view starts `offset` units into the span.
    fn thumb(&self, offset: f64) -> (f32, f32) {
        let (travel, room) = (self.track_len() - self.thumb_len(), self.span - self.view);
        let at = if room > 0.0 { travel * (offset / room).clamp(0.0, 1.0) as f32 } else { 0.0 };
        (self.track.0 + at, self.track.0 + at + self.thumb_len())
    }

    /// Offset into the span that puts the thumb's leading edge at `pos`.
    fn offset(&self, pos: f32) -> f64 {
        let (travel, room) = (self.track_len() - self.thumb_len(), self.span - self.view);
        if travel <= 0.0 || room <= 0.0 {
            return 0.0;
        }
        ((pos - self.track.0) / travel).clamp(0.0, 1.0) as f64 * room
    }

    /// Where in the thumb a press at `pos` holds it; a press on the bare track
    /// takes the thumb by its middle, so that it jumps to the pointer.
    fn grab(&self, offset: f64, pos: f32) -> f32 {
        let (a, b) = self.thumb(offset);
        if (a..=b).contains(&pos) { pos - a } else { (b - a) / 2.0 }
    }
}

/// Screen layout and the mapping between pixels and (tick, pitch).
#[derive(Clone, Copy, Debug)]
pub struct Geom {
    pub grid: Rect,
    pub ruler: Rect,
    pub keys: Rect,
    pub vel: Rect,
    pub hbar: Rect,
    pub vbar: Rect,
    px_per_tick: f64,
    key_h: f32,
    scroll_tick: f64,
    top_row: f32,
}

impl Geom {
    pub fn x(&self, tick: f64) -> f32 {
        self.grid.left() + ((tick - self.scroll_tick) * self.px_per_tick) as f32
    }

    pub fn tick(&self, x: f32) -> f64 {
        self.scroll_tick + (x - self.grid.left()) as f64 / self.px_per_tick
    }

    /// Top edge of a pitch's row.
    pub fn y(&self, pitch: u8) -> f32 {
        self.grid.top() + (127.0 - pitch as f32 - self.top_row) * self.key_h
    }

    pub fn pitch(&self, y: f32) -> i32 {
        127 - ((y - self.grid.top()) / self.key_h + self.top_row).floor() as i32
    }

    fn vel_y(&self, vel: u8) -> f32 {
        self.vel.bottom() - 2.0 - (self.vel.height() - 8.0) * vel as f32 / 127.0
    }

    fn vel_at(&self, y: f32) -> u8 {
        let v = (self.vel.bottom() - 2.0 - y) / (self.vel.height() - 8.0) * 127.0;
        v.round().clamp(1.0, 127.0) as u8
    }

    fn note_rect(&self, seg_start: Tick, n: &Note) -> Rect {
        let x0 = self.x((seg_start + n.start) as f64);
        let x1 = self.x((seg_start + n.end()) as f64).max(x0 + 2.0);
        let y = self.y(n.pitch);
        Rect::from_min_max(pos2(x0, y + 1.0), pos2(x1, y + self.key_h))
    }
}

pub struct PianoRoll {
    /// The segment being edited.
    pub segment: Option<Id>,
    pub selection: HashSet<Id>,
    pub tool: Tool,
    /// Grid size in ticks; 1 is off.
    pub snap: Tick,
    pub follow: bool,
    pub px_per_tick: f64,
    pub key_h: f32,
    scroll_tick: f64,
    top_row: f32,
    drag: Option<Drag>,
    clipboard: Vec<Note>,
    last_len: Tick,
    last_vel: u8,
    seen_revision: u64,
    framed: Option<Id>,
    /// Layout of the last frame.
    pub geom: Option<Geom>,
}

impl Default for PianoRoll {
    fn default() -> Self {
        PianoRoll {
            segment: None,
            selection: HashSet::new(),
            tool: Tool::Draw,
            snap: PPQ / 4,
            follow: true,
            px_per_tick: 0.1,
            key_h: 14.0,
            scroll_tick: 0.0,
            top_row: 127.0 - 84.0,
            drag: None,
            clipboard: Vec::new(),
            last_len: PPQ,
            last_vel: 100,
            seen_revision: u64::MAX,
            framed: None,
            geom: None,
        }
    }
}

/// Snap an absolute tick to the grid, which restarts at every bar line.
pub fn snap_tick(comp: &Composition, tick: Tick, grid: Tick, floor: bool) -> Tick {
    if grid <= 1 {
        return tick;
    }
    let (_, start, sig) = comp.meter().bar_at(tick);
    let rel = tick - start;
    let snapped = if floor { rel.div_euclid(grid) * grid } else { quantize_tick(rel, grid) };
    start + snapped.min(sig.bar_ticks())
}

fn is_black(pitch: i32) -> bool {
    matches!(pitch.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

fn note_color(vel: u8, selected: bool) -> Color32 {
    let t = vel as f32 / 127.0;
    if selected {
        Color32::from_rgb((200.0 + 55.0 * t) as u8, (150.0 + 60.0 * t) as u8, 60)
    } else {
        Color32::from_rgb((40.0 + 50.0 * t) as u8, (90.0 + 110.0 * t) as u8, (130.0 + 110.0 * t) as u8)
    }
}

impl PianoRoll {
    /// Edit another segment (or none).
    pub fn open(&mut self, segment: Option<Id>) {
        if self.segment != segment {
            self.segment = segment;
            self.selection.clear();
            self.drag = None;
        }
    }

    /// Start over on a new document, keeping tool, snap and zoom.
    pub fn reset(&mut self, segment: Option<Id>) {
        *self = PianoRoll {
            segment,
            tool: self.tool,
            snap: self.snap,
            follow: self.follow,
            px_per_tick: self.px_per_tick,
            key_h: self.key_h,
            ..PianoRoll::default()
        };
    }

    /// Scroll so that the segment's notes are in view.
    fn frame_segment(&mut self, seg: &Segment, grid: Rect) {
        let rows = grid.height() / self.key_h;
        let (lo, hi) = seg
            .notes()
            .iter()
            .fold((127u8, 0u8), |(lo, hi), n| (lo.min(n.pitch), hi.max(n.pitch)));
        let centre = if lo <= hi { (lo as f32 + hi as f32) / 2.0 } else { 66.0 };
        self.top_row = 127.0 - centre - rows / 2.0 + 0.5;
        self.scroll_tick = seg.start as f64 - 20.0 / self.px_per_tick;
    }

    fn clamp_view(&mut self, grid: Rect) {
        self.px_per_tick = self.px_per_tick.clamp(0.002, 2.0);
        self.key_h = self.key_h.clamp(5.0, 40.0);
        let rows = grid.height() / self.key_h;
        self.top_row = self.top_row.clamp(0.0, (128.0 - rows).max(0.0));
        self.scroll_tick = self.scroll_tick.max(-40.0 / self.px_per_tick);
    }

    fn geom(&self, rect: Rect) -> Geom {
        let grid = Rect::from_min_max(
            pos2(rect.left() + KEYS_W, rect.top() + RULER_H),
            pos2(
                (rect.right() - BAR).max(rect.left() + KEYS_W + 20.0),
                (rect.bottom() - VEL_H - BAR).max(rect.top() + RULER_H + 20.0),
            ),
        );
        let vel_bottom = (rect.bottom() - BAR).max(grid.bottom());
        Geom {
            grid,
            ruler: Rect::from_min_max(pos2(grid.left(), rect.top()), pos2(grid.right(), grid.top())),
            keys: Rect::from_min_max(pos2(rect.left(), grid.top()), pos2(grid.left(), grid.bottom())),
            vel: Rect::from_min_max(pos2(grid.left(), grid.bottom()), pos2(grid.right(), vel_bottom)),
            hbar: Rect::from_min_max(pos2(grid.left(), vel_bottom), pos2(grid.right(), rect.bottom())),
            vbar: Rect::from_min_max(pos2(grid.right(), grid.top()), pos2(rect.right(), grid.bottom())),
            px_per_tick: self.px_per_tick,
            key_h: self.key_h,
            scroll_tick: self.scroll_tick,
            top_row: self.top_row,
        }
    }

    /// The horizontal scrollbar and the tick its span starts at. The span covers
    /// the piece plus half a view of room, and whatever is in view beyond that.
    fn h_bar(&self, g: &Geom, content_end: Tick) -> (Bar, f64) {
        let view = g.grid.width() as f64 / self.px_per_tick;
        let (lo, hi) = match self.drag {
            Some(Drag::HScroll { lo, hi, .. }) => (lo, hi),
            _ => {
                let lo = (-40.0 / self.px_per_tick).min(self.scroll_tick);
                (lo, (content_end as f64 + view / 2.0).max(self.scroll_tick + view))
            }
        };
        (Bar { track: (g.hbar.left(), g.hbar.right()), view, span: hi - lo }, lo)
    }

    /// The vertical scrollbar, in key rows.
    fn v_bar(&self, g: &Geom) -> Bar {
        Bar { track: (g.vbar.top(), g.vbar.bottom()), view: (g.grid.height() / self.key_h) as f64, span: 128.0 }
    }

    fn selected_notes(&self, seg: &Segment) -> Vec<Note> {
        seg.notes().iter().filter(|n| self.selection.contains(&n.id)).copied().collect()
    }

    /// Wrap a note edit so the segment grows (to a bar line) to hold every note.
    pub fn growing(base: &Composition, seg_id: Id, cmd: Command) -> Command {
        let Ok(after) = cmd.apply(base) else { return cmd };
        let Some(seg) = after.segment(seg_id) else { return cmd };
        let end = seg.notes().iter().map(|n| n.end()).max().unwrap_or(0);
        if end <= seg.len {
            return cmd;
        }
        let len = after.meter().next_bar_start(seg.start + end) - seg.start;
        Command::Batch {
            label: cmd.label(),
            commands: vec![cmd, Command::SetSegment { segment: seg_id, name: None, len: Some(len), repeats: None }],
        }
    }

    pub fn delete_selection(&mut self, doc: &mut Doc) {
        let Some(seg) = self.segment else { return };
        if self.selection.is_empty() {
            return;
        }
        let ids: Vec<Id> = self.selection.drain().collect();
        doc.apply(Command::RemoveNotes { segment: seg, ids });
    }

    pub fn copy(&mut self, doc: &Doc) {
        let Some(seg) = self.segment.and_then(|id| doc.comp().segment(id)) else { return };
        let notes = self.selected_notes(seg);
        if let Some(first) = notes.iter().map(|n| n.start).min() {
            self.clipboard = notes.into_iter().map(|n| Note { id: Id::NEW, ..n.shifted(-first, 0) }).collect();
        }
    }

    /// Paste the clipboard at an absolute tick and select the new notes.
    pub fn paste(&mut self, doc: &mut Doc, at: Tick) {
        let Some(seg) = self.segment.and_then(|id| doc.comp().segment(id)) else { return };
        if self.clipboard.is_empty() {
            return;
        }
        let seg_id = seg.id;
        let offset = (snap_tick(doc.comp(), at, self.snap, true) - seg.start).max(0);
        let notes: Vec<Note> = self.clipboard.iter().map(|n| n.shifted(offset, 0)).collect();
        let first = doc.comp().next_id().0;
        let count = notes.len() as u64;
        let cmd = Self::growing(doc.comp(), seg_id, Command::AddNotes { segment: seg_id, notes });
        if doc.apply(Command::Batch { label: "Paste".into(), commands: vec![cmd] }) {
            self.selection = (first..first + count).map(Id).collect();
        }
    }

    pub fn select_all(&mut self, doc: &Doc) {
        if let Some(seg) = self.segment.and_then(|id| doc.comp().segment(id)) {
            self.selection = seg.notes().iter().map(|n| n.id).collect();
        }
    }

    /// Quantize the selection (or everything) to the snap grid.
    pub fn quantize(&mut self, doc: &mut Doc) {
        let Some(seg) = self.segment else { return };
        if self.snap > 1 {
            let ids = self.selection.iter().copied().collect();
            doc.apply(Command::Quantize { segment: seg, ids, settings: Quantize::grid(self.snap) });
        }
    }

    fn nudge(&mut self, doc: &mut Doc, dt: Tick, semitones: i32) {
        let Some(seg) = self.segment.and_then(|id| doc.comp().segment(id)) else { return };
        let notes = self.selected_notes(seg);
        if notes.is_empty() {
            return;
        }
        let dt = dt.max(-notes.iter().map(|n| n.start).min().unwrap_or(0));
        let lo = notes.iter().map(|n| n.pitch as i32).min().unwrap_or(0);
        let hi = notes.iter().map(|n| n.pitch as i32).max().unwrap_or(0);
        let semitones = semitones.clamp(-lo, 127 - hi);
        if dt == 0 && semitones == 0 {
            return;
        }
        let seg_id = seg.id;
        let notes = notes.iter().map(|n| n.shifted(dt, semitones)).collect();
        let cmd = Self::growing(doc.comp(), seg_id, Command::ChangeNotes { segment: seg_id, notes });
        doc.apply(Command::Batch { label: "Nudge notes".into(), commands: vec![cmd] });
    }

    /// Editing keys shared by the piano roll and the staff view.
    pub fn keyboard(&mut self, ui: &Ui, doc: &mut Doc, cursor: Tick) {
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let (mut copy, mut cut, mut paste) = (false, false, false);
        ui.input(|i| {
            for e in &i.events {
                match e {
                    Event::Copy => copy = true,
                    Event::Cut => cut = true,
                    Event::Paste(_) => paste = true,
                    _ => {}
                }
            }
        });
        if copy || cut {
            self.copy(doc);
            if !self.clipboard.is_empty() {
                // The window system hands a paste on only when its clipboard holds text.
                ui.ctx().copy_text("notes".into());
            }
        }
        if cut {
            self.delete_selection(doc);
        }
        if paste {
            self.paste(doc, cursor);
        }
        let key = |m: Modifiers, k: Key| ui.input_mut(|i| i.consume_key(m, k));
        if key(Modifiers::COMMAND, Key::A) {
            self.select_all(doc);
        }
        if key(Modifiers::NONE, Key::Delete) || key(Modifiers::NONE, Key::Backspace) {
            self.delete_selection(doc);
        }
        if key(Modifiers::NONE, Key::Escape) {
            if self.drag.take().is_some() {
                doc.cancel_gesture();
            } else {
                self.selection.clear();
            }
        }
        if key(Modifiers::NONE, Key::Q) {
            self.quantize(doc);
        }
        if key(Modifiers::NONE, Key::S) {
            self.tool = Tool::Select;
        }
        if key(Modifiers::NONE, Key::D) {
            self.tool = Tool::Draw;
        }
        let step = if self.snap > 1 { self.snap } else { 10 };
        for (m, k, dt, dp) in [
            (Modifiers::NONE, Key::ArrowLeft, -step, 0),
            (Modifiers::NONE, Key::ArrowRight, step, 0),
            (Modifiers::NONE, Key::ArrowUp, 0, 1),
            (Modifiers::NONE, Key::ArrowDown, 0, -1),
            (Modifiers::SHIFT, Key::ArrowUp, 0, 12),
            (Modifiers::SHIFT, Key::ArrowDown, 0, -12),
        ] {
            if key(m, k) {
                self.nudge(doc, dt, dp);
            }
        }
    }

    fn hit(&self, g: &Geom, seg: &Segment, pos: Pos2) -> Option<(Note, bool)> {
        seg.notes().iter().rev().find_map(|n| {
            let r = g.note_rect(seg.start, n);
            r.contains(pos).then(|| (*n, pos.x >= r.right() - EDGE.min(r.width() / 3.0)))
        })
    }

    /// Show the roll. `cursor` is the play position in ticks.
    pub fn ui(&mut self, ui: &mut Ui, doc: &mut Doc, cursor: f64, playing: bool, out: &mut Vec<RollEvent>) {
        let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let rect = response.rect;
        let Some(seg_id) = self.segment.filter(|id| doc.comp().segment(*id).is_some()) else {
            self.segment = None;
            self.geom = None;
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Add a track, then pick a segment to edit",
                FontId::proportional(16.0),
                ui.visuals().weak_text_color(),
            );
            return;
        };

        if self.seen_revision != doc.revision {
            self.seen_revision = doc.revision;
            let seg = doc.comp().segment(seg_id).unwrap();
            let live: HashSet<Id> = seg.notes().iter().map(|n| n.id).collect();
            self.selection.retain(|id| live.contains(id));
        }
        if self.framed != Some(seg_id) {
            self.framed = Some(seg_id);
            let grid = self.geom(rect).grid;
            let seg = doc.comp().segment(seg_id).unwrap().clone();
            self.frame_segment(&seg, grid);
        }

        // Scroll and zoom.
        let hover = response.hover_pos();
        if let Some(pos) = hover {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta(), i.zoom_delta()));
            if zoom != 1.0 {
                let g = self.geom(rect);
                let anchor = g.tick(pos.x);
                self.px_per_tick = (self.px_per_tick * zoom as f64).clamp(0.002, 2.0);
                self.scroll_tick = anchor - (pos.x - g.grid.left()) as f64 / self.px_per_tick;
            }
            self.scroll_tick -= scroll.x as f64 / self.px_per_tick;
            self.top_row -= scroll.y / self.key_h;
        }

        // Scrollbars.
        let content_end = doc.comp().end();
        let (pressed, pointer) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.interact_pos()));
        if let Some(pos) = pointer {
            let g = self.geom(rect);
            if pressed && response.hovered() && self.drag.is_none() {
                if g.hbar.contains(pos) {
                    let (bar, lo) = self.h_bar(&g, content_end);
                    let grab = bar.grab(self.scroll_tick - lo, pos.x);
                    self.drag = Some(Drag::HScroll { grab, lo, hi: lo + bar.span });
                } else if g.vbar.contains(pos) {
                    let grab = self.v_bar(&g).grab(self.top_row as f64, pos.y);
                    self.drag = Some(Drag::VScroll { grab });
                }
            }
            match self.drag {
                Some(Drag::HScroll { grab, .. }) => {
                    let (bar, lo) = self.h_bar(&g, content_end);
                    self.scroll_tick = lo + bar.offset(pos.x - grab);
                }
                Some(Drag::VScroll { grab }) => self.top_row = self.v_bar(&g).offset(pos.y - grab) as f32,
                _ => {}
            }
        }

        if playing && self.follow && self.drag.is_none() {
            let g = self.geom(rect);
            let x = g.x(cursor);
            if x > g.grid.right() - 30.0 || x < g.grid.left() {
                self.scroll_tick = cursor - 30.0 / self.px_per_tick;
            }
        }
        self.clamp_view(self.geom(rect).grid);
        let g = self.geom(rect);
        self.geom = Some(g);

        self.keyboard(ui, doc, cursor.round() as Tick);
        self.pointer(ui, doc, &response, &g, seg_id, out);

        let Some(seg) = doc.comp().segment(seg_id).cloned() else { return };
        self.paint(ui, &painter, doc.comp(), &seg, &g, cursor, hover);
    }

    fn pointer(
        &mut self,
        ui: &Ui,
        doc: &mut Doc,
        response: &egui::Response,
        g: &Geom,
        seg_id: Id,
        out: &mut Vec<RollEvent>,
    ) {
        let (pressed, down, released, secondary, pos, mods) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.primary_released(),
                i.pointer.secondary_pressed(),
                i.pointer.interact_pos(),
                i.modifiers,
            )
        });
        let Some(pos) = pos else { return };
        let seg = doc.comp().segment(seg_id).unwrap().clone();
        let grid = if mods.alt { 1 } else { self.snap };

        // Cursor shape.
        if self.drag.is_none() && response.hovered() && g.grid.contains(pos) {
            match self.hit(g, &seg, pos) {
                Some((_, true)) => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
                Some((_, false)) => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                None if self.tool == Tool::Draw => ui.ctx().set_cursor_icon(CursorIcon::Crosshair),
                None => {}
            }
        }

        if secondary && response.hovered() && g.grid.contains(pos) && self.drag.is_none() {
            if let Some((n, _)) = self.hit(g, &seg, pos) {
                self.selection.remove(&n.id);
                doc.apply(Command::RemoveNotes { segment: seg_id, ids: vec![n.id] });
            }
            return;
        }

        if pressed && response.hovered() && self.drag.is_none() {
            if g.ruler.contains(pos) {
                self.drag = Some(Drag::Scrub);
            } else if g.keys.contains(pos) {
                let pitch = g.pitch(pos.y).clamp(0, 127) as u8;
                out.push(RollEvent::KeyDown(pitch));
                self.drag = Some(Drag::Keys { pitch });
            } else if g.vel.contains(pos) {
                doc.begin_gesture();
                self.drag = Some(Drag::Velocity { changed: HashMap::new(), last_x: pos.x });
            } else if g.grid.contains(pos) {
                self.press_grid(doc, g, &seg, pos, mods, grid, out);
            }
        }

        if down || released {
            self.drag_update(doc, g, seg_id, pos, grid, out);
        }
        if released || !down {
            if let Some(drag) = self.drag.take() {
                match drag {
                    Drag::Keys { pitch } => out.push(RollEvent::KeyUp(pitch)),
                    Drag::Draw { .. } | Drag::Resize { .. } => {
                        if let Some(n) = doc.comp().segment(seg_id).and_then(|s| {
                            s.notes().iter().find(|n| self.selection.contains(&n.id))
                        }) {
                            self.last_len = n.dur;
                        }
                    }
                    _ => {}
                }
                doc.end_gesture();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn press_grid(
        &mut self,
        doc: &mut Doc,
        g: &Geom,
        seg: &Segment,
        pos: Pos2,
        mods: Modifiers,
        grid: Tick,
        out: &mut Vec<RollEvent>,
    ) {
        if let Some((note, edge)) = self.hit(g, seg, pos) {
            if mods.shift {
                // A click toggles the note; a drag from here is a rubber band.
                if !self.selection.remove(&note.id) {
                    self.selection.insert(note.id);
                }
                self.start_band(g, pos, true);
                return;
            }
            if !self.selection.contains(&note.id) {
                self.selection = HashSet::from([note.id]);
            }
            self.last_vel = note.vel;
            out.push(RollEvent::Audition { pitch: note.pitch, vel: note.vel });
            let originals = self.selected_notes(seg);
            doc.begin_gesture();
            self.drag = Some(if edge {
                Drag::Resize { grabbed: note, originals }
            } else {
                Drag::Move {
                    grab_tick: g.tick(pos.x),
                    grab_pitch: g.pitch(pos.y),
                    grabbed: note,
                    originals,
                    copy: mods.command,
                    last: (0, 0),
                }
            });
            return;
        }
        // Shift and a drag is a rubber band whatever the tool.
        if mods.shift || self.tool == Tool::Select {
            self.start_band(g, pos, mods.shift);
            return;
        }
        match self.tool {
            Tool::Select => {}
            Tool::Draw => {
                let abs = snap_tick(doc.comp(), g.tick(pos.x).floor() as Tick, grid, true);
                let start = abs - seg.start;
                let pitch = g.pitch(pos.y);
                if start < 0 || !(0..=127).contains(&pitch) {
                    return;
                }
                let pitch = pitch as u8;
                let id = doc.comp().next_id();
                doc.begin_gesture();
                let note = Note::new(start, self.last_len.max(1), pitch, self.last_vel);
                let cmd = Self::growing(doc.base(), seg.id, Command::AddNotes { segment: seg.id, notes: vec![note] });
                if doc.gesture(&cmd) {
                    self.selection = HashSet::from([id]);
                    self.drag = Some(Drag::Draw { start, pitch, press_x: pos.x, stretched: false });
                    out.push(RollEvent::Audition { pitch, vel: self.last_vel });
                } else {
                    doc.end_gesture();
                }
            }
        }
    }

    /// Begin a rubber band at `pos`, adding to the selection or replacing it.
    fn start_band(&mut self, g: &Geom, pos: Pos2, add: bool) {
        if !add {
            self.selection.clear();
        }
        self.drag = Some(Drag::Band { from: (g.tick(pos.x), pos.y - g.y(0)), keep: self.selection.clone(), press: pos, live: false });
    }

    fn drag_update(&mut self, doc: &mut Doc, g: &Geom, seg_id: Id, pos: Pos2, grid: Tick, out: &mut Vec<RollEvent>) {
        let Some(base_seg) = doc.base().segment(seg_id).cloned() else { return };
        let seg_start = base_seg.start;
        let min_len = if grid > 1 { grid } else { 1 };
        match self.drag.as_mut() {
            None | Some(Drag::HScroll { .. } | Drag::VScroll { .. }) => {}
            Some(Drag::Scrub) => {
                let t = snap_tick(doc.comp(), g.tick(pos.x).round() as Tick, grid, false).max(0);
                out.push(RollEvent::Seek(t));
            }
            Some(Drag::Keys { pitch }) => {
                let now = g.pitch(pos.y).clamp(0, 127) as u8;
                if now != *pitch {
                    out.push(RollEvent::KeyUp(*pitch));
                    out.push(RollEvent::KeyDown(now));
                    *pitch = now;
                }
            }
            Some(Drag::Draw { start, pitch, press_x, stretched }) => {
                // A plain click gives the last used length; dragging sets the length.
                *stretched |= (pos.x - *press_x).abs() > 3.0;
                let end = snap_tick(doc.base(), g.tick(pos.x).round() as Tick, grid, false) - seg_start;
                let dur = if *stretched { (end - *start).max(min_len) } else { self.last_len.max(1) };
                let note = Note::new(*start, dur, *pitch, self.last_vel);
                let cmd = Self::growing(doc.base(), seg_id, Command::AddNotes { segment: seg_id, notes: vec![note] });
                doc.gesture(&cmd);
            }
            Some(Drag::Move { grab_tick, grab_pitch, grabbed, originals, copy, last }) => {
                let abs = seg_start + grabbed.start;
                let target = abs + (g.tick(pos.x) - *grab_tick).round() as Tick;
                let mut dt = snap_tick(doc.base(), target, grid, false) - abs;
                let mut dp = g.pitch(pos.y) - *grab_pitch;
                dt = dt.max(-originals.iter().map(|n| n.start).min().unwrap_or(0));
                let lo = originals.iter().map(|n| n.pitch as i32).min().unwrap_or(0);
                let hi = originals.iter().map(|n| n.pitch as i32).max().unwrap_or(127);
                dp = dp.clamp(-lo, 127 - hi);
                if (dt, dp) == *last {
                    return;
                }
                if dp != last.1 {
                    let pitch = (grabbed.pitch as i32 + dp) as u8;
                    out.push(RollEvent::Audition { pitch, vel: grabbed.vel });
                }
                *last = (dt, dp);
                if dt == 0 && dp == 0 {
                    doc.gesture_revert();
                    self.selection = originals.iter().map(|n| n.id).collect();
                    return;
                }
                let moved: Vec<Note> = originals.iter().map(|n| n.shifted(dt, dp)).collect();
                let cmd = if *copy {
                    let first = doc.base().next_id().0;
                    self.selection = (first..first + moved.len() as u64).map(Id).collect();
                    let notes = moved.into_iter().map(|n| Note { id: Id::NEW, ..n }).collect();
                    Command::AddNotes { segment: seg_id, notes }
                } else {
                    Command::ChangeNotes { segment: seg_id, notes: moved }
                };
                let label = if *copy { "Copy notes" } else { "Move notes" };
                let cmd = Self::growing(doc.base(), seg_id, cmd);
                doc.gesture(&Command::Batch { label: label.into(), commands: vec![cmd] });
            }
            Some(Drag::Resize { grabbed, originals }) => {
                let end = snap_tick(doc.base(), g.tick(pos.x).round() as Tick, grid, false) - seg_start;
                let delta = end - grabbed.end();
                let notes: Vec<Note> = originals
                    .iter()
                    .map(|n| {
                        let dur = (n.dur + delta).max(min_len.min(n.dur));
                        Note { dur, n_dur: (n.n_dur + dur - n.dur).max(1), ..*n }
                    })
                    .collect();
                if notes == *originals {
                    doc.gesture_revert();
                    return;
                }
                let cmd = Self::growing(doc.base(), seg_id, Command::ChangeNotes { segment: seg_id, notes });
                doc.gesture(&Command::Batch { label: "Resize notes".into(), commands: vec![cmd] });
            }
            Some(Drag::Band { from, keep, press, live }) => {
                // Until the pointer has really moved this is a click, which selects nothing more.
                if !*live && (pos - *press).length() < 4.0 {
                    return;
                }
                *live = true;
                let (t0, t1) = (from.0.min(g.tick(pos.x)), from.0.max(g.tick(pos.x)));
                let y_now = pos.y - g.y(0);
                let (y0, y1) = (from.1.min(y_now), from.1.max(y_now));
                let mut sel = keep.clone();
                for n in base_seg.notes() {
                    let top = g.y(n.pitch) - g.y(0);
                    let (a, b) = ((seg_start + n.start) as f64, (seg_start + n.end()) as f64);
                    if a < t1 && b > t0 && top < y1 && top + g.key_h > y0 {
                        sel.insert(n.id);
                    }
                }
                self.selection = sel;
            }
            Some(Drag::Velocity { changed, last_x }) => {
                let (x0, x1) = (last_x.min(pos.x) - 4.0, last_x.max(pos.x) + 4.0);
                *last_x = pos.x;
                let vel = g.vel_at(pos.y);
                let restrict = !self.selection.is_empty();
                for n in base_seg.notes() {
                    let x = g.x((seg_start + n.start) as f64);
                    if x >= x0 && x <= x1 && (!restrict || self.selection.contains(&n.id)) {
                        changed.insert(n.id, vel);
                    }
                }
                self.last_vel = vel;
                let notes: Vec<Note> = base_seg
                    .notes()
                    .iter()
                    .filter_map(|n| changed.get(&n.id).map(|v| Note { vel: *v, ..*n }))
                    .filter(|n| base_seg.note(n.id).is_some_and(|old| old.vel != n.vel))
                    .collect();
                if notes.is_empty() {
                    doc.gesture_revert();
                } else {
                    let cmd = Command::ChangeNotes { segment: seg_id, notes };
                    doc.gesture(&Command::Batch { label: "Change velocity".into(), commands: vec![cmd] });
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint(
        &self,
        ui: &Ui,
        painter: &egui::Painter,
        comp: &Composition,
        seg: &Segment,
        g: &Geom,
        cursor: f64,
        hover: Option<Pos2>,
    ) {
        let bg = Color32::from_gray(34);
        let bg_black = Color32::from_gray(28);
        let line_weak = Color32::from_gray(44);
        let line_beat = Color32::from_gray(58);
        let line_bar = Color32::from_gray(96);
        let text = Color32::from_gray(170);
        let font = FontId::proportional(10.0);

        let grid = painter.with_clip_rect(g.grid);
        grid.rect_filled(g.grid, 0.0, bg);

        // Rows.
        let top_pitch = g.pitch(g.grid.top()).min(127);
        let bottom_pitch = g.pitch(g.grid.bottom()).max(0);
        for p in bottom_pitch..=top_pitch {
            let y = g.y(p as u8);
            if is_black(p) {
                grid.rect_filled(
                    Rect::from_min_max(pos2(g.grid.left(), y), pos2(g.grid.right(), y + g.key_h)),
                    0.0,
                    bg_black,
                );
            }
            if p % 12 == 0 {
                grid.hline(g.grid.x_range(), y + g.key_h, Stroke::new(1.0, line_beat));
            }
        }

        // Bars, beats and snap lines; bar numbers in the ruler.
        let ruler = painter.with_clip_rect(g.ruler);
        ruler.rect_filled(g.ruler, 0.0, Color32::from_gray(46));
        let view_start = (g.tick(g.grid.left()).floor() as Tick).max(0);
        let view_end = g.tick(g.grid.right()).ceil() as Tick;
        let (mut bar, mut bar_start, _) = comp.meter().bar_at(view_start);
        let mut last_label = f32::NEG_INFINITY;
        while bar_start <= view_end {
            let sig = comp.meter().sig_at(bar_start);
            let (beat, len) = (sig.beat_ticks(), sig.bar_ticks());
            let x = g.x(bar_start as f64);
            let step = if self.snap > 1 { self.snap } else { beat };
            if step as f64 * g.px_per_tick >= 7.0 {
                let mut t = step;
                while t < len {
                    if t % beat != 0 {
                        grid.vline(g.x((bar_start + t) as f64), g.grid.y_range(), Stroke::new(1.0, line_weak));
                    }
                    t += step;
                }
            }
            if beat as f64 * g.px_per_tick >= 7.0 {
                for b in 1..sig.num as Tick {
                    grid.vline(g.x((bar_start + b * beat) as f64), g.grid.y_range(), Stroke::new(1.0, line_beat));
                }
            }
            if len as f64 * g.px_per_tick >= 4.0 || bar % 4 == 0 {
                grid.vline(x, g.grid.y_range(), Stroke::new(1.0, line_bar));
                ruler.vline(x, g.ruler.y_range(), Stroke::new(1.0, line_bar));
            }
            if x - last_label >= 36.0 {
                ruler.text(pos2(x + 3.0, g.ruler.center().y), Align2::LEFT_CENTER, bar + 1, font.clone(), text);
                last_label = x;
            }
            bar += 1;
            bar_start += len;
        }

        // Outside the segment.
        let shade = Color32::from_black_alpha(90);
        let (sx0, sx1) = (g.x(seg.start as f64), g.x((seg.start + seg.len) as f64));
        if sx0 > g.grid.left() {
            grid.rect_filled(Rect::from_min_max(g.grid.min, pos2(sx0, g.grid.bottom())), 0.0, shade);
        }
        if sx1 < g.grid.right() {
            grid.rect_filled(Rect::from_min_max(pos2(sx1, g.grid.top()), g.grid.max), 0.0, shade);
        }

        // Notes and velocity stems.
        let vel = painter.with_clip_rect(g.vel);
        vel.rect_filled(g.vel, 0.0, Color32::from_gray(26));
        vel.hline(g.vel.x_range(), g.vel.top(), Stroke::new(1.0, line_bar));
        let outline = Stroke::new(1.0, Color32::from_black_alpha(160));
        let outline_sel = Stroke::new(1.0, Color32::WHITE);
        for pass in [false, true] {
            for n in seg.notes() {
                let selected = self.selection.contains(&n.id);
                if selected != pass {
                    continue;
                }
                let r = g.note_rect(seg.start, n);
                if r.right() < g.grid.left() || r.left() > g.grid.right() {
                    continue;
                }
                let color = note_color(n.vel, selected);
                let vx = r.left() + 0.5;
                let vy = g.vel_y(n.vel);
                vel.vline(vx, vy..=g.vel.bottom(), Stroke::new(if selected { 2.0 } else { 1.5 }, color));
                vel.rect_filled(Rect::from_center_size(pos2(vx, vy), vec2(5.0, 5.0)), 1.0, color);
                if r.bottom() < g.grid.top() || r.top() > g.grid.bottom() {
                    continue;
                }
                grid.rect_filled(r, 2.0, color);
                if r.width() >= 3.0 && self.key_h >= 7.0 {
                    let stroke = if selected { outline_sel } else { outline };
                    grid.rect_stroke(r, 2.0, stroke, StrokeKind::Inside);
                }
            }
        }

        // Rubber band.
        if let (Some(Drag::Band { from, .. }), Some(pos)) = (&self.drag, hover.or(ui.input(|i| i.pointer.latest_pos()))) {
            let a = pos2(g.x(from.0), from.1 + g.y(0));
            let r = Rect::from_two_pos(a, pos);
            grid.rect(r, 0.0, Color32::from_white_alpha(18), Stroke::new(1.0, Color32::from_white_alpha(140)), StrokeKind::Inside);
        }

        // Keyboard strip.
        let keys = painter.with_clip_rect(g.keys);
        keys.rect_filled(g.keys, 0.0, Color32::from_gray(225));
        let sounding = match &self.drag {
            Some(Drag::Keys { pitch }) => Some(*pitch as i32),
            _ => None,
        };
        let hover_pitch = hover.filter(|p| g.grid.contains(*p) || g.keys.contains(*p)).map(|p| g.pitch(p.y));
        for p in bottom_pitch..=top_pitch {
            let y = g.y(p as u8);
            let row = Rect::from_min_max(pos2(g.keys.left(), y), pos2(g.keys.right(), y + g.key_h));
            if is_black(p) {
                keys.rect_filled(row.with_max_x(g.keys.left() + KEYS_W * 0.62), 0.0, Color32::from_gray(30));
            } else if matches!(p.rem_euclid(12), 0 | 5) {
                keys.hline(g.keys.x_range(), y + g.key_h, Stroke::new(1.0, Color32::from_gray(150)));
            }
            if sounding == Some(p) {
                keys.rect_filled(row, 0.0, Color32::from_rgba_unmultiplied(240, 170, 40, 200));
            } else if hover_pitch == Some(p) {
                keys.rect_filled(row, 0.0, Color32::from_rgba_unmultiplied(80, 160, 240, 90));
            }
            if p % 12 == 0 && g.key_h >= 9.0 {
                keys.text(
                    pos2(g.keys.right() - 3.0, y + g.key_h / 2.0),
                    Align2::RIGHT_CENTER,
                    format!("C{}", p / 12 - 1),
                    font.clone(),
                    Color32::from_gray(60),
                );
            }
        }
        painter.vline(g.grid.left(), g.keys.y_range(), Stroke::new(1.0, Color32::BLACK));

        // Play cursor through ruler, grid and velocity lane.
        let cx = g.x(cursor);
        if cx >= g.grid.left() && cx <= g.grid.right() {
            let stroke = Stroke::new(1.5, Color32::from_rgb(255, 90, 70));
            painter.vline(cx, g.ruler.top()..=g.vel.bottom(), stroke);
        }

        // Scrollbars, and the corners where they meet.
        let track = Color32::from_gray(22);
        painter.rect_filled(Rect::from_min_max(pos2(g.vbar.left(), g.ruler.top()), g.hbar.max.max(g.vbar.max)), 0.0, track);
        painter.rect_filled(g.hbar, 0.0, track);
        let thumb_color = |bar: Rect, dragged: bool| {
            if dragged {
                Color32::from_gray(150)
            } else if self.drag.is_none() && hover.is_some_and(|p| bar.contains(p)) {
                Color32::from_gray(120)
            } else {
                Color32::from_gray(84)
            }
        };
        let (bar, lo) = self.h_bar(g, comp.end());
        let (x0, x1) = bar.thumb(self.scroll_tick - lo);
        painter.rect_filled(
            Rect::from_min_max(pos2(x0, g.hbar.top()), pos2(x1, g.hbar.bottom())).shrink(2.0),
            3.0,
            thumb_color(g.hbar, matches!(self.drag, Some(Drag::HScroll { .. }))),
        );
        let (y0, y1) = self.v_bar(g).thumb(self.top_row as f64);
        painter.rect_filled(
            Rect::from_min_max(pos2(g.vbar.left(), y0), pos2(g.vbar.right(), y1)).shrink(2.0),
            3.0,
            thumb_color(g.vbar, matches!(self.drag, Some(Drag::VScroll { .. }))),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_score::{Instrument, Track};
    use egui::{PointerButton, RawInput};

    /// Drives the roll without a window.
    struct Rig {
        ctx: egui::Context,
        roll: PianoRoll,
        doc: Doc,
        out: Vec<RollEvent>,
        time: f64,
        mods: Modifiers,
    }

    impl Rig {
        fn new(notes: Vec<Note>) -> Rig {
            let seg = Segment::new("s", 0, 8 * 3840).with_notes(notes);
            let comp = Command::AddTrack {
                track: Track::new("t", Instrument::None).with_segment(seg),
                index: None,
            }
            .apply(&Composition::default())
            .unwrap();
            let mut roll = PianoRoll::default();
            roll.open(comp.tracks()[0].segments().first().map(|s| s.id));
            let mut rig = Rig {
                ctx: egui::Context::default(),
                roll,
                doc: Doc::new(comp),
                out: Vec::new(),
                time: 0.0,
                mods: Modifiers::NONE,
            };
            rig.frame(vec![]);
            rig.frame(vec![]);
            rig
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
                time: Some(self.time),
                events: std::iter::once(Event::ModifiersChanged(self.mods)).chain(events).collect(),
                ..Default::default()
            };
            let (roll, doc, out) = (&mut self.roll, &mut self.doc, &mut self.out);
            let mut output = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| roll.ui(ui, doc, 0.0, false, out));
            });
            output.textures_delta.clear();
            // Tessellate too, so the timing test covers what a real frame costs.
            let _ = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        }

        fn at(&self, tick: Tick, pitch: u8) -> Pos2 {
            let g = self.roll.geom.unwrap();
            pos2(g.x(tick as f64) + 1.0, g.y(pitch) + g.key_h / 2.0)
        }

        fn button(&self, pos: Pos2, button: PointerButton, pressed: bool) -> Event {
            Event::PointerButton { pos, button, pressed, modifiers: self.mods }
        }

        fn press(&mut self, pos: Pos2) {
            self.frame(vec![Event::PointerMoved(pos)]);
            self.frame(vec![self.button(pos, PointerButton::Primary, true)]);
        }

        fn release(&mut self, pos: Pos2) {
            self.frame(vec![self.button(pos, PointerButton::Primary, false)]);
            self.frame(vec![]);
        }

        fn click(&mut self, pos: Pos2) {
            self.press(pos);
            self.release(pos);
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.press(from);
            for i in 1..=4 {
                self.frame(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 4.0))]);
            }
            self.release(to);
        }

        fn notes(&self) -> Vec<(Tick, Tick, u8, u8)> {
            let seg = self.doc.comp().segment(self.roll.segment.unwrap()).unwrap();
            seg.notes().iter().map(|n| (n.start, n.dur, n.pitch, n.vel)).collect()
        }

        fn undo_steps(&mut self) -> usize {
            let mut n = 0;
            let mut h = self.doc.history().clone();
            while h.undo() {
                n += 1;
            }
            n
        }
    }

    #[test]
    fn click_draws_a_snapped_note_and_drag_sets_its_length() {
        let mut rig = Rig::new(vec![]);
        // Click inside the second sixteenth of beat 2: lands on the grid line before.
        let p = rig.at(960 + 240 + 100, 64);
        rig.click(p);
        assert_eq!(rig.notes(), vec![(1200, 960, 64, 100)]);
        assert_eq!(rig.undo_steps(), 1);
        assert!(rig.out.contains(&RollEvent::Audition { pitch: 64, vel: 100 }));

        let (a, b) = (rig.at(3840, 60), rig.at(3840 + 480 - 5, 60));
        rig.drag(a, b);
        assert_eq!(rig.notes(), vec![(1200, 960, 64, 100), (3840, 480, 60, 100)]);
        assert_eq!(rig.undo_steps(), 2, "a drag is one undo step");
        // The next click reuses that length.
        let p = rig.at(0, 72);
        rig.click(p);
        assert_eq!(rig.notes()[0], (0, 480, 72, 100));
    }

    #[test]
    fn drag_moves_and_resizes_the_selection_as_one_step() {
        let mut rig = Rig::new(vec![Note::new(0, 960, 60, 90), Note::new(960, 960, 64, 80)]);
        rig.roll.tool = Tool::Select;
        // Rubber band over both notes.
        let (a, b) = (rig.at(-100, 70) - vec2(0.0, 0.0), rig.at(1900, 58));
        rig.drag(pos2(rig.roll.geom.unwrap().grid.left() + 1.0, a.y), b);
        assert_eq!(rig.roll.selection.len(), 2);
        assert_eq!(rig.undo_steps(), 0);

        // Move both a beat later and a third up, grabbing the first note mid-body.
        let (a, b) = (rig.at(400, 60), rig.at(400 + 960 + 30, 64));
        rig.drag(a, b);
        assert_eq!(rig.notes(), vec![(960, 960, 64, 90), (1920, 960, 68, 80)]);
        assert_eq!(rig.undo_steps(), 1);

        // Drag the right edge of the second note back by an eighth: both shorten.
        let (a, b) = (rig.at(2880 - 30, 68), rig.at(2880 - 480, 68));
        rig.drag(a, b);
        assert_eq!(rig.notes(), vec![(960, 480, 64, 90), (1920, 480, 68, 80)]);
        assert_eq!(rig.undo_steps(), 2);

        // A drag that returns to where it began leaves no undo step.
        let a = rig.at(1000, 64);
        rig.press(a);
        rig.frame(vec![Event::PointerMoved(a + vec2(200.0, 0.0))]);
        rig.frame(vec![Event::PointerMoved(a)]);
        rig.release(a);
        assert_eq!(rig.undo_steps(), 2);
        assert_eq!(rig.notes(), vec![(960, 480, 64, 90), (1920, 480, 68, 80)]);
    }

    #[test]
    fn shift_drag_is_a_rubber_band_in_the_draw_tool() {
        let mut rig = Rig::new(vec![Note::new(0, 960, 60, 90), Note::new(960, 960, 64, 80), Note::new(3840, 960, 72, 80)]);
        assert_eq!(rig.roll.tool, Tool::Draw);
        rig.mods = Modifiers::SHIFT;
        // From empty space over the first two notes: selects them, draws nothing.
        let (a, b) = (rig.at(2400, 70), rig.at(100, 58));
        rig.drag(a, b);
        assert_eq!(rig.roll.selection.len(), 2);
        assert_eq!(rig.notes().len(), 3);
        assert_eq!(rig.undo_steps(), 0);
        // A second band adds to the selection, even when it starts on a note.
        let (a, b) = (rig.at(4000, 72), rig.at(4400, 74));
        rig.drag(a, b);
        assert_eq!(rig.roll.selection.len(), 3);
        // A shift-click on a note still toggles it.
        let p = rig.at(4000, 72);
        rig.click(p);
        assert_eq!(rig.roll.selection.len(), 2);
        assert_eq!(rig.undo_steps(), 0);
    }

    #[test]
    fn ctrl_drag_copies_and_clipboard_pastes() {
        let mut rig = Rig::new(vec![Note::new(0, 480, 60, 90)]);
        rig.roll.tool = Tool::Select;
        rig.mods = Modifiers::COMMAND | Modifiers::CTRL;
        let (a, b) = (rig.at(100, 60), rig.at(100 + 1920, 60));
        rig.drag(a, b);
        rig.mods = Modifiers::NONE;
        assert_eq!(rig.notes(), vec![(0, 480, 60, 90), (1920, 480, 60, 90)]);
        assert_eq!(rig.roll.selection.len(), 1, "the copy is selected");

        rig.frame(vec![Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }]);
        assert_eq!(rig.roll.selection.len(), 2);
        rig.frame(vec![Event::Copy]);
        rig.roll.paste(&mut rig.doc, 3840 + 7);
        assert_eq!(rig.notes().len(), 4);
        assert_eq!(rig.notes()[2..], [(3840, 480, 60, 90), (5760, 480, 60, 90)]);
        rig.frame(vec![Event::Key { key: Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert_eq!(rig.notes().len(), 2, "pasted notes were selected, Delete removes them");
    }

    #[test]
    fn velocity_lane_and_right_click_delete() {
        let mut rig = Rig::new(vec![Note::new(0, 480, 60, 90), Note::new(960, 480, 62, 90)]);
        let g = rig.roll.geom.unwrap();
        let x = g.x(960.0);
        rig.drag(pos2(x, g.vel.bottom() - 10.0), pos2(x + 2.0, g.vel.top() + 6.0));
        let n = rig.notes();
        assert_eq!(n[0].3, 90);
        assert!(n[1].3 > 120, "velocity raised: {}", n[1].3);
        assert_eq!(rig.undo_steps(), 1);

        let p = rig.at(100, 60);
        rig.frame(vec![Event::PointerMoved(p)]);
        rig.frame(vec![rig.button(p, PointerButton::Secondary, true)]);
        rig.frame(vec![rig.button(p, PointerButton::Secondary, false)]);
        assert_eq!(rig.notes().len(), 1);
    }

    #[test]
    fn notes_past_the_end_grow_the_segment_and_ruler_seeks() {
        let mut rig = Rig::new(vec![Note::new(8 * 3840 - 480, 480, 60, 90)]);
        rig.roll.tool = Tool::Select;
        rig.roll.selection.insert(rig.doc.comp().tracks()[0].segments()[0].notes()[0].id);
        rig.frame(vec![Event::Key { key: Key::ArrowRight, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        let seg = rig.doc.comp().tracks()[0].segments()[0].clone();
        assert_eq!(seg.notes()[0].start, 8 * 3840 - 240);
        assert_eq!(seg.len, 9 * 3840);

        let g = rig.roll.geom.unwrap();
        rig.click(pos2(g.x(1930.0), g.ruler.center().y));
        assert!(rig.out.contains(&RollEvent::Seek(1920)), "{:?}", rig.out);
    }

    #[test]
    fn scrollbars_scroll_without_touching_the_notes() {
        let mut rig = Rig::new(vec![Note::new(0, 480, 60, 90)]);
        let g = rig.roll.geom.unwrap();
        let (tick, row) = (rig.roll.scroll_tick, rig.roll.top_row);

        // Drag the horizontal thumb to the right, then all the way back.
        let y = g.hbar.center().y;
        rig.drag(pos2(g.hbar.left() + 20.0, y), pos2(g.hbar.left() + 200.0, y));
        assert!(rig.roll.scroll_tick > tick + 1000.0, "{}", rig.roll.scroll_tick);
        assert_eq!(rig.roll.top_row, row);
        rig.drag(pos2(g.hbar.left() + 200.0, y), pos2(g.hbar.left() - 500.0, y));
        assert_eq!(rig.roll.scroll_tick, -40.0 / rig.roll.px_per_tick);

        // Vertical: down to the lowest key, and a press on the bare track jumps there.
        let x = g.vbar.center().x;
        rig.drag(pos2(x, g.vbar.center().y), pos2(x, g.vbar.bottom() + 300.0));
        let g = rig.roll.geom.unwrap();
        assert_eq!(g.pitch(g.grid.bottom() - 1.0), 0);
        rig.click(pos2(x, g.vbar.top() + 2.0));
        assert!(rig.roll.top_row < 5.0, "{}", rig.roll.top_row);

        assert!(rig.roll.drag.is_none());
        assert_eq!(rig.notes(), vec![(0, 480, 60, 90)]);
        assert_eq!(rig.undo_steps(), 0);
        assert!(rig.out.is_empty(), "{:?}", rig.out);
    }

    #[test]
    fn fifty_thousand_notes_stay_interactive() {
        let notes = (0..50_000i64).map(|i| Note::new(i * 120, 100, 36 + (i * 7 % 60) as u8, 80)).collect();
        let mut rig = Rig::new(notes);
        rig.roll.px_per_tick = 0.004; // zoomed far out: thousands of notes in view
        rig.roll.select_all(&rig.doc);
        let start = std::time::Instant::now();
        for _ in 0..20 {
            rig.frame(vec![]);
        }
        let per_frame = start.elapsed() / 20;
        // Drag the whole selection.
        let a = rig.at(120 * 1000 + 10, 36 + (1000 * 7 % 60) as u8);
        let start = std::time::Instant::now();
        rig.drag(a, a + vec2(40.0, -14.0));
        let drag = start.elapsed() / 8;
        eprintln!("50k notes: {per_frame:?} per idle frame, {drag:?} per drag frame");
        assert_eq!(rig.undo_steps(), 1);
        assert!(per_frame.as_millis() < 16, "idle frame took {per_frame:?}");
        assert!(drag.as_millis() < 100, "drag frame took {drag:?}");
    }
}
