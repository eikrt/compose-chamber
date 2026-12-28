//! Staff notation of the open segment.
//!
//! Shares the selection, tool, snap grid and editing keys with the piano roll. On
//! top of those: click to add a note of the chosen length, drag heads up and down by
//! staff steps or sideways in time, right-click to delete, and change length,
//! accidental or spelling of the selection.

use crate::doc::Doc;
use crate::pianoroll::{PianoRoll, RollEvent, Tool, snap_tick};
use cc_engrave::{Layout, Sym, UNIT};
use cc_score::{Command, Id, Note, Spelling, Tick};
use eframe::egui::{self, Color32, CursorIcon, FontFamily, FontId, Galley, Key, Modifiers, PointerButton, Pos2, Rect, Sense, Stroke, Ui, vec2};
use eframe::epaint::CubicBezierShape;
use std::collections::HashMap;
use std::sync::Arc;

const MUSIC_FONT: &str = "music";
const SELECTED: Color32 = Color32::from_rgb(255, 200, 60);

/// Make the Bravura music font available to the staff view.
pub fn install_font(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let bravura = egui::FontData::from_static(include_bytes!("../assets/Bravura.otf"));
    fonts.font_data.insert("bravura".to_owned(), Arc::new(bravura));
    fonts.families.insert(FontFamily::Name(MUSIC_FONT.into()), vec!["bravura".to_owned()]);
    ctx.set_fonts(fonts);
}

/// Heads being dragged. Positions are read against the layout the drag started on,
/// because the page reflows as the notes move.
struct Drag {
    layout: Arc<Layout>,
    /// Where the pointer went down, in staff spaces.
    press: (f32, f32),
    grabbed: Note,
    originals: Vec<Note>,
    /// Shift applied so far: ticks and staff steps.
    last: (Tick, i32),
}

/// Where the last frame drew the staff. Read by the tests.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone)]
pub struct Placed {
    pub origin: Pos2,
    pub space: f32,
    pub layout: Arc<Layout>,
}

pub struct StaffView {
    /// Pixels per staff space.
    pub space: f32,
    pub follow: bool,
    /// Length of new notes: 0 = 32nd … 5 = whole.
    pub value: u8,
    pub dotted: bool,
    /// Layout of `(document revision, segment)`.
    cache: Option<(u64, Id, Arc<Layout>)>,
    drag: Option<Drag>,
    pub placed: Option<Placed>,
}

impl Default for StaffView {
    fn default() -> Self {
        StaffView { space: 10.0, follow: true, value: 3, dotted: false, cache: None, drag: None, placed: None }
    }
}

const NATURAL: [i32; 7] = [0, 2, 4, 5, 7, 9, 11];

/// MIDI key of the unaltered note on a diatonic step (octave × 7 + step).
fn natural_pitch(step: i32) -> i32 {
    12 * (step.div_euclid(7) + 1) + NATURAL[step.rem_euclid(7) as usize]
}

/// Move a note by staff steps, keeping its accidental. `None` if it leaves the keyboard.
fn step_shifted(mut note: Note, steps: i32) -> Option<Note> {
    let step = note.spelling.octave(note.pitch) as i32 * 7 + note.spelling.step as i32 + steps;
    let pitch = natural_pitch(step) + note.spelling.alter as i32;
    if !(0..=127).contains(&pitch) {
        return None;
    }
    note.pitch = pitch as u8;
    note.spelling.step = step.rem_euclid(7) as u8;
    Some(note)
}

/// Change the selected notes as one undo step.
fn edit_selected(doc: &mut Doc, roll: &PianoRoll, label: &str, change: impl Fn(Note) -> Note) {
    let Some(seg) = roll.segment.and_then(|id| doc.comp().segment(id)) else { return };
    let seg_id = seg.id;
    let notes: Vec<Note> = seg.notes().iter().filter(|n| roll.selection.contains(&n.id)).map(|n| change(*n)).collect();
    if notes.is_empty() {
        return;
    }
    let cmd = PianoRoll::growing(doc.comp(), seg_id, Command::ChangeNotes { segment: seg_id, notes });
    doc.apply(Command::Batch { label: label.into(), commands: vec![cmd] });
}

impl StaffView {
    /// Length in ticks of the chosen note value.
    pub fn len(&self) -> Tick {
        cc_engrave::ticks(self.value, self.dotted)
    }

    /// Choose the length for new notes and give it to the selected ones.
    pub fn set_value(&mut self, doc: &mut Doc, roll: &PianoRoll, value: u8, dotted: bool) {
        self.value = value.min(5);
        self.dotted = dotted && self.value > 0;
        let len = self.len();
        edit_selected(doc, roll, "Set note length", |n| Note { dur: len, n_dur: len, ..n });
    }

    /// Raise or lower the selected notes by a semitone on the same staff line.
    pub fn alter(doc: &mut Doc, roll: &PianoRoll, by: i8) {
        edit_selected(doc, roll, if by > 0 { "Sharpen" } else { "Flatten" }, |n| {
            let alter = n.spelling.alter + by;
            let pitch = n.pitch as i32 + by as i32;
            if !(-2..=2).contains(&alter) || !(0..=127).contains(&pitch) {
                return n;
            }
            Note { pitch: pitch as u8, spelling: Spelling { alter, ..n.spelling }, ..n }
        });
    }

    /// Write the selected notes with their next enharmonic spelling (C♯ ↔ D♭).
    pub fn respell(doc: &mut Doc, roll: &PianoRoll) {
        edit_selected(doc, roll, "Respell", |n| {
            let options: Vec<Spelling> = (0..7u8)
                .flat_map(|step| [-1i8, 0, 1].map(move |alter| Spelling { step, alter }))
                .filter(|s| s.pitch_class() == n.pitch % 12)
                .collect();
            let next = options.iter().position(|s| *s == n.spelling).map_or(0, |i| (i + 1) % options.len().max(1));
            Note { spelling: options.get(next).copied().unwrap_or(n.spelling), ..n }
        });
    }

    fn keyboard(&mut self, ui: &Ui, doc: &mut Doc, roll: &mut PianoRoll, cursor: Tick) {
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let key = |k: Key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        if self.drag.is_some() && key(Key::Escape) {
            self.drag = None;
            doc.cancel_gesture();
        }
        roll.keyboard(ui, doc, cursor);
        for (k, value) in [(Key::Num2, 0), (Key::Num3, 1), (Key::Num4, 2), (Key::Num5, 3), (Key::Num6, 4), (Key::Num7, 5)] {
            if key(k) {
                self.set_value(doc, roll, value, self.dotted);
            }
        }
        if key(Key::Period) {
            self.set_value(doc, roll, self.value, !self.dotted);
        }
        if key(Key::Plus) || key(Key::Equals) {
            Self::alter(doc, roll, 1);
        }
        if key(Key::Minus) {
            Self::alter(doc, roll, -1);
        }
        if key(Key::R) {
            Self::respell(doc, roll);
        }
    }

    /// Show the staff. `cursor` is the play position in ticks.
    pub fn ui(&mut self, ui: &mut Ui, doc: &mut Doc, roll: &mut PianoRoll, cursor: f64, playing: bool, out: &mut Vec<RollEvent>) {
        let Some(seg_id) = roll.segment.filter(|id| doc.comp().segment(*id).is_some()) else {
            self.placed = None;
            self.drag = None;
            ui.centered_and_justified(|ui| ui.weak("Select a segment to see its notation"));
            return;
        };
        self.keyboard(ui, doc, roll, cursor as Tick);
        let comp = doc.comp().clone();
        let Some(seg) = comp.segment(seg_id) else { return };
        let layout = match &self.cache {
            Some((revision, id, layout)) if *revision == doc.revision && *id == seg.id => layout.clone(),
            _ => {
                let layout = Arc::new(cc_engrave::layout(seg, comp.meter()));
                self.cache = Some((doc.revision, seg.id, layout.clone()));
                layout
            }
        };

        if ui.rect_contains_pointer(ui.max_rect()) {
            let zoom = ui.input(|i| i.zoom_delta());
            self.space = (self.space * zoom).clamp(5.0, 24.0);
        }
        let s = self.space;
        let ink = ui.visuals().strong_text_color();
        let font = FontId::new(4.0 * s, FontFamily::Name(MUSIC_FONT.into()));

        egui::Frame::new().fill(ui.visuals().extreme_bg_color).show(ui, |ui| {
            egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                let margin = vec2(2.0 * s, s);
                let size = vec2(layout.width, layout.height) * s + margin * 2.0;
                let (rect, response) = ui.allocate_exact_size(size.max(ui.available_size()), Sense::click_and_drag());
                let origin = rect.min + margin;
                self.placed = Some(Placed { origin, space: s, layout: layout.clone() });
                let to = |x: f32, y: f32| origin + vec2(x, y) * s;
                let painter = ui.painter_at(rect);
                // Visible stretch in staff spaces, with room for wide glyphs.
                let clip = ui.clip_rect();
                let (lo, hi) = ((clip.left() - origin.x) / s - 4.0, (clip.right() - origin.x) / s + 4.0);

                for l in layout.lines.iter().filter(|l| l.x1 >= lo && l.x0 <= hi) {
                    let stroke = Stroke::new((l.width * s).max(1.0), ink);
                    painter.line_segment([to(l.x0, l.y0), to(l.x1, l.y1)], stroke);
                }
                for b in layout.beams.iter().filter(|b| b.x1 >= lo && b.x0 <= hi) {
                    painter.rect_filled(Rect::from_min_max(to(b.x0, b.y0), to(b.x1, b.y1)), 0.0, ink);
                }
                for t in layout.ties.iter().filter(|t| t.x1 >= lo && t.x0 <= hi) {
                    let bulge = (0.4 + 0.06 * (t.x1 - t.x0)).min(1.1) * if t.below { 1.0 } else { -1.0 };
                    let points = [
                        to(t.x0, t.y),
                        to(t.x0 + (t.x1 - t.x0) * 0.25, t.y + bulge),
                        to(t.x0 + (t.x1 - t.x0) * 0.75, t.y + bulge),
                        to(t.x1, t.y),
                    ];
                    let stroke = Stroke::new((0.16 * s).max(1.2), ink);
                    painter.add(CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, stroke));
                }

                // A glyph's origin is on its baseline, which egui places below the row top.
                let mut galleys: HashMap<(Sym, Color32), (Arc<Galley>, f32)> = HashMap::new();
                let mut glyph = |x: f32, y: f32, sym: Sym, color: Color32| {
                    let (galley, baseline) = galleys.entry((sym, color)).or_insert_with(|| {
                        let galley = painter.layout_no_wrap(sym.char().to_string(), font.clone(), color);
                        let baseline = galley
                            .rows
                            .first()
                            .and_then(|row| row.row.glyphs.first().map(|glyph| row.pos.y + glyph.pos.y))
                            .unwrap_or(0.0);
                        (galley, baseline)
                    });
                    painter.galley(to(x, y) - vec2(0.0, *baseline), galley.clone(), color);
                };
                for g in layout.glyphs.iter().filter(|g| g.x >= lo && g.x <= hi) {
                    glyph(g.x, g.y, g.sym, ink);
                }
                for h in layout.heads.iter().filter(|h| h.x >= lo && h.x <= hi && roll.selection.contains(&h.note)) {
                    glyph(h.x, h.y, Sym::Head { value: h.value }, SELECTED);
                }

                if let Some((first, last)) = layout.span() {
                    if cursor >= first as f64 && cursor <= last as f64 {
                        let x = to(layout.x_at(cursor), 0.0).x;
                        painter.vline(x, rect.y_range(), Stroke::new(1.5, Color32::from_rgb(255, 90, 70)));
                        if playing && self.follow {
                            let ahead = Rect::from_x_y_ranges(x - 4.0 * s..=x + 16.0 * s, clip.y_range());
                            ui.scroll_to_rect(ahead, None);
                        }
                    }
                }

                // ---- editing ----
                let at = |p: Pos2| ((p.x - origin.x) / s, (p.y - origin.y) / s);
                let note_at = |p: Pos2| {
                    let (x, y) = at(p);
                    layout.head_at(x, y).and_then(|h| seg.note(h.note)).copied()
                };
                let grid = if roll.snap > 1 { roll.snap } else { UNIT };
                // Where a new note would go: start within the segment and key.
                let target = |p: Pos2| {
                    let (x, y) = at(p);
                    let (first, last) = layout.span()?;
                    if x < layout.x_at(first as f64) - 1.0 || x > layout.width {
                        return None;
                    }
                    let (staff, step) = layout.step_at(y);
                    let pitch = natural_pitch(step);
                    let tick = snap_tick(&comp, (layout.tick_at(x).floor() as Tick).min(last - 1), grid, true);
                    let start = tick - seg.start;
                    ((0..seg.len).contains(&start) && (0..=127).contains(&pitch)).then_some((start, pitch as u8, staff, step))
                };
                let shift = ui.input(|i| i.modifiers.shift);
                let hovered = response.hover_pos().and_then(note_at);

                if response.secondary_clicked() {
                    if let Some(n) = response.interact_pointer_pos().and_then(note_at) {
                        roll.selection.remove(&n.id);
                        doc.apply(Command::RemoveNotes { segment: seg_id, ids: vec![n.id] });
                    }
                }

                if response.drag_started_by(PointerButton::Primary) {
                    let press = ui.input(|i| i.pointer.press_origin());
                    if let Some((press, n)) = press.and_then(|p| Some((p, note_at(p)?))) {
                        if !roll.selection.contains(&n.id) {
                            if !shift {
                                roll.selection.clear();
                            }
                            roll.selection.insert(n.id);
                        }
                        let originals = seg.notes().iter().filter(|n| roll.selection.contains(&n.id)).copied().collect();
                        doc.begin_gesture();
                        self.drag = Some(Drag { layout: layout.clone(), press: at(press), grabbed: n, originals, last: (0, 0) });
                    }
                }
                if let (Some(drag), Some(p)) = (&mut self.drag, response.interact_pointer_pos()) {
                    if response.dragged() {
                        let (x, y) = at(p);
                        let steps = ((drag.press.1 - y) / 0.5).round() as i32;
                        let snapped = |x: f32| (drag.layout.tick_at(x) / grid as f64).round() as Tick * grid;
                        let earliest = drag.originals.iter().map(|n| n.start).min().unwrap_or(0);
                        let dt = (snapped(x) - snapped(drag.press.0)).max(-earliest);
                        let moved: Option<Vec<Note>> =
                            drag.originals.iter().map(|n| step_shifted(n.shifted(dt, 0), steps)).collect();
                        if let Some(notes) = moved.filter(|_| (dt, steps) != drag.last) {
                            if (dt, steps) == (0, 0) {
                                doc.gesture_revert();
                            } else {
                                let change = Command::ChangeNotes { segment: seg_id, notes };
                                let cmd = PianoRoll::growing(doc.base(), seg_id, change);
                                doc.gesture(&Command::Batch { label: "Move notes".into(), commands: vec![cmd] });
                            }
                            if steps != drag.last.1 {
                                if let Some(n) = step_shifted(drag.grabbed, steps) {
                                    out.push(RollEvent::Audition { pitch: n.pitch, vel: n.vel });
                                }
                            }
                            drag.last = (dt, steps);
                        }
                    }
                }
                if response.drag_stopped() && self.drag.take().is_some() {
                    doc.end_gesture();
                }

                if response.clicked() {
                    if let Some(p) = response.interact_pointer_pos() {
                        match (note_at(p), roll.tool) {
                            (Some(n), _) => {
                                if shift && roll.selection.contains(&n.id) {
                                    roll.selection.remove(&n.id);
                                } else {
                                    if !shift {
                                        roll.selection.clear();
                                    }
                                    roll.selection.insert(n.id);
                                }
                                out.push(RollEvent::Audition { pitch: n.pitch, vel: n.vel });
                            }
                            (None, Tool::Draw) => {
                                if let Some((start, pitch, ..)) = target(p) {
                                    let id = doc.comp().next_id();
                                    let add = Command::AddNotes { segment: seg_id, notes: vec![Note::new(start, self.len(), pitch, 100)] };
                                    if doc.apply(PianoRoll::growing(doc.comp(), seg_id, add)) {
                                        roll.selection = [id].into();
                                        out.push(RollEvent::Audition { pitch, vel: 100 });
                                    }
                                }
                            }
                            (None, Tool::Select) => {
                                roll.selection.clear();
                                out.push(RollEvent::Seek(layout.tick_at(at(p).0).round() as Tick));
                            }
                        }
                    }
                }

                if let Some(n) = hovered {
                    ui.ctx().set_cursor_icon(if self.drag.is_some() { CursorIcon::Grabbing } else { CursorIcon::Grab });
                    if self.drag.is_none() {
                        // The text font has no sharp or flat signs.
                        let letter = n.spelling.name().replace('♯', "#").replace('♭', "b").replace('𝄪', "x").replace('𝄫', "bb");
                        response.on_hover_text_at_pointer(format!("{letter}{}", n.spelling.octave(n.pitch)));
                    }
                } else if roll.tool == Tool::Draw && self.drag.is_none() {
                    // Ghost of the note a click would add.
                    if let Some((start, _, staff, step)) = response.hover_pos().and_then(target) {
                        let x = layout.x_at((seg.start + start) as f64);
                        glyph(x, layout.y_of(staff, step), Sym::Head { value: self.value }, ink.gamma_multiply(0.35));
                    }
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_score::{Composition, Instrument, PPQ, Segment, Track};
    use egui::{Event, RawInput, pos2};

    /// Drives the staff view without a window.
    struct Rig {
        ctx: egui::Context,
        view: StaffView,
        roll: PianoRoll,
        doc: Doc,
        out: Vec<RollEvent>,
        time: f64,
    }

    impl Rig {
        fn new(notes: Vec<Note>) -> Rig {
            let seg = Segment::new("s", 0, 8 * PPQ).with_notes(notes);
            let track = Track::new("t", Instrument::None).with_segment(seg);
            let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
            let mut roll = PianoRoll::default();
            roll.open(comp.tracks()[0].segments().first().map(|s| s.id));
            let ctx = egui::Context::default();
            install_font(&ctx);
            let mut rig = Rig { ctx, view: StaffView::default(), roll, doc: Doc::new(comp), out: Vec::new(), time: 0.0 };
            rig.frame(vec![]);
            rig.frame(vec![]);
            rig
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 700.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (view, roll, doc, out) = (&mut self.view, &mut self.roll, &mut self.doc, &mut self.out);
            let mut output = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| view.ui(ui, doc, roll, 0.0, false, out));
            });
            output.textures_delta.clear();
        }

        /// Screen position of a tick and a diatonic step on the first staff.
        fn at(&self, tick: Tick, step: i32) -> Pos2 {
            let p = self.view.placed.clone().unwrap();
            p.origin + vec2(p.layout.x_at(tick as f64) + 0.5, p.layout.y_of(0, step)) * p.space
        }

        /// Centre of the first head of a note.
        fn head(&self, id: Id) -> Pos2 {
            let p = self.view.placed.clone().unwrap();
            let h = p.layout.heads.iter().find(|h| h.note == id).unwrap();
            p.origin + vec2(h.x + h.width / 2.0, h.y) * p.space
        }

        fn button(&self, pos: Pos2, button: PointerButton, pressed: bool) -> Event {
            Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }
        }

        fn click_with(&mut self, pos: Pos2, button: PointerButton) {
            self.frame(vec![Event::PointerMoved(pos)]);
            self.frame(vec![self.button(pos, button, true)]);
            self.frame(vec![self.button(pos, button, false)]);
            self.frame(vec![]);
        }

        fn click(&mut self, pos: Pos2) {
            self.click_with(pos, PointerButton::Primary);
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.frame(vec![Event::PointerMoved(from)]);
            self.frame(vec![self.button(from, PointerButton::Primary, true)]);
            for i in 1..=4 {
                self.frame(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 4.0))]);
            }
            self.frame(vec![self.button(to, PointerButton::Primary, false)]);
            self.frame(vec![]);
        }

        fn key(&mut self, key: Key) {
            let event = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            self.frame(vec![event(true)]);
            self.frame(vec![event(false)]);
        }

        fn notes(&self) -> Vec<Note> {
            self.doc.comp().segment(self.roll.segment.unwrap()).unwrap().notes().to_vec()
        }

        fn written(&self) -> Vec<(Tick, Tick, String)> {
            self.notes().iter().map(|n| (n.start, n.dur, format!("{}{}", n.spelling.name(), n.spelling.octave(n.pitch)))).collect()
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

    // Diatonic steps: octave × 7 + step.
    const C4: i32 = 28;
    const G4: i32 = 32;
    const B4: i32 = 34;

    #[test]
    fn click_adds_a_note_on_the_line_and_beat_under_the_pointer() {
        let mut rig = Rig::new(vec![Note::new(0, PPQ, 60, 100), Note::new(PPQ, PPQ, 62, 100)]);
        // On the G line above the second note.
        let p = rig.at(PPQ, G4);
        rig.click(p);
        assert_eq!(rig.written(), [(0, PPQ, "C4".into()), (PPQ, PPQ, "D4".into()), (PPQ, PPQ, "G4".into())]);
        assert_eq!(rig.undo_steps(), 1);
        assert!(rig.out.contains(&RollEvent::Audition { pitch: 67, vel: 100 }));
        // The new note is selected, so length and accidental keys act on it.
        rig.key(Key::Num4);
        rig.key(Key::Minus);
        assert_eq!(rig.written()[2], (PPQ, PPQ / 2, "G♭4".into()));
        // An empty bar spreads its beats evenly: a click three quarters in is beat four.
        rig.key(Key::Num5);
        rig.roll.snap = PPQ;
        let (a, b) = (rig.at(4 * PPQ, B4), rig.at(8 * PPQ, B4));
        rig.click(pos2(a.x + (b.x - a.x) * 0.8, a.y));
        assert_eq!(rig.written().last().unwrap(), &(7 * PPQ, PPQ, "B4".into()));
    }

    #[test]
    fn select_tool_does_not_add_notes() {
        let mut rig = Rig::new(vec![Note::new(0, PPQ, 60, 100)]);
        rig.roll.tool = Tool::Select;
        let p = rig.at(2 * PPQ, G4);
        rig.click(p);
        assert_eq!(rig.notes().len(), 1);
        assert!(rig.out.iter().any(|e| matches!(e, RollEvent::Seek(_))));
    }

    #[test]
    fn dragging_a_head_moves_the_selection_by_staff_steps() {
        let mut sharp = Note::new(PPQ, PPQ, 66, 100);
        sharp.spelling = Spelling { step: 3, alter: 1 };
        let mut rig = Rig::new(vec![Note::new(0, PPQ, 60, 100), sharp]);
        let ids: Vec<Id> = rig.notes().iter().map(|n| n.id).collect();
        rig.roll.selection = ids.iter().copied().collect();
        // Up a third: C → E, F♯ → A♯. The accidental travels with the note.
        let from = rig.head(ids[0]);
        let space = rig.view.placed.clone().unwrap().space;
        rig.drag(from, from - vec2(0.0, space));
        assert_eq!(rig.written(), [(0, PPQ, "E4".into()), (PPQ, PPQ, "A♯4".into())]);
        assert_eq!(rig.undo_steps(), 1, "a drag is one undo step");
        // Sideways: one beat later.
        let from = rig.head(ids[0]);
        let to = pos2(rig.at(PPQ, C4).x, from.y);
        rig.drag(from, to);
        assert_eq!(rig.written(), [(PPQ, PPQ, "E4".into()), (2 * PPQ, PPQ, "A♯4".into())]);
    }

    #[test]
    fn right_click_deletes_and_respell_keeps_the_pitch() {
        let mut rig = Rig::new(vec![Note::new(0, PPQ, 61, 100), Note::new(PPQ, PPQ, 64, 100)]);
        let ids: Vec<Id> = rig.notes().iter().map(|n| n.id).collect();
        let p = rig.head(ids[0]);
        rig.click(p);
        rig.key(Key::R);
        assert_eq!(rig.written()[0], (0, PPQ, "D♭4".into()));
        assert_eq!(rig.notes()[0].pitch, 61);
        let p = rig.head(ids[1]);
        rig.click_with(p, PointerButton::Secondary);
        assert_eq!(rig.written(), [(0, PPQ, "D♭4".into())]);
    }
}
