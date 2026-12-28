//! Drum machine: a step grid over the open segment, one row per drum sound.
//!
//! Hits are ordinary notes, so everything else (piano roll, staff, MIDI recording,
//! step input, export) sees the same pattern. A step is one unit of the snap grid.
//!
//! Shift and a drag selects a block of cells (from the ruler: those steps of every
//! row), to copy, cut, clear and paste with the usual keys. A paste lands at the
//! start of the selection, or after it when the selection is what was just copied or
//! pasted, so that pasting again and again lays a pattern out end to end.

use crate::arrange::{BAR_W, scroll_bar};
use crate::doc::Doc;
use crate::pianoroll::{PianoRoll, RollEvent};
use cc_score::{Command, Id, Instrument, Note, PPQ, Segment, Spelling, Tick, Track, Tuned};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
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

/// What the row of a key is called on a track: a copy of a drum has the drum's name
/// and how many semitones from it it is tuned.
pub fn track_row_name(track: &Track, key: u8, kit: bool) -> String {
    match track.sound_of(key) {
        (sound, _) if sound == key => row_name(key, kit),
        (sound, 0) => format!("{} copy", row_name(sound, kit)),
        (sound, tune) => format!("{} {}{}", row_name(sound, kit), if tune < 0 { '−' } else { '+' }, tune.unsigned_abs()),
    }
}

/// Add a row that plays the sound of `key`'s row `shift` semitones from it. Returns
/// the key the new row is on: one nothing on the track uses.
pub fn duplicate_row(doc: &mut Doc, track: usize, key: u8, shift: i8) -> Option<u8> {
    let track = doc.comp().tracks().get(track)?.clone();
    let (sound, tune) = track.sound_of(key);
    let used: HashSet<u8> = track
        .segments()
        .iter()
        .flat_map(|s| s.notes().iter().map(|n| n.pitch))
        .chain(track.tuned().iter().flat_map(|t| [t.key, t.sound]))
        .chain(DEFAULT_ROWS)
        .chain([key])
        .collect();
    // Above the drums of a kit first, then below them.
    let free = (88..=127u8).chain((0..=26).rev()).chain(27..88).find(|k| !used.contains(k))?;
    let tune = (tune as i32 + shift as i32).clamp(-(Tuned::RANGE as i32), Tuned::RANGE as i32) as i8;
    let cmd = Command::SetTuned { track: track.id, key: free, tuned: Some((sound, tune)) };
    doc.apply(Command::Batch { label: "Duplicate drum".into(), commands: vec![cmd] }).then_some(free)
}

/// Take away a duplicated row, with its hits in every segment of the track.
pub fn remove_row(doc: &mut Doc, track: usize, key: u8) -> bool {
    let Some(track) = doc.comp().tracks().get(track).cloned() else { return false };
    let mut commands = Vec::new();
    let mut groups = HashSet::new();
    for seg in track.segments() {
        // Linked segments are one piece of music: its hits go once.
        if seg.link.is_some_and(|link| !groups.insert(link)) {
            continue;
        }
        let ids: Vec<Id> = seg.notes().iter().filter(|n| n.pitch == key).map(|n| n.id).collect();
        if !ids.is_empty() {
            commands.push(Command::RemoveNotes { segment: seg.id, ids });
        }
    }
    commands.push(Command::SetTuned { track: track.id, key, tuned: None });
    doc.apply(Command::Batch { label: "Remove drum".into(), commands })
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

/// A block of cells: some rows, by key, over a stretch of the segment in ticks.
#[derive(Clone, Debug, PartialEq)]
pub struct Area {
    pub keys: Vec<u8>,
    pub from: Tick,
    pub to: Tick,
}

impl Area {
    fn holds(&self, n: &Note) -> bool {
        (self.from..self.to).contains(&n.start) && self.keys.contains(&n.pitch)
    }
}

/// Copied hits, timed from the start of the area they were in.
struct Clip {
    keys: Vec<u8>,
    width: Tick,
    notes: Vec<Note>,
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

    /// The cell at a point, or the nearest one to a point outside the grid.
    fn cell_near(&self, p: Pos2) -> (usize, Tick) {
        let row = ((p.y - self.grid.top() + self.scroll.y) / ROW_H).floor().max(0.0) as usize;
        let step = ((p.x - self.grid.left() + self.scroll.x) / self.cell_w).floor() as Tick;
        (row.min(self.rows.len().saturating_sub(1)), step.clamp(0, (self.steps - 1).max(0)))
    }
}

pub struct DrumGrid {
    /// Width of a step in pixels.
    pub cell_w: f32,
    /// Rows added by hand, on top of the kit's usual ones and those in use.
    extra: Vec<u8>,
    scroll: Vec2,
    paint: Option<Paint>,
    /// The key of the row a context menu is open for.
    menu: Option<u8>,
    /// The selected block of cells.
    pub select: Option<Area>,
    /// Where a selecting drag began: its row (none from the ruler, which takes every
    /// row) and step.
    anchor: Option<(Option<usize>, Tick)>,
    clip: Option<Clip>,
    /// The area last copied from or pasted to: a paste with it still selected goes
    /// after it.
    last: Option<Area>,
    pub geom: Option<Geom>,
}

impl Default for DrumGrid {
    fn default() -> Self {
        DrumGrid {
            cell_w: 30.0,
            extra: Vec::new(),
            scroll: Vec2::ZERO,
            paint: None,
            menu: None,
            select: None,
            anchor: None,
            clip: None,
            last: None,
            geom: None,
        }
    }
}

impl DrumGrid {
    pub fn add_row(&mut self, pitch: u8) {
        if !self.extra.contains(&pitch) {
            self.extra.push(pitch);
        }
    }

    /// Copy the hits of the selected block.
    pub fn copy(&mut self, seg: &Segment) -> bool {
        let Some(area) = self.select.clone() else { return false };
        let notes = seg.notes().iter().filter(|n| n.start < seg.len && area.holds(n)).map(|n| Note { id: Id::NEW, start: n.start - area.from, ..*n }).collect();
        self.clip = Some(Clip { keys: area.keys.clone(), width: area.to - area.from, notes });
        self.last = Some(area);
        true
    }

    /// Take the hits out of the selected block.
    pub fn clear(&mut self, doc: &mut Doc, seg: &Segment, label: &str) -> bool {
        let Some(area) = &self.select else { return false };
        let ids: Vec<Id> = seg.notes().iter().filter(|n| area.holds(n)).map(|n| n.id).collect();
        self.last = None;
        !ids.is_empty() && doc.apply(Command::Batch { label: label.into(), commands: vec![Command::RemoveNotes { segment: seg.id, ids }] })
    }

    /// Put the copied hits in place of what is there, on the rows they came from, and
    /// select them. `cursor` is where they go with nothing selected.
    pub fn paste(&mut self, doc: &mut Doc, seg: &Segment, cursor: Tick) -> bool {
        let Some(clip) = &self.clip else { return false };
        let at = match &self.select {
            Some(area) if self.last.as_ref() == Some(area) => area.to,
            Some(area) => area.from,
            None => cursor,
        };
        if !(0..seg.len).contains(&at) {
            return false;
        }
        let area = Area { keys: clip.keys.clone(), from: at, to: (at + clip.width).min(seg.len) };
        let ids: Vec<Id> = seg.notes().iter().filter(|n| area.holds(n)).map(|n| n.id).collect();
        let notes: Vec<Note> = clip.notes.iter().map(|n| Note { start: n.start + at, ..*n }).filter(|n| n.start < seg.len).collect();
        let mut commands = Vec::new();
        if !ids.is_empty() {
            commands.push(Command::RemoveNotes { segment: seg.id, ids });
        }
        if !notes.is_empty() {
            commands.push(Command::AddNotes { segment: seg.id, notes });
        }
        if !commands.is_empty() && !doc.apply(Command::Batch { label: "Paste hits".into(), commands }) {
            return false;
        }
        self.select = Some(area.clone());
        self.last = Some(area);
        true
    }

    /// Keys with a row, highest first. A copy of a drum sits with the drum, the
    /// higher tuned above the lower.
    fn rows(&self, seg: &Segment, kit: bool, track: &Track) -> Vec<u8> {
        let mut rows: BTreeSet<u8> = seg.notes().iter().map(|n| n.pitch).collect();
        rows.extend(&self.extra);
        rows.extend(track.tuned().iter().flat_map(|t| [t.key, t.sound]));
        if kit || rows.is_empty() {
            rows.extend(DEFAULT_ROWS);
        }
        let mut rows: Vec<u8> = rows.into_iter().collect();
        rows.sort_by_key(|key| {
            let (sound, tune) = track.sound_of(*key);
            std::cmp::Reverse((sound, tune, *key))
        });
        rows
    }

    /// Show the grid. `cursor` is the play position in ticks.
    pub fn ui(&mut self, ui: &mut Ui, doc: &mut Doc, roll: &PianoRoll, cursor: f64, playing: bool, out: &mut Vec<RollEvent>) {
        let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        // The grid, with a scroll bar under it and one to its right, as in the track view.
        let rect = Rect::from_min_max(response.rect.min, (response.rect.max - Vec2::splat(BAR_W)).max(response.rect.min));
        let comp = doc.comp().clone();
        let open = roll.segment.and_then(|id| Some((comp.locate_segment(id)?.0, comp.segment(id)?)));
        let Some((track, seg)) = open else {
            self.geom = None;
            self.paint = None;
            self.anchor = None;
            self.select = None;
            let hint = "Add a drum track, then pick a segment to program";
            painter.text(rect.center(), Align2::CENTER_CENTER, hint, FontId::proportional(16.0), Color32::from_gray(140));
            return;
        };
        let kit = is_kit(&comp.tracks()[track].instrument);
        let step = if roll.snap > 1 { roll.snap } else { PPQ / 4 };
        let steps = (seg.len + step - 1) / step;
        let lane = &comp.tracks()[track];
        let rows = self.rows(seg, kit, lane);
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
        painter.rect_filled(response.rect, 0.0, Color32::from_gray(22));
        let along = Rect::from_min_max(pos2(grid.left(), rect.bottom()), pos2(grid.right(), response.rect.bottom()));
        scroll_bar(ui, &painter, response.id.with("steps"), along, true, grid.width(), room.x, &mut self.scroll.x);
        let down = Rect::from_min_max(pos2(rect.right(), grid.top()), pos2(response.rect.right(), grid.bottom()));
        scroll_bar(ui, &painter, response.id.with("rows"), down, false, grid.height(), room.y, &mut self.scroll.y);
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
                track_row_name(lane, pitch, kit),
                FontId::proportional(13.0),
                Color32::from_gray(210),
            );
        }
        if let Some(area) = &self.select {
            let (from, to) = (area.from as f32 / step as f32 * self.cell_w, area.to as f32 / step as f32 * self.cell_w);
            let x = (grid.left() - self.scroll.x + from)..=(grid.left() - self.scroll.x + to);
            let mut around: Option<Rect> = None;
            for r in (0..rows.len()).filter(|r| area.keys.contains(&rows[*r])) {
                let row = Rect::from_x_y_ranges(x.clone(), geom.cell(r, 0).y_range());
                cells_painter.rect_filled(row, 0.0, Color32::from_rgba_unmultiplied(120, 170, 255, 36));
                around = Some(around.map_or(row, |a| a.union(row)));
            }
            if let Some(around) = around {
                cells_painter.rect_stroke(around, 2.0, Stroke::new(1.5, Color32::from_rgb(140, 185, 255)), egui::StrokeKind::Inside);
            }
        }
        if in_pattern {
            let x = grid.left() + cursor_x - self.scroll.x;
            cells_painter.vline(x, grid.y_range(), Stroke::new(1.5, Color32::from_rgb(255, 90, 70)));
        }

        // ---- edit ----
        let (pressed, down, pos) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.interact_pos()));
        let shift = ui.input(|i| i.modifiers.shift);
        if pressed && response.hovered() && shift {
            // Shift and a drag selects a block; from the ruler, those steps of every row.
            if let Some(p) = pos.filter(|p| p.x >= grid.left()) {
                self.anchor = Some(((p.y >= grid.top()).then_some(geom.cell_near(p).0), geom.cell_near(p).1));
            }
        } else if pressed && response.hovered() {
            if let Some(p) = pos {
                if let Some((r, i)) = geom.cell_at(p) {
                    self.select = None;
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
        if let (true, Some((row, from)), Some(p)) = (down, self.anchor, pos) {
            let (r, i) = geom.cell_near(p);
            let (top, bottom) = row.map_or((0, rows.len() - 1), |a| (a.min(r), a.max(r).min(rows.len() - 1)));
            self.select = Some(Area { keys: rows[top..=bottom].to_vec(), from: from.min(i) * step, to: (from.max(i) + 1) * step });
        }
        if !down {
            self.anchor = None;
        }
        if !ui.ctx().egui_wants_keyboard_input() {
            let (mut copy, mut cut, mut paste) = (false, false, false);
            ui.input(|i| {
                for e in &i.events {
                    match e {
                        egui::Event::Copy => copy = true,
                        egui::Event::Cut => cut = true,
                        egui::Event::Paste(_) => paste = true,
                        _ => {}
                    }
                }
            });
            let key = |m: egui::Modifiers, k: egui::Key| ui.input_mut(|i| i.consume_key(m, k));
            if (copy || cut) && self.copy(seg) {
                // The window system hands a paste on only when its clipboard holds text.
                ui.ctx().copy_text("drum hits".into());
            }
            if cut {
                self.clear(doc, seg, "Cut hits");
            } else if paste {
                let at = if in_pattern { (rel.rem_euclid(seg.len as f64) as Tick).div_euclid(step) * step } else { 0 };
                self.paste(doc, seg, at);
            } else if self.select.is_some() && (key(egui::Modifiers::NONE, egui::Key::Delete) || key(egui::Modifiers::NONE, egui::Key::Backspace)) {
                self.clear(doc, seg, "Clear hits");
            }
            if key(egui::Modifiers::COMMAND, egui::Key::A) {
                self.select = Some(Area { keys: rows.clone(), from: 0, to: steps * step });
            }
            if self.select.is_some() && key(egui::Modifiers::NONE, egui::Key::Escape) {
                self.select = None;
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

        // Right-click on a row's name: copies of the drum at other pitches.
        if response.secondary_clicked() {
            self.menu = response.interact_pointer_pos().filter(|p| p.x < grid.left() && p.y >= grid.top()).and_then(|p| {
                rows.get(((p.y - grid.top() + self.scroll.y) / ROW_H).floor() as usize).copied()
            });
        }
        if let Some(key) = self.menu.filter(|key| rows.contains(key)) {
            response.context_menu(|ui| {
                let (sound, tune) = lane.sound_of(key);
                ui.label(track_row_name(lane, key, kit));
                ui.separator();
                for (label, shift) in [("Duplicate an octave up", 12), ("Duplicate an octave down", -12), ("Duplicate at this pitch", 0)] {
                    if ui.button(label).on_hover_text("A row of its own with the same sound, to tune as you like").clicked() {
                        self.menu = duplicate_row(doc, track, key, shift);
                    }
                }
                if sound != key {
                    ui.separator();
                    let set = |tune: i8| Command::SetTuned { track: lane.id, key, tuned: Some((sound, tune)) };
                    ui.horizontal(|ui| {
                        ui.label("Tune");
                        let mut semitones = tune;
                        let r = ui
                            .add(egui::DragValue::new(&mut semitones).range(-Tuned::RANGE..=Tuned::RANGE).speed(0.1).suffix(" st"))
                            .on_hover_text("Semitones from the drum it is a copy of; 12 is an octave");
                        if r.drag_started() || r.gained_focus() {
                            doc.begin_gesture();
                        }
                        if r.changed() && !doc.gesture(&set(semitones)) {
                            doc.apply(set(semitones));
                        }
                        if r.drag_stopped() || r.lost_focus() {
                            doc.end_gesture();
                        }
                    });
                    for (label, shift) in [("Octave up", 12), ("Octave down", -12)] {
                        let to = tune.saturating_add(shift);
                        if ui.add_enabled((-Tuned::RANGE..=Tuned::RANGE).contains(&to), egui::Button::new(label)).clicked() {
                            doc.apply(set(to));
                        }
                    }
                    ui.separator();
                    if ui.button("Remove").on_hover_text("Take this row away, with its hits").clicked() {
                        remove_row(doc, track, key);
                        self.extra.retain(|k| *k != key);
                    }
                }
            });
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
    use cc_score::Composition;
    use eframe::egui::{self, Event, Modifiers, PointerButton, RawInput};

    /// Drives the grid without a window.
    struct Rig {
        ctx: egui::Context,
        grid: DrumGrid,
        roll: PianoRoll,
        doc: Doc,
        out: Vec<RollEvent>,
        time: f64,
        shift: bool,
    }

    impl Rig {
        fn new(notes: Vec<Note>) -> Rig {
            let seg = Segment::new("s", 0, 4 * PPQ).with_notes(notes);
            let track = Track::new("Drums", Instrument::drums()).with_segment(seg);
            let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
            let mut roll = PianoRoll::default();
            roll.open(comp.tracks()[0].segments().first().map(|s| s.id));
            let mut rig =
                Rig { ctx: egui::Context::default(), grid: DrumGrid::default(), roll, doc: Doc::new(comp), out: Vec::new(), time: 0.0, shift: false };
            rig.frame(vec![]);
            rig.frame(vec![]);
            rig
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 600.0))),
                time: Some(self.time),
                events: std::iter::once(Event::ModifiersChanged(Modifiers { shift: self.shift, ..Modifiers::NONE })).chain(events).collect(),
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
    fn a_selected_block_is_copied_cut_and_pasted() {
        let q = PPQ / 4;
        // A beat of kick, snare and hats, with an off-grid hat; and a tom outside it.
        let beat = vec![Note::new(0, q, 36, 100), Note::new(2 * q, q, 38, 127), Note::new(q + 7, q, 42, 80), Note::new(5 * q, q, 43, 90)];
        let mut rig = Rig::new(beat);
        // Shift and a drag over the first beat, kick row to hat row.
        let (a, b) = (rig.cell(42, 0), rig.cell(36, 3));
        rig.shift = true;
        rig.drag(a, b, PointerButton::Primary);
        rig.shift = false;
        let area = rig.grid.select.clone().unwrap();
        assert_eq!((area.from, area.to), (0, PPQ));
        assert!([36, 38, 42].iter().all(|k| area.keys.contains(k)) && !area.keys.contains(&43));
        assert_eq!(rig.hits().len(), 4, "selecting paints nothing");
        // Pasted twice, it lies end to end after itself, in place of what was there.
        rig.frame(vec![Event::Copy]);
        rig.frame(vec![Event::Paste(String::new())]);
        rig.frame(vec![Event::Paste(String::new())]);
        let at = |pitch: u8| -> Vec<Tick> { rig.hits().iter().filter(|h| h.1 == pitch).map(|h| h.0).collect() };
        assert_eq!(at(36), [0, PPQ, 2 * PPQ]);
        assert_eq!(at(38), [2 * q, PPQ + 2 * q, 2 * PPQ + 2 * q]);
        assert_eq!(at(42), [q + 7, PPQ + q + 7, 2 * PPQ + q + 7]);
        assert_eq!(at(43), [5 * q], "a row that was not selected is left alone");
        assert_eq!(rig.hits().iter().filter(|h| h.1 == 38).map(|h| h.2).collect::<Vec<_>>(), [127; 3]);
        assert_eq!(rig.undo_steps(), 2);
        assert_eq!(rig.grid.select.as_ref().map(|s| (s.from, s.to)), Some((2 * PPQ, 3 * PPQ)));
        // From the ruler, every row over those steps; cut takes the hits out.
        let (a, b) = (rig.cell(36, 4), rig.cell(36, 7));
        let up = |p: Pos2| pos2(p.x, 10.0);
        rig.shift = true;
        rig.drag(up(a), up(b), PointerButton::Primary);
        rig.shift = false;
        assert_eq!(rig.grid.select.as_ref().map(|s| (s.from, s.to, s.keys.len())), Some((PPQ, 2 * PPQ, rig.grid.geom.as_ref().unwrap().rows.len())));
        rig.frame(vec![Event::Cut]);
        assert_eq!(rig.hits().iter().filter(|h| (PPQ..2 * PPQ).contains(&h.0)).count(), 0);
        // A shift-click says where the paste goes; what runs past the end is dropped.
        let last = rig.cell(36, 14);
        rig.shift = true;
        rig.click(last);
        rig.shift = false;
        rig.frame(vec![Event::Paste(String::new())]);
        let late: Vec<(Tick, u8)> = rig.hits().iter().filter(|h| h.0 >= 3 * PPQ).map(|h| (h.0, h.1)).collect();
        assert_eq!(late, [(14 * q, 36), (15 * q, 43), (15 * q + 7, 42)]);
        // Delete clears the block, and a plain click goes back to painting.
        rig.frame(vec![Event::Key { key: egui::Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert!(rig.hits().iter().all(|h| h.0 < 3 * PPQ));
        let p = rig.cell(36, 15);
        rig.click(p);
        assert!(rig.grid.select.is_none());
        assert_eq!(rig.hits().last(), Some(&(15 * q, 36, 100)));
    }

    #[test]
    fn the_scroll_bars_move_the_view_and_edit_nothing() {
        let mut rig = Rig::new(vec![Note::new(0, 60, 36, 100)]);
        // Wide steps and many rows: more than the view holds either way.
        rig.grid.cell_w = 120.0;
        for key in 60..90 {
            rig.grid.add_row(key);
        }
        rig.frame(vec![]);
        let g = rig.grid.geom.clone().unwrap();
        assert_eq!(g.scroll, Vec2::ZERO);
        // Along the bottom, from the thumb at the left end towards the right.
        rig.drag(pos2(g.grid.left() + 10.0, 593.0), pos2(g.grid.left() + 200.0, 593.0), PointerButton::Primary);
        let across = rig.grid.geom.as_ref().unwrap().scroll;
        assert!(across.x > 0.0 && across.y == 0.0);
        // Down the right side; a press far along the bar brings the view there.
        rig.click(pos2(1193.0, 500.0));
        let both = rig.grid.geom.as_ref().unwrap().scroll;
        assert!(both.y > 0.0 && both.x == across.x);
        assert_eq!(rig.hits(), [(0, 36, 100)]);
        assert_eq!(rig.undo_steps(), 0);
        assert!(rig.grid.select.is_none());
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
    fn a_drum_is_duplicated_at_other_pitches_on_rows_of_its_own() {
        let mut rig = Rig::new(vec![]);
        let up = duplicate_row(&mut rig.doc, 0, 36, 12).unwrap();
        let down = duplicate_row(&mut rig.doc, 0, 36, -12).unwrap();
        // A copy of a copy is a copy of the drum itself.
        let higher = duplicate_row(&mut rig.doc, 0, up, 12).unwrap();
        rig.frame(vec![]);
        let track = rig.doc.comp().tracks()[0].clone();
        assert_eq!([up, down, higher].map(|k| track.sound_of(k)), [(36, 12), (36, -12), (36, 24)]);
        assert_eq!(track_row_name(&track, down, true), "Kick −12");
        // The copies sit around the kick, highest first.
        let rows = rig.grid.geom.clone().unwrap().rows;
        let at = rows.iter().position(|k| *k == higher).unwrap();
        assert_eq!(rows[at..at + 4], [higher, up, 36, down]);
        // Hits go on them as on any row, and leave with the row.
        let p = rig.cell(up, 0);
        rig.click(p);
        assert_eq!(rig.hits(), [(0, up, 100)]);
        assert!(remove_row(&mut rig.doc, 0, up));
        assert!(rig.hits().is_empty());
        assert_eq!(rig.doc.comp().tracks()[0].sound_of(up), (up, 0));
    }

    #[test]
    fn rows_cover_the_kit_and_whatever_is_used() {
        let grid = DrumGrid::default();
        let seg = Segment::new("s", 0, 960).with_notes(vec![Note::new(0, 10, 56, 100)]);
        let track = Track::new("d", Instrument::drums());
        let rows = grid.rows(&seg, true, &track);
        assert!(rows.contains(&36) && rows.contains(&56));
        assert!(rows.windows(2).all(|w| w[0] > w[1]));
        // On a melodic instrument only the notes in use get rows.
        assert_eq!(grid.rows(&seg, false, &track), [56]);
        assert_eq!(row_name(36, true), "Kick");
        assert_eq!(row_name(36, false), "C2");
    }
}
