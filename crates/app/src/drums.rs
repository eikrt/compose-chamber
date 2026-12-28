//! Drum machine: a step grid over the open segment, one row per drum sound.
//!
//! Hits are ordinary notes, so everything else (piano roll, staff, MIDI recording,
//! step input, export) sees the same pattern. A step is one unit of the snap grid.

use crate::doc::Doc;
use crate::pianoroll::{PianoRoll, RollEvent};
use cc_score::{Command, Id, Instrument, Note, PPQ, Segment, Spelling, Tick};
use eframe::egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
use std::collections::{BTreeSet, HashMap, HashSet};

const HEAD_W: f32 = 132.0;
const RULER_H: f32 = 22.0;
const ROW_H: f32 = 26.0;

/// Rows shown for a drum kit before anything is entered.
const DEFAULT_ROWS: [u8; 11] = [36, 37, 38, 39, 42, 43, 46, 47, 49, 50, 51];

/// General MIDI percussion names, from key 35.
const GM_NAMES: [&str; 47] = [
    "Kick 2", "Kick", "Side stick", "Snare", "Clap", "Snare 2", "Low floor tom", "Closed hi-hat",
    "High floor tom", "Pedal hi-hat", "Low tom", "Open hi-hat", "Low-mid tom", "High-mid tom", "Crash",
    "High tom", "Ride", "China", "Ride bell", "Tambourine", "Splash", "Cowbell", "Crash 2", "Vibraslap",
    "Ride 2", "High bongo", "Low bongo", "Mute high conga", "Open high conga", "Low conga", "High timbale",
    "Low timbale", "High agogo", "Low agogo", "Cabasa", "Maracas", "Short whistle", "Long whistle",
    "Short guiro", "Long guiro", "Claves", "High wood block", "Low wood block", "Mute cuica", "Open cuica",
    "Mute triangle", "Open triangle",
];

/// What a row is called: the drum on a kit, the note otherwise.
pub fn row_name(pitch: u8, kit: bool) -> String {
    match GM_NAMES.get((pitch as usize).wrapping_sub(35)) {
        Some(name) if kit => name.to_string(),
        _ => {
            let s = Spelling::default_for(pitch);
            format!("{}{}", s.name(), s.octave(pitch))
        }
    }
}

/// Whether an instrument is a percussion kit (SoundFont bank 128).
pub fn is_kit(instrument: &Instrument) -> bool {
    matches!(instrument, Instrument::SoundFont { bank: 128, .. })
}

/// Cells being painted in one drag. Edits are rebuilt from the start of the drag.
struct Paint {
    add: bool,
    added: Vec<Note>,
    removed: Vec<Id>,
    touched: HashSet<(u8, Tick)>,
}

/// Where the last frame drew the grid.
#[derive(Clone)]
pub struct Geom {
    pub grid: Rect,
    pub cell_w: f32,
    pub scroll: Vec2,
    /// Key of each row, top to bottom.
    pub rows: Vec<u8>,
    pub steps: Tick,
}

impl Geom {
    pub fn cell(&self, row: usize, step: Tick) -> Rect {
        let min = pos2(
            self.grid.left() + step as f32 * self.cell_w - self.scroll.x,
            self.grid.top() + row as f32 * ROW_H - self.scroll.y,
        );
        Rect::from_min_size(min, vec2(self.cell_w, ROW_H))
    }

    fn cell_at(&self, p: Pos2) -> Option<(usize, Tick)> {
        if !self.grid.contains(p) {
            return None;
        }
        let row = ((p.y - self.grid.top() + self.scroll.y) / ROW_H).floor() as usize;
        let step = ((p.x - self.grid.left() + self.scroll.x) / self.cell_w).floor() as Tick;
        (row < self.rows.len() && (0..self.steps).contains(&step)).then_some((row, step))
    }
}

pub struct DrumGrid {
    /// Width of a step in pixels.
    pub cell_w: f32,
    /// Rows added by hand, on top of the kit's usual ones and those in use.
    extra: Vec<u8>,
    scroll: Vec2,
    paint: Option<Paint>,
    pub geom: Option<Geom>,
}

impl Default for DrumGrid {
    fn default() -> Self {
        DrumGrid { cell_w: 30.0, extra: Vec::new(), scroll: Vec2::ZERO, paint: None, geom: None }
    }
}

impl DrumGrid {
    pub fn add_row(&mut self, pitch: u8) {
        if !self.extra.contains(&pitch) {
            self.extra.push(pitch);
        }
    }

    /// Keys with a row, highest first.
    fn rows(&self, seg: &Segment, kit: bool) -> Vec<u8> {
        let mut rows: BTreeSet<u8> = seg.notes().iter().map(|n| n.pitch).collect();
        rows.extend(&self.extra);
        if kit || rows.is_empty() {
            rows.extend(DEFAULT_ROWS);
        }
        rows.into_iter().rev().collect()
    }

    /// Show the grid. `cursor` is the play position in ticks.
    pub fn ui(&mut self, ui: &mut Ui, doc: &mut Doc, roll: &PianoRoll, cursor: f64, playing: bool, out: &mut Vec<RollEvent>) {
        let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let rect = response.rect;
        let comp = doc.comp().clone();
        let open = roll.segment.and_then(|id| Some((comp.locate_segment(id)?.0, comp.segment(id)?)));
        let Some((track, seg)) = open else {
            self.geom = None;
            self.paint = None;
            let hint = "Add a drum track, then pick a segment to program";
            painter.text(rect.center(), Align2::CENTER_CENTER, hint, FontId::proportional(16.0), Color32::from_gray(140));
            return;
        };
        let kit = is_kit(&comp.tracks()[track].instrument);
        let step = if roll.snap > 1 { roll.snap } else { PPQ / 4 };
        let steps = (seg.len + step - 1) / step;
        let rows = self.rows(seg, kit);
        let grid = Rect::from_min_max(pos2(rect.left() + HEAD_W, rect.top() + RULER_H), rect.max);

        if response.hovered() {
            self.scroll -= ui.input(|i| i.smooth_scroll_delta());
        }
        // Where the cursor is within one pass of the pattern.
        let rel = cursor - seg.start as f64;
        let in_pattern = rel >= 0.0 && rel < (seg.len * (seg.repeats as Tick + 1)) as f64;
        let cursor_x = (rel.rem_euclid(seg.len as f64) / step as f64) as f32 * self.cell_w;
        if playing && in_pattern && (cursor_x < self.scroll.x || cursor_x > self.scroll.x + grid.width() - self.cell_w) {
            self.scroll.x = cursor_x - self.cell_w;
        }
        let room = vec2(steps as f32 * self.cell_w - grid.width(), rows.len() as f32 * ROW_H - grid.height());
        self.scroll = self.scroll.clamp(Vec2::ZERO, room.max(Vec2::ZERO));
        let geom = Geom { grid, cell_w: self.cell_w, scroll: self.scroll, rows: rows.clone(), steps };
        self.geom = Some(geom.clone());

        // Hits by cell: loudest velocity and the notes there.
        let mut cells: HashMap<(u8, Tick), (u8, Vec<Id>)> = HashMap::new();
        for n in seg.notes().iter().filter(|n| n.start < seg.len) {
            let cell = cells.entry((n.pitch, n.start.div_euclid(step))).or_default();
            cell.0 = cell.0.max(n.vel);
            cell.1.push(n.id);
        }

        // ---- paint ----
        painter.rect_filled(rect, 0.0, Color32::from_gray(28));
        let cells_painter = painter.with_clip_rect(grid);
        let first = (self.scroll.x / self.cell_w).floor() as Tick;
        let last = (((self.scroll.x + grid.width()) / self.cell_w).ceil() as Tick).min(steps);
        let meter = comp.meter();
        for i in first..last {
            let tick = seg.start + i * step;
            let (bar, bar_start, sig) = meter.bar_at(tick);
            let beat = (tick - bar_start) / sig.beat_ticks();
            let on_beat = (tick - bar_start) % sig.beat_ticks() == 0;
            let shade = if beat % 2 == 0 { 56 } else { 44 };
            for (r, &pitch) in rows.iter().enumerate() {
                let cell = geom.cell(r, i).shrink(2.0);
                let color = match cells.get(&(pitch, i)) {
                    Some((vel, _)) => {
                        let t = *vel as f32 / 127.0;
                        Color32::from_rgb((130.0 + 125.0 * t) as u8, (70.0 + 110.0 * t) as u8, 40)
                    }
                    None => Color32::from_gray(if on_beat { shade + 10 } else { shade }),
                };
                cells_painter.rect_filled(cell, 3.0, color);
            }
            if tick == bar_start {
                let x = geom.cell(0, i).left();
                painter.with_clip_rect(rect.with_min_x(grid.left())).vline(x, rect.y_range(), Stroke::new(1.0, Color32::from_gray(110)));
                let at = pos2(x + 4.0, rect.top() + RULER_H / 2.0);
                painter.with_clip_rect(rect.with_min_x(grid.left())).text(
                    at,
                    Align2::LEFT_CENTER,
                    (bar + 1).to_string(),
                    FontId::proportional(12.0),
                    Color32::from_gray(170),
                );
            }
        }
        let heads = painter.with_clip_rect(Rect::from_min_max(pos2(rect.left(), grid.top()), pos2(grid.left(), rect.bottom())));
        for (r, &pitch) in rows.iter().enumerate() {
            let row = geom.cell(r, 0);
            let head = Rect::from_min_max(pos2(rect.left(), row.top()), pos2(grid.left(), row.bottom())).shrink(2.0);
            heads.rect_filled(head, 3.0, Color32::from_gray(48));
            heads.text(
                head.left_center() + vec2(8.0, 0.0),
                Align2::LEFT_CENTER,
                row_name(pitch, kit),
                FontId::proportional(13.0),
                Color32::from_gray(210),
            );
        }
        if in_pattern {
            let x = grid.left() + cursor_x - self.scroll.x;
            cells_painter.vline(x, grid.y_range(), Stroke::new(1.5, Color32::from_rgb(255, 90, 70)));
        }

        // ---- edit ----
        let (pressed, down, pos) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.interact_pos()));
        if pressed && response.hovered() {
            if let Some(p) = pos {
                if let Some((r, i)) = geom.cell_at(p) {
                    let add = !cells.contains_key(&(rows[r], i));
                    doc.begin_gesture();
                    self.paint = Some(Paint { add, added: Vec::new(), removed: Vec::new(), touched: HashSet::new() });
                } else if p.x < grid.left() && p.y >= grid.top() {
                    // A row's name plays its sound.
                    let r = ((p.y - grid.top() + self.scroll.y) / ROW_H).floor() as usize;
                    if let Some(&pitch) = rows.get(r) {
                        out.push(RollEvent::Audition { pitch, vel: 100 });
                    }
                } else if p.x >= grid.left() {
                    let i = ((p.x - grid.left() + self.scroll.x) / self.cell_w).floor() as Tick;
                    out.push(RollEvent::Seek(seg.start + i.clamp(0, steps) * step));
                }
            }
        }
        if let (true, Some(paint), Some((r, i))) = (down, &mut self.paint, pos.and_then(|p| geom.cell_at(p))) {
            let pitch = rows[r];
            if paint.touched.insert((pitch, i)) {
                let there: Vec<Id> = doc
                    .base()
                    .segment(seg.id)
                    .map(|s| s.notes().iter().filter(|n| n.pitch == pitch && n.start.div_euclid(step) == i).map(|n| n.id).collect())
                    .unwrap_or_default();
                if paint.add && there.is_empty() {
                    let len = step.min(seg.len - i * step).max(1);
                    paint.added.push(Note::new(i * step, len, pitch, 100));
                    out.push(RollEvent::Audition { pitch, vel: 100 });
                } else if !paint.add {
                    paint.removed.extend(there);
                }
                let mut commands = Vec::new();
                if !paint.added.is_empty() {
                    commands.push(Command::AddNotes { segment: seg.id, notes: paint.added.clone() });
                }
                if !paint.removed.is_empty() {
                    commands.push(Command::RemoveNotes { segment: seg.id, ids: paint.removed.clone() });
                }
                if !commands.is_empty() {
                    let label = if paint.add { "Add hits" } else { "Remove hits" };
                    doc.gesture(&Command::Batch { label: label.into(), commands });
                }
            }
        }
        if !down && self.paint.take().is_some() {
            doc.end_gesture();
        }

        // Right-click steps a hit through soft, normal and accented.
        if response.secondary_clicked() {
            let hit = response.interact_pointer_pos().and_then(|p| geom.cell_at(p)).and_then(|(r, i)| cells.get(&(rows[r], i)));
            if let Some((vel, ids)) = hit {
                let next = match vel {
                    0..=89 => 100,
                    90..=119 => 127,
                    _ => 70,
                };
                let notes: Vec<Note> = seg.notes().iter().filter(|n| ids.contains(&n.id)).map(|n| Note { vel: next, ..*n }).collect();
                if let Some(n) = notes.first() {
                    out.push(RollEvent::Audition { pitch: n.pitch, vel: next });
                }
                doc.apply(Command::Batch {
                    label: "Change accent".into(),
                    commands: vec![Command::ChangeNotes { segment: seg.id, notes }],
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_score::{Composition, Track};
    use eframe::egui::{self, Event, Modifiers, PointerButton, RawInput};

    /// Drives the grid without a window.
    struct Rig {
        ctx: egui::Context,
        grid: DrumGrid,
        roll: PianoRoll,
        doc: Doc,
        out: Vec<RollEvent>,
        time: f64,
    }

    impl Rig {
        fn new(notes: Vec<Note>) -> Rig {
            let seg = Segment::new("s", 0, 4 * PPQ).with_notes(notes);
            let track = Track::new("Drums", Instrument::drums()).with_segment(seg);
            let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
            let mut roll = PianoRoll::default();
            roll.open(comp.tracks()[0].segments().first().map(|s| s.id));
            let mut rig =
                Rig { ctx: egui::Context::default(), grid: DrumGrid::default(), roll, doc: Doc::new(comp), out: Vec::new(), time: 0.0 };
            rig.frame(vec![]);
            rig.frame(vec![]);
            rig
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 600.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (grid, roll, doc, out) = (&mut self.grid, &self.roll, &mut self.doc, &mut self.out);
            let mut output = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| grid.ui(ui, doc, roll, 0.0, false, out));
            });
            output.textures_delta.clear();
        }

        fn cell(&self, pitch: u8, step: Tick) -> Pos2 {
            let g = self.grid.geom.clone().unwrap();
            let row = g.rows.iter().position(|p| *p == pitch).unwrap();
            g.cell(row, step).center()
        }

        fn button(&self, pos: Pos2, button: PointerButton, pressed: bool) -> Event {
            Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }
        }

        fn drag(&mut self, from: Pos2, to: Pos2, button: PointerButton) {
            self.frame(vec![Event::PointerMoved(from)]);
            self.frame(vec![self.button(from, button, true)]);
            for i in 1..=8 {
                self.frame(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 8.0))]);
            }
            self.frame(vec![self.button(to, button, false)]);
            self.frame(vec![]);
        }

        fn click(&mut self, pos: Pos2) {
            self.drag(pos, pos, PointerButton::Primary);
        }

        fn hits(&self) -> Vec<(Tick, u8, u8)> {
            let seg = self.doc.comp().segment(self.roll.segment.unwrap()).unwrap();
            seg.notes().iter().map(|n| (n.start, n.pitch, n.vel)).collect()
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
    fn clicking_a_cell_toggles_a_hit() {
        let mut rig = Rig::new(vec![]);
        // Sixteenth steps: step 4 is beat two.
        let p = rig.cell(38, 4);
        rig.click(p);
        assert_eq!(rig.hits(), [(PPQ, 38, 100)]);
        assert!(rig.out.contains(&RollEvent::Audition { pitch: 38, vel: 100 }));
        // Right-click accents it.
        rig.drag(p, p, PointerButton::Secondary);
        assert_eq!(rig.hits(), [(PPQ, 38, 127)]);
        rig.click(p);
        assert!(rig.hits().is_empty());
    }

    #[test]
    fn dragging_paints_a_run_as_one_undo_step() {
        // An off-grid hit, as recorded from a keyboard, shows in the cell it falls in.
        let mut rig = Rig::new(vec![Note::new(2 * PPQ / 4 + 13, 50, 42, 90)]);
        let (a, b) = (rig.cell(42, 0), rig.cell(42, 3));
        rig.drag(a, b, PointerButton::Primary);
        let starts: Vec<Tick> = rig.hits().iter().map(|h| h.0).collect();
        assert_eq!(starts, [0, 240, 493, 720], "the cell already filled is left alone");
        assert_eq!(rig.undo_steps(), 1);
        // Starting on a filled cell erases instead.
        rig.drag(b, a, PointerButton::Primary);
        assert!(rig.hits().is_empty());
        assert_eq!(rig.undo_steps(), 2);
    }

    #[test]
    fn rows_cover_the_kit_and_whatever_is_used() {
        let grid = DrumGrid::default();
        let seg = Segment::new("s", 0, 960).with_notes(vec![Note::new(0, 10, 56, 100)]);
        let rows = grid.rows(&seg, true);
        assert!(rows.contains(&36) && rows.contains(&56));
        assert!(rows.windows(2).all(|w| w[0] > w[1]));
        // On a melodic instrument only the notes in use get rows.
        assert_eq!(grid.rows(&seg, false), [56]);
        assert_eq!(row_name(36, true), "Kick");
        assert_eq!(row_name(36, false), "C2");
    }
}
