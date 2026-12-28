//! The editor window.

use crate::audio::Audio;
use crate::config::Config;
use crate::doc::Doc;
use crate::pianoroll::{PianoRoll, RollEvent, SNAPS, Tool};
use crate::staff::StaffView;
use anyhow::Result;
use cc_engine::{FontCache, build_graph, render};
use cc_io::wav::WavFormat;
use cc_io::{midi, project};
use cc_score::{Command, Composition, Id, Instrument, PPQ, Segment, Tick, TimeSig, Track};
use eframe::egui::{self};
use egui::{Color32, Key, KeyboardShortcut, Modifiers, RichText, Ui, ViewportCommand};
use std::path::{Path, PathBuf};

/// Something that would discard the document, waiting for the user's say.
#[derive(Clone, Copy, PartialEq)]
enum Pending {
    New,
    Open,
    Import,
    Quit,
}

/// Which editor shows the open segment.
#[derive(Clone, Copy, PartialEq)]
enum View {
    Roll,
    Staff,
}

pub struct App {
    doc: Doc,
    roll: PianoRoll,
    staff: StaffView,
    view: View,
    audio: Audio,
    config: Config,
    /// Project directory, once saved or opened.
    path: Option<PathBuf>,
    /// Play position in ticks while stopped.
    cursor: Tick,
    status: String,
    pending: Option<Pending>,
    closing: bool,
    title: String,
}

/// A new document: one piano track with an empty eight-bar segment.
pub fn starter() -> Composition {
    let track = Track::new("Piano", Instrument::general_midi(0))
        .with_segment(Segment::new("Piano", 0, 8 * 4 * PPQ));
    Command::AddTrack { track, index: None }.apply(&Composition::default()).expect("valid starter")
}

fn first_segment(comp: &Composition) -> Option<Id> {
    comp.tracks().iter().find_map(|t| t.segments().first().map(|s| s.id))
}

fn pick(dialog: rfd::FileDialog, start: Option<&Path>) -> rfd::FileDialog {
    match start.and_then(Path::parent) {
        Some(dir) if dir.is_dir() => dialog.set_directory(dir),
        _ => dialog,
    }
}

impl App {
    pub fn new(comp: Composition, path: Option<PathBuf>, soundfont: Option<PathBuf>) -> App {
        let mut config = Config::load();
        if let Some(font) = soundfont {
            config.soundfont = Some(font);
        }
        let font = config.soundfont.clone().filter(|p| p.is_file()).or_else(cc_engine::find_default_soundfont);
        let mut app = App {
            doc: Doc::new(Composition::default()),
            roll: PianoRoll::default(),
            staff: StaffView::default(),
            view: View::Roll,
            audio: Audio::new(font),
            config,
            path: None,
            cursor: 0,
            status: String::new(),
            pending: None,
            closing: false,
            title: String::new(),
        };
        app.set_document(comp, path);
        if app.audio.default_font().is_none() {
            app.status = "No SoundFont: choose one under Audio → Default SoundFont…".into();
        }
        app
    }

    fn set_document(&mut self, comp: Composition, path: Option<PathBuf>) {
        self.audio.pause();
        let segment = first_segment(&comp);
        let revision = self.doc.revision + 1;
        self.doc = Doc::new(comp);
        self.doc.revision = revision; // keep it moving so the engine resyncs
        self.roll.reset(segment);
        self.path = path;
        self.cursor = 0;
        self.audio.seek(self.doc.comp(), 0);
    }

    fn report(&mut self, what: &str, result: Result<()>) -> bool {
        match result {
            Ok(()) => {
                self.status = what.to_string();
                true
            }
            Err(e) => {
                self.status = format!("{what} failed: {e:#}");
                false
            }
        }
    }

    // ---- file actions ----

    fn save(&mut self) -> bool {
        let Some(path) = self.path.clone() else { return self.save_as() };
        let ok = self.report("Saved", project::save(&path, self.doc.comp()));
        if ok {
            self.doc.dirty = false;
        }
        ok
    }

    fn save_as(&mut self) -> bool {
        let dialog = pick(rfd::FileDialog::new().set_title("Save project as (a folder is created)"), self.path.as_deref())
            .set_file_name("untitled");
        let Some(path) = dialog.save_file() else { return false };
        self.path = Some(path);
        self.save()
    }

    /// Run an action that replaces the document, asking first if there are changes.
    fn request(&mut self, action: Pending) {
        if self.doc.dirty {
            self.pending = Some(action);
        } else {
            self.perform(action);
        }
    }

    fn perform(&mut self, action: Pending) {
        match action {
            Pending::New => self.set_document(starter(), None),
            Pending::Open => {
                let dialog = pick(rfd::FileDialog::new().set_title("Open project folder"), self.path.as_deref());
                if let Some(dir) = dialog.pick_folder() {
                    match project::load(&dir) {
                        Ok(comp) => {
                            self.set_document(comp, Some(dir));
                            self.status = "Opened".into();
                        }
                        Err(e) => self.status = format!("Open failed: {e:#}"),
                    }
                }
            }
            Pending::Import => {
                let dialog = rfd::FileDialog::new().set_title("Import MIDI file").add_filter("MIDI", &["mid", "midi"]);
                if let Some(file) = dialog.pick_file() {
                    match midi::import_file(&file) {
                        Ok(comp) => {
                            self.set_document(comp, None);
                            self.doc.dirty = true;
                            self.status = format!("Imported {}", file.display());
                        }
                        Err(e) => self.status = format!("Import failed: {e:#}"),
                    }
                }
            }
            Pending::Quit => self.closing = true,
        }
    }

    fn export_midi(&mut self) {
        let dialog = rfd::FileDialog::new().set_title("Export MIDI file").set_file_name("export.mid");
        if let Some(file) = dialog.save_file() {
            let result = midi::export_file(self.doc.comp(), &file);
            self.report(&format!("Exported {}", file.display()), result);
        }
    }

    fn export_wav(&mut self) {
        let dialog = rfd::FileDialog::new().set_title("Export WAV file").set_file_name("export.wav");
        if let Some(file) = dialog.save_file() {
            let comp = self.doc.comp().clone();
            let mut fonts = FontCache::new(self.audio.default_font().map(Path::to_path_buf));
            let (graph, _) = build_graph(&comp, 48000, &mut fonts);
            let samples = render::render(&comp, graph, 48000, 10.0);
            let result = cc_io::wav::write(&file, &samples, 2, 48000, WavFormat::Pcm16);
            self.report(&format!("Exported {}", file.display()), result);
        }
    }

    fn choose_soundfont(&mut self) {
        let dialog = pick(
            rfd::FileDialog::new().set_title("Default SoundFont").add_filter("SoundFont", &["sf2", "SF2"]),
            self.config.soundfont.as_deref(),
        );
        if let Some(file) = dialog.pick_file() {
            self.config.soundfont = Some(file.clone());
            self.audio.set_default_font(Some(file));
            let result = self.config.save();
            self.report("Default SoundFont set", result);
        }
    }

    // ---- transport ----

    fn toggle_play(&mut self) {
        if self.audio.is_playing() {
            self.audio.pause();
        } else {
            self.audio.play();
        }
    }

    fn seek(&mut self, tick: Tick) {
        self.cursor = tick.max(0);
        self.audio.seek(self.doc.comp(), self.cursor);
    }

    fn roll_track(&self) -> Option<usize> {
        self.roll.segment.and_then(|id| self.doc.comp().locate_segment(id)).map(|(t, _)| t)
    }

    // ---- panels ----

    fn shortcuts(&mut self, ui: &Ui) {
        let hit = |m: Modifiers, k: Key| ui.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(m, k)));
        if hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || hit(Modifiers::COMMAND, Key::Y) {
            self.doc.redo();
        }
        if hit(Modifiers::COMMAND, Key::Z) {
            self.doc.undo();
        }
        if hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
            self.save_as();
        }
        if hit(Modifiers::COMMAND, Key::S) {
            self.save();
        }
        if hit(Modifiers::COMMAND, Key::O) {
            self.request(Pending::Open);
        }
        if hit(Modifiers::COMMAND, Key::N) {
            self.request(Pending::New);
        }
        if !ui.ctx().egui_wants_keyboard_input() {
            if hit(Modifiers::NONE, Key::Space) {
                self.toggle_play();
            }
            if hit(Modifiers::NONE, Key::Home) {
                self.seek(0);
            }
        }
    }

    fn menu(&mut self, ui: &mut Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("New").clicked() {
                    self.request(Pending::New);
                }
                if ui.button("Open…").clicked() {
                    self.request(Pending::Open);
                }
                if ui.button("Import MIDI…").clicked() {
                    self.request(Pending::Import);
                }
                ui.separator();
                if ui.button("Save").clicked() {
                    self.save();
                }
                if ui.button("Save As…").clicked() {
                    self.save_as();
                }
                ui.separator();
                if ui.button("Export MIDI…").clicked() {
                    self.export_midi();
                }
                if ui.button("Export WAV…").clicked() {
                    self.export_wav();
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    self.request(Pending::Quit);
                }
            });
            ui.menu_button("Edit", |ui| {
                let undo = self.doc.history().undo_label().map(|l| format!("Undo {l}"));
                if ui.add_enabled(undo.is_some(), egui::Button::new(undo.unwrap_or("Undo".into()))).clicked() {
                    self.doc.undo();
                }
                let redo = self.doc.history().redo_label().map(|l| format!("Redo {l}"));
                if ui.add_enabled(redo.is_some(), egui::Button::new(redo.unwrap_or("Redo".into()))).clicked() {
                    self.doc.redo();
                }
                ui.separator();
                if ui.button("Cut").clicked() {
                    self.roll.copy(&self.doc);
                    self.roll.delete_selection(&mut self.doc);
                }
                if ui.button("Copy").clicked() {
                    self.roll.copy(&self.doc);
                }
                if ui.button("Paste at cursor").clicked() {
                    self.roll.paste(&mut self.doc, self.cursor);
                }
                if ui.button("Delete").clicked() {
                    self.roll.delete_selection(&mut self.doc);
                }
                if ui.button("Select all").clicked() {
                    self.roll.select_all(&self.doc);
                }
                ui.separator();
                if ui.button("Quantize to grid (Q)").clicked() {
                    self.roll.quantize(&mut self.doc);
                }
            });
            ui.menu_button("Audio", |ui| {
                if ui.button("Default SoundFont…").clicked() {
                    self.choose_soundfont();
                }
                let font = self.audio.default_font().map_or("none".to_string(), |p| p.display().to_string());
                ui.label(RichText::new(font).weak());
            });
        });
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if ui.button("⏮").on_hover_text("To start (Home)").clicked() {
                self.seek(0);
            }
            let playing = self.audio.is_playing();
            let label = if playing { "⏸" } else { "▶" };
            if ui.add_enabled(self.audio.has_output(), egui::Button::new(label)).on_hover_text("Play / pause (Space)").clicked() {
                self.toggle_play();
            }
            let comp = self.doc.comp();
            let (bar, bar_start, sig) = comp.meter().bar_at(self.cursor);
            let beat = (self.cursor - bar_start) / sig.beat_ticks();
            let secs = comp.tempo().tick_to_secs(self.cursor);
            ui.monospace(format!("{:>3}.{}  {}:{:04.1}", bar + 1, beat + 1, (secs / 60.0) as u32, secs % 60.0));
            ui.separator();

            // Tempo and metre at the start of the piece.
            let mut bpm = comp.tempo().bpm_at(0);
            let r = ui.add(egui::DragValue::new(&mut bpm).range(20.0..=400.0).speed(0.5).suffix(" bpm"));
            self.gesture_edit(&r, Command::SetTempo { tick: 0, bpm });
            let first = self.doc.comp().meter().sig_at(0);
            let mut sig = first;
            ui.add(egui::DragValue::new(&mut sig.num).range(1..=32));
            ui.label("/");
            egui::ComboBox::from_id_salt("den").width(36.0).selected_text(sig.den.to_string()).show_ui(ui, |ui| {
                for den in [2u8, 4, 8, 16] {
                    ui.selectable_value(&mut sig.den, den, den.to_string());
                }
            });
            if sig != first {
                self.doc.apply(Command::SetTimeSig { bar: 0, sig: TimeSig { num: sig.num, den: sig.den } });
            }
            ui.separator();

            ui.selectable_value(&mut self.view, View::Roll, "Piano roll");
            ui.selectable_value(&mut self.view, View::Staff, "Staff").on_hover_text("Staff notation");
            ui.separator();
            ui.selectable_value(&mut self.roll.tool, Tool::Draw, "✏ Draw").on_hover_text("Draw notes (D)");
            ui.selectable_value(&mut self.roll.tool, Tool::Select, "⬚ Select").on_hover_text("Select notes (S)");
            ui.label("Snap");
            let current = SNAPS.iter().find(|s| s.1 == self.roll.snap).map_or("?", |s| s.0);
            egui::ComboBox::from_id_salt("snap").width(90.0).selected_text(current).show_ui(ui, |ui| {
                for (name, ticks) in SNAPS {
                    ui.selectable_value(&mut self.roll.snap, *ticks, *name);
                }
            });
            ui.separator();
            if self.view == View::Roll {
                ui.label("Zoom");
                let mut zoom = self.roll.px_per_tick.log2();
                if ui.add(egui::Slider::new(&mut zoom, -8.0..=0.5).show_value(false)).changed() {
                    self.roll.px_per_tick = zoom.exp2();
                }
                ui.add(egui::Slider::new(&mut self.roll.key_h, 6.0..=30.0).show_value(false)).on_hover_text("Key height");
                ui.checkbox(&mut self.roll.follow, "Follow");
            } else {
                let (value, dotted) = (self.staff.value, self.staff.dotted);
                for (v, name, key) in [(5u8, "1", 7), (4, "1/2", 6), (3, "1/4", 5), (2, "1/8", 4), (1, "1/16", 3), (0, "1/32", 2)] {
                    let hint = format!("Length of new and selected notes ({key})");
                    if ui.selectable_label(value == v, name).on_hover_text(hint).clicked() {
                        self.staff.set_value(&mut self.doc, &self.roll, v, dotted);
                    }
                }
                if ui.selectable_label(dotted, "•").on_hover_text("Dotted (.)").clicked() {
                    self.staff.set_value(&mut self.doc, &self.roll, value, !dotted);
                }
                ui.separator();
                if ui.button("♯").on_hover_text("Raise the selected notes a semitone (+)").clicked() {
                    StaffView::alter(&mut self.doc, &self.roll, 1);
                }
                if ui.button("♭").on_hover_text("Lower the selected notes a semitone (-)").clicked() {
                    StaffView::alter(&mut self.doc, &self.roll, -1);
                }
                if ui.button("Respell").on_hover_text("Write the selected notes with the other accidental (R)").clicked() {
                    StaffView::respell(&mut self.doc, &self.roll);
                }
                ui.separator();
                ui.label("Zoom");
                ui.add(egui::Slider::new(&mut self.staff.space, 5.0..=24.0).show_value(false));
                ui.checkbox(&mut self.staff.follow, "Follow");
            }
        });
    }

    /// Apply the edit of a draggable or text widget, grouping a drag or a typing
    /// session into one undo step.
    fn gesture_edit(&mut self, response: &egui::Response, cmd: Command) {
        if response.drag_started() || response.gained_focus() {
            self.doc.begin_gesture();
        }
        if response.changed() {
            if !self.doc.gesture(&cmd) {
                self.doc.apply(cmd);
            }
        }
        if response.drag_stopped() || response.lost_focus() {
            self.doc.end_gesture();
        }
    }

    fn tracks(&mut self, ui: &mut Ui) {
        let comp = self.doc.comp().clone();
        let set = |track: Id| Command::SetTrack {
            track,
            name: None,
            instrument: None,
            gain: None,
            pan: None,
            mute: None,
            solo: None,
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (index, track) in comp.tracks().iter().enumerate() {
                ui.push_id(track.id, |ui| {
                    ui.horizontal(|ui| {
                        let mut name = track.name.clone();
                        let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(110.0));
                        let mut cmd = set(track.id);
                        if let Command::SetTrack { name: n, .. } = &mut cmd {
                            *n = Some(name);
                        }
                        self.gesture_edit(&r, cmd);

                        let mut mute = track.mute;
                        if ui.toggle_value(&mut mute, "M").on_hover_text("Mute").changed() {
                            let mut cmd = set(track.id);
                            if let Command::SetTrack { mute: m, .. } = &mut cmd {
                                *m = Some(mute);
                            }
                            self.doc.apply(cmd);
                        }
                        let mut solo = track.solo;
                        if ui.toggle_value(&mut solo, "S").on_hover_text("Solo").changed() {
                            let mut cmd = set(track.id);
                            if let Command::SetTrack { solo: s, .. } = &mut cmd {
                                *s = Some(solo);
                            }
                            self.doc.apply(cmd);
                        }
                        if ui.small_button("🗑").on_hover_text("Remove track").clicked() {
                            self.doc.apply(Command::RemoveTrack { track: track.id });
                        }
                    });

                    self.instrument_picker(ui, track);

                    ui.horizontal(|ui| {
                        let mut gain = track.gain;
                        let r = ui.add(egui::Slider::new(&mut gain, 0.0..=2.0).show_value(false)).on_hover_text("Volume");
                        let mut cmd = set(track.id);
                        if let Command::SetTrack { gain: g, .. } = &mut cmd {
                            *g = Some(gain);
                        }
                        self.gesture_edit(&r, cmd);
                        let peak = self.audio.track_peak(index).min(1.0);
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(50.0, 8.0), egui::Sense::hover());
                        ui.painter().rect_filled(rect, 2.0, Color32::from_gray(40));
                        let mut level = rect;
                        level.set_width(rect.width() * peak.sqrt());
                        ui.painter().rect_filled(level, 2.0, Color32::from_rgb(90, 200, 120));
                    });

                    for seg in track.segments() {
                        ui.horizontal(|ui| {
                            let bar = comp.meter().bar_at(seg.start).0 + 1;
                            let last = comp.meter().bar_at((seg.end() - 1).max(seg.start)).0 + 1;
                            let label = format!("{}  ·  bars {bar}–{last}  ·  {} notes", seg.name, seg.notes().len());
                            if ui.selectable_label(self.roll.segment == Some(seg.id), label).clicked() {
                                self.roll.open(Some(seg.id));
                            }
                            if ui.small_button("✖").on_hover_text("Remove segment").clicked() {
                                self.doc.apply(Command::RemoveSegment { segment: seg.id });
                            }
                        });
                    }
                    if ui.small_button("＋ Segment").clicked() {
                        let end = track.segments().iter().map(|s| s.end()).max().unwrap_or(0);
                        let start = comp.meter().next_bar_start(end);
                        let len = comp.meter().bar_start(comp.meter().bar_at(start).0 + 4) - start;
                        let id = comp.next_id();
                        let segment = Segment::new(track.name.clone(), start, len);
                        if self.doc.apply(Command::AddSegment { track: track.id, segment }) {
                            self.roll.open(Some(id));
                        }
                    }
                    ui.separator();
                });
            }
            if ui.button("＋ Track").clicked() {
                let name = format!("Track {}", comp.tracks().len() + 1);
                let len = comp.meter().bar_start(8);
                let segment_id = Id(comp.next_id().0 + 1);
                let track = Track::new(name.clone(), Instrument::general_midi(0))
                    .with_segment(Segment::new(name, 0, len));
                if self.doc.apply(Command::AddTrack { track, index: None }) {
                    self.roll.open(Some(segment_id));
                }
            }
        });
    }

    fn instrument_picker(&mut self, ui: &mut Ui, track: &Track) {
        let (path, current) = match &track.instrument {
            Instrument::SoundFont { path, bank, program } => (path.clone(), Some((*bank, *program))),
            Instrument::None => (None, None),
        };
        let presets = self.audio.presets(path.as_deref());
        let name_of = |bank: u8, program: u8| {
            presets
                .iter()
                .find(|p| (p.0, p.1) == (bank, program))
                .map_or(format!("{bank}:{program}"), |p| format!("{}:{} {}", p.0, p.1, p.2))
        };
        let text = current.map_or("No instrument".to_string(), |(b, p)| name_of(b, p));
        let mut chosen = current;
        // `Some(font)` once the user asks for another SoundFont; `Some(None)` is the default one.
        let mut new_font: Option<Option<PathBuf>> = None;
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("instrument").width(160.0).selected_text(text).show_ui(ui, |ui| {
                ui.selectable_value(&mut chosen, None, "No instrument");
                if presets.is_empty() {
                    ui.selectable_value(&mut chosen, Some((0, 0)), "0:0 (no SoundFont loaded)");
                    ui.selectable_value(&mut chosen, Some((128, 0)), "128:0 drums");
                }
                for (bank, program, name) in presets.iter() {
                    ui.selectable_value(&mut chosen, Some((*bank, *program)), format!("{bank}:{program} {name}"));
                }
            });
            let font_name = match &path {
                Some(p) => p.display().to_string(),
                None => "Default SoundFont".to_string(),
            };
            let label = if path.is_some() { RichText::new("SF2").strong() } else { RichText::new("SF2") };
            ui.menu_button(label, |ui| {
                ui.label(RichText::new(&font_name).weak());
                if ui.button("Choose SoundFont…").clicked() {
                    let start = path.as_deref().or(self.config.soundfont.as_deref()).or(self.audio.default_font());
                    let dialog = pick(
                        rfd::FileDialog::new()
                            .set_title(format!("SoundFont for {}", track.name))
                            .add_filter("SoundFont", &["sf2", "SF2"]),
                        start,
                    );
                    if let Some(file) = dialog.pick_file() {
                        new_font = Some(Some(file));
                    }
                }
                if ui.add_enabled(path.is_some(), egui::Button::new("Use default SoundFont")).clicked() {
                    new_font = Some(None);
                }
            })
            .response
            .on_hover_text(format!("SoundFont: {font_name}"));
        });

        let instrument = if let Some(font) = new_font {
            if let Some(file) = &font {
                if let Err(e) = self.audio.check_font(file) {
                    self.status = format!("Could not load {}: {e:#}", file.display());
                    return;
                }
            }
            // Keep the preset if the new font has it, otherwise take its first one.
            let presets = self.audio.presets(font.as_deref());
            let (bank, program) = current
                .filter(|c| presets.iter().any(|p| (p.0, p.1) == *c))
                .or_else(|| presets.first().map(|p| (p.0, p.1)))
                .or(current)
                .unwrap_or((0, 0));
            Instrument::SoundFont { path: font, bank, program }
        } else if chosen != current {
            match chosen {
                Some((bank, program)) => Instrument::SoundFont { path, bank, program },
                None => Instrument::None,
            }
        } else {
            return;
        };
        self.doc.apply(Command::SetTrack {
            track: track.id,
            name: None,
            instrument: Some(instrument),
            gain: None,
            pan: None,
            mute: None,
            solo: None,
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if let Some(e) = self.doc.error.take() {
                self.status = e;
            }
            ui.label(&self.status);
            for w in &self.audio.warnings {
                ui.colored_label(Color32::from_rgb(230, 170, 60), format!("⚠ {w}"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (l, r) = self.audio.master_peak();
                let peak = l.max(r);
                let color = if peak > 1.0 { Color32::from_rgb(230, 80, 60) } else { ui.visuals().weak_text_color() };
                ui.colored_label(color, format!("{:>6.1} dB", 20.0 * peak.max(1e-5).log10()));
                ui.label(RichText::new(&self.audio.status).weak());
            });
        });
    }

    fn confirm(&mut self, ui: &Ui) {
        let Some(action) = self.pending else { return };
        let modal = egui::Modal::new(egui::Id::new("unsaved")).show(ui.ctx(), |ui| {
            ui.heading("Unsaved changes");
            ui.label("Save the changes to this project first?");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    self.pending = None;
                    if self.save() {
                        self.perform(action);
                    }
                }
                if ui.button("Discard").clicked() {
                    self.pending = None;
                    self.doc.dirty = false;
                    self.perform(action);
                }
                if ui.button("Cancel").clicked() {
                    self.pending = None;
                }
            });
        });
        if modal.should_close() {
            self.pending = None;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        // Window close: hold it back while there are unsaved changes.
        if ui.input(|i| i.viewport().close_requested()) && !self.closing {
            if self.doc.dirty {
                ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
                self.pending = Some(Pending::Quit);
            }
        }
        if self.closing {
            self.audio.pause();
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }

        self.shortcuts(ui);
        let playing = self.audio.is_playing();
        if playing {
            if let Some(pos) = self.audio.position(self.doc.comp()) {
                self.cursor = pos.round() as Tick;
            }
        }

        egui::Panel::top("menu").show(ui, |ui| self.menu(ui));
        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("tracks").default_size(250.0).show(ui, |ui| self.tracks(ui));
        let mut events = Vec::new();
        egui::CentralPanel::no_frame().show(ui, |ui| {
            match self.view {
                View::Roll => self.roll.ui(ui, &mut self.doc, self.cursor as f64, playing, &mut events),
                View::Staff => self.staff.ui(ui, &mut self.doc, &mut self.roll, self.cursor as f64, playing, &mut events),
            }
        });
        self.confirm(ui);

        // The engine must know the document before it gets notes for it.
        self.audio.sync(self.doc.comp(), self.doc.revision);
        let track = self.roll_track();
        for e in events {
            match (e, track) {
                (RollEvent::Seek(tick), _) => self.seek(tick),
                (RollEvent::Audition { pitch, vel }, Some(t)) => self.audio.audition(t, pitch, vel),
                (RollEvent::KeyDown(pitch), Some(t)) => self.audio.note_on(t, pitch, 100),
                (RollEvent::KeyUp(pitch), Some(t)) => self.audio.note_off(t, pitch),
                _ => {}
            }
        }
        let ringing = self.audio.release_due();

        let name = self.path.as_ref().and_then(|p| p.file_name()).map_or("Untitled".into(), |n| n.to_string_lossy().to_string());
        let title = format!("{}{name} — Compose Chamber", if self.doc.dirty { "● " } else { "" });
        if title != self.title {
            self.title = title.clone();
            ui.ctx().send_viewport_cmd(ViewportCommand::Title(title));
        }
        if playing || ringing {
            ui.ctx().request_repaint();
        }
    }
}

pub fn run(comp: Composition, path: Option<PathBuf>, soundfont: Option<PathBuf>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Compose Chamber")
            .with_app_id("compose-chamber")
            .with_inner_size([1280.0, 800.0]),
        ..Default::default()
    };
    eframe::run_native(
        "compose-chamber",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            crate::staff::install_font(&cc.egui_ctx);
            Ok(Box::new(App::new(comp, path, soundfont)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("could not start the window: {e}"))
}
