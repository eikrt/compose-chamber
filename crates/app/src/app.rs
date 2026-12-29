//! The editor window.

mod mixer;

use crate::arrange::{self, Arrange};
use crate::audio::Audio;
use crate::clips::{self, Waves};
use crate::config::Config;
use crate::doc::Doc;
use crate::drums::{self, DrumGrid};
use crate::midi_in::{MidiIn, Recorder, StepInput};
use crate::pianoroll::{PianoRoll, RollEvent, SNAPS, Tool};
use crate::plugins::{self, Scan};
use crate::staff::StaffView;
use anyhow::Result;
use cc_engine::live::Take;
use cc_engine::{AudioPool, FontCache, build_graph, frame_to_tick, render};
use cc_io::wav::WavFormat;
use cc_io::{midi, project};
use cc_score::{AudioClip, Channels, Command, Composition, Id, Instrument, PPQ, Segment, Swing, Tick, TimeSig, Track};
use eframe::egui::{self};
use egui::{Color32, Key, KeyboardShortcut, Modifiers, RichText, Ui, ViewportCommand};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Something that would discard the document, waiting for the user's say.
#[derive(Clone, Copy, PartialEq)]
enum Pending {
    New,
    Open,
    Import,
    Quit,
}

/// Which of the system's file dialogs to show.
enum Ask {
    File,
    Folder,
    Save,
}

/// What an open file dialog was asked for.
enum Picked {
    /// Save the project there, then go on with what waited for the save.
    SaveAs(Option<Pending>),
    Open,
    ImportMidi,
    ImportAudio(Option<Id>),
    ExportMidi,
    ExportWav,
    ExportBundle,
    ExportPlugins,
    DefaultFont,
    TrackFont(Id),
}

/// Height of the mixer panel.
const MIXER_H: f32 = 290.0;

/// Which editor shows the open segment.
#[derive(Clone, Copy, PartialEq)]
enum View {
    Roll,
    Staff,
    Drums,
    Tracks,
}

pub struct App {
    doc: Doc,
    roll: PianoRoll,
    staff: StaffView,
    drums: DrumGrid,
    arrange: Arrange,
    /// The form field of the track view, while it is being typed in.
    form_text: String,
    show_mixer: bool,
    /// The effect whose settings the mixer shows: (track, effect). A plugin
    /// instrument is shown the same way, with the track's id for both.
    effect: Option<(Id, Id)>,
    /// What the list of a plugin's settings is narrowed down to.
    param_filter: String,
    view: View,
    /// Play the open segment round and round.
    looping: bool,
    /// The loop the engine was last told about, in ticks, with the document revision.
    loop_sent: Option<(Tick, Tick, u64)>,
    midi: MidiIn,
    /// Record what is played on the MIDI keyboard while the piece plays.
    record: bool,
    /// Enter what is played on the MIDI keyboard at the cursor while stopped.
    step: bool,
    recorder: Recorder,
    /// Playback runs on past the end of the piece, so that recording can.
    rolling: bool,
    step_input: StepInput,
    /// Keys sounding through the instrument: (track, pitch).
    thru: Vec<(usize, u8)>,
    audio: Audio,
    /// A look for plugins under way.
    scan: Option<Scan>,
    /// Waveforms of the recorded sound, for the track view.
    waves: Waves,
    /// The audio track that records the input device while Rec is on.
    audio_target: Option<Id>,
    config: Config,
    /// Project directory, once saved or opened.
    path: Option<PathBuf>,
    /// Play position in ticks while stopped.
    cursor: Tick,
    status: String,
    pending: Option<Pending>,
    /// A file dialog that is open. It runs on a thread of its own, so that the
    /// window keeps answering; the rest of the window waits for it.
    dialog: Option<(Receiver<Option<PathBuf>>, Picked)>,
    /// A SoundFont just chosen for a track, for the instrument picker to take up.
    font_picked: Option<(Id, PathBuf)>,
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
    pub fn new(comp: Composition, path: Option<PathBuf>, soundfont: Option<PathBuf>, ctx: &egui::Context) -> App {
        let mut config = Config::load();
        if let Some(font) = soundfont {
            config.soundfont = Some(font);
        }
        let font = config.soundfont.clone().filter(|p| p.is_file()).or_else(cc_engine::find_default_soundfont);
        let mut app = App {
            doc: Doc::new(Composition::default()),
            roll: PianoRoll::default(),
            staff: StaffView::default(),
            drums: DrumGrid::default(),
            arrange: Arrange::default(),
            form_text: String::new(),
            show_mixer: false,
            effect: None,
            param_filter: String::new(),
            view: View::Roll,
            looping: false,
            loop_sent: None,
            midi: MidiIn::new(),
            record: false,
            step: true,
            recorder: Recorder::default(),
            rolling: false,
            step_input: StepInput::default(),
            thru: Vec::new(),
            audio: Audio::new(font, plugins::catalog()),
            scan: Some(Scan::start(plugins::catalog(), ctx.clone())),
            waves: Waves::default(),
            audio_target: None,
            config,
            path: None,
            cursor: 0,
            status: String::new(),
            pending: None,
            dialog: None,
            font_picked: None,
            closing: false,
            title: String::new(),
        };
        app.set_document(comp, path);
        app.audio.set_metronome(app.config.metronome);
        if !app.config.midi_off {
            if let Some(port) = app.config.midi_input.clone().or_else(|| app.midi.default_port()) {
                // A keyboard that is not plugged in is not worth a message.
                let _ = app.midi.connect(&port, ctx);
            }
        }
        if app.audio.default_font().is_none() {
            app.status = "No SoundFont: choose one under Audio > Default SoundFont…".into();
        }
        app
    }

    fn set_document(&mut self, comp: Composition, path: Option<PathBuf>) {
        self.audio.pause();
        self.audio_target = None;
        self.audio.close_input();
        self.audio.pool = AudioPool::new();
        self.waves.clear();
        let mut states = Default::default();
        if let Some(dir) = path.as_deref().filter(|d| d.is_dir()) {
            // Files that cannot be read show as warnings once the engine asks for them.
            clips::load_all(&comp, dir, &mut self.audio.pool);
            states = project::load_plugin_states(dir);
        }
        self.audio.set_plugin_states(states);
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
        let Some(path) = self.path.clone() else {
            self.save_as(None);
            return false;
        };
        let saved = project::save(&path, self.doc.comp())
            .and_then(|()| clips::save_all(self.doc.comp(), &path, &self.audio.pool))
            .and_then(|()| project::save_plugin_states(&path, &self.audio.plugin_states(self.doc.comp())));
        let ok = self.report("Saved", saved);
        if ok {
            self.doc.dirty = false;
        }
        ok
    }

    /// Ask where to save the project; `then` is done once it is saved.
    fn save_as(&mut self, then: Option<Pending>) {
        let dialog = pick(rfd::FileDialog::new().set_title("Save project as (a folder is created)"), self.path.as_deref())
            .set_file_name("untitled");
        self.ask(dialog, Ask::Save, Picked::SaveAs(then));
    }

    /// Save, then do what waited for it. A project without a place is asked for one first.
    fn save_then(&mut self, action: Pending) {
        if self.path.is_none() {
            self.save_as(Some(action));
        } else if self.save() {
            self.perform(action);
        }
    }

    // ---- file dialogs ----

    /// Show a file dialog without holding up the window: the answer is taken up
    /// by `poll_dialog`.
    fn ask(&mut self, dialog: rfd::FileDialog, ask: Ask, what: Picked) {
        if self.dialog.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let path = match ask {
                Ask::File => dialog.pick_file(),
                Ask::Folder => dialog.pick_folder(),
                Ask::Save => dialog.save_file(),
            };
            let _ = tx.send(path);
        });
        self.dialog = Some((rx, what));
    }

    /// Act on the answer of the open file dialog, once there is one.
    fn poll_dialog(&mut self) {
        let Some((rx, _)) = &self.dialog else { return };
        let path = match rx.try_recv() {
            Ok(path) => path,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some((_, what)) = self.dialog.take() else { return };
        let Some(path) = path else { return };
        match what {
            Picked::SaveAs(then) => {
                self.path = Some(path);
                if self.save() {
                    if let Some(action) = then {
                        self.perform(action);
                    }
                }
            }
            Picked::Open => match project::load(&path) {
                Ok(comp) => {
                    self.set_document(comp, Some(path));
                    self.status = "Opened".into();
                }
                Err(e) => self.status = format!("Open failed: {e:#}"),
            },
            Picked::ImportMidi => match midi::import_file(&path) {
                Ok(comp) => {
                    self.set_document(comp, None);
                    self.doc.dirty = true;
                    self.status = format!("Imported {}", path.display());
                }
                Err(e) => self.status = format!("Import failed: {e:#}"),
            },
            Picked::ImportAudio(track) => self.import_audio_file(track, &path),
            Picked::ExportMidi => {
                let result = midi::export_file(self.doc.comp(), &path);
                self.report(&format!("Exported {}", path.display()), result);
            }
            Picked::ExportWav => self.export_wav_to(&path),
            Picked::ExportBundle => self.export_bundle_to(&path),
            Picked::ExportPlugins => {
                self.status = match plugins::export_pack(self.doc.comp(), self.audio.catalog(), &path) {
                    Ok(pack) => format!("{} into {}", pack.summary(), path.display()),
                    Err(e) => format!("Export failed: {e:#}"),
                };
            }
            Picked::DefaultFont => {
                self.config.soundfont = Some(path.clone());
                self.audio.set_default_font(Some(path));
                let result = self.config.save();
                self.report("Default SoundFont set", result);
            }
            Picked::TrackFont(track) => self.font_picked = Some((track, path)),
        }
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
                self.ask(dialog, Ask::Folder, Picked::Open);
            }
            Pending::Import => {
                let dialog = rfd::FileDialog::new().set_title("Import MIDI file").add_filter("MIDI", &["mid", "midi"]);
                self.ask(dialog, Ask::File, Picked::ImportMidi);
            }
            Pending::Quit => self.closing = true,
        }
    }

    fn export_midi(&mut self) {
        let dialog = rfd::FileDialog::new().set_title("Export MIDI file").set_file_name("export.mid");
        self.ask(dialog, Ask::Save, Picked::ExportMidi);
    }

    fn export_wav(&mut self) {
        let dialog = rfd::FileDialog::new().set_title("Export WAV file").set_file_name("export.wav");
        self.ask(dialog, Ask::Save, Picked::ExportWav);
    }

    fn export_wav_to(&mut self, file: &Path) {
        let comp = self.doc.comp().clone();
        let mut fonts = FontCache::new(self.audio.default_font().map(Path::to_path_buf));
        // Plugins render in instances of their own, set as the playing ones are.
        let mut rack = self.audio.offline_plugins(&comp);
        let (graph, _) = build_graph(&comp, 48000, &mut fonts, &mut rack);
        let samples = render::render(&comp, graph, &mut self.audio.pool, 48000, 10.0);
        let result = cc_io::wav::write(file, &samples, 2, 48000, WavFormat::Pcm16);
        self.report(&format!("Exported {}", file.display()), result);
    }

    /// Ask for a folder and write the piece into it as a project that carries its
    /// SoundFonts.
    fn export_bundle(&mut self) {
        let dialog = pick(rfd::FileDialog::new().set_title("Export bundle (a folder is created)"), self.path.as_deref())
            .set_file_name("bundle");
        self.ask(dialog, Ask::Save, Picked::ExportBundle);
    }

    fn export_bundle_to(&mut self, dir: &Path) {
        // The open project keeps naming the fonts where they are.
        if self.path.as_deref() == Some(dir) {
            self.status = "Export failed: that is the open project; choose another folder".into();
            return;
        }
        let comp = self.doc.comp();
        let states = self.audio.plugin_states(comp);
        self.status = match crate::bundle::export(comp, self.audio.default_font(), &self.audio.pool, &states, dir) {
            Ok(bundle) => format!("Exported {}: {}", dir.display(), bundle.summary()),
            Err(e) => format!("Export failed: {e:#}"),
        };
    }

    /// Ask for a folder and copy the bundles of the plugins the piece uses into it.
    fn export_plugins(&mut self) {
        if plugins::used(self.doc.comp()).is_empty() {
            self.status = "The piece uses no plugins".into();
            return;
        }
        let dialog = rfd::FileDialog::new().set_title("Export plugins into folder");
        self.ask(dialog, Ask::Folder, Picked::ExportPlugins);
    }

    // ---- recorded sound ----

    /// Put a file of the pool on a track as a segment starting at `start`, or on a
    /// new audio track if none is given.
    fn place_audio(&mut self, track: Option<Id>, file: String, start: Tick, what: &str) -> bool {
        let Some(data) = self.audio.pool.get(&file) else { return false };
        let seconds = data.seconds();
        // Into a project that is on disk it goes at once; otherwise with the first save.
        if let Some(dir) = self.path.as_deref().filter(|d| d.is_dir()) {
            if let Err(e) = clips::write(dir, &file, data) {
                self.status = format!("Could not write {file}: {e:#}");
            }
        }
        let comp = self.doc.comp();
        let tempo = comp.tempo();
        let start = start.max(0);
        let end = tempo.secs_to_tick(tempo.tick_to_secs(start) + seconds).ceil() as Tick;
        let label = file.strip_suffix(".wav").unwrap_or(&file).to_string();
        let segment = Segment::new(label, start, (end - start).max(1)).with_audio(AudioClip::new(file));
        let (cmd, id) = match track {
            Some(track) => (Command::AddSegment { track, segment }, comp.next_id()),
            None => {
                let name = format!("Audio {}", comp.tracks().len() + 1);
                let track = Track::new(name, Instrument::Audio).with_segment(segment);
                (Command::AddTrack { track, index: None }, Id(comp.next_id().0 + 1))
            }
        };
        let done = self.doc.apply(Command::Batch { label: what.into(), commands: vec![cmd] });
        if done {
            self.roll.open(Some(id));
        }
        done
    }

    /// Ask for a WAV file and put it at the play cursor.
    fn import_audio(&mut self, track: Option<Id>) {
        let dialog = rfd::FileDialog::new().set_title("Import audio file").add_filter("WAV", &["wav", "WAV", "wave"]);
        self.ask(dialog, Ask::File, Picked::ImportAudio(track));
    }

    fn import_audio_file(&mut self, track: Option<Id>, file: &Path) {
        match clips::import(file, &mut self.audio.pool) {
            Ok(name) => {
                if self.place_audio(track, name, self.cursor, "Import audio") {
                    self.status = format!("Imported {}", file.display());
                }
            }
            Err(e) => self.status = format!("Import failed: {e:#}"),
        }
    }

    /// Record the input device onto the armed audio track: while Rec is on, what
    /// comes in from the moment playback starts until it stops is one take.
    fn audio_input(&mut self) {
        if self.audio_target.is_some_and(|id| self.doc.comp().track(id).is_none()) {
            self.audio_target = None;
        }
        let Some(target) = self.audio_target else {
            if self.audio.has_input() {
                self.audio.close_input();
            }
            return;
        };
        if let Err(e) = self.audio.open_input() {
            self.status = format!("No audio input: {e:#}");
            self.audio_target = None;
            return;
        }
        self.audio.poll_input();
        if !self.audio.input_armed() {
            if self.record {
                self.audio.arm_input();
            }
            return;
        }
        let rolling = self.audio.is_playing() || self.audio.is_counting();
        let started = self.audio.take_seconds().is_some();
        if !self.record || (started && !rolling) {
            if let Some(take) = self.audio.finish_take() {
                self.place_take(target, take);
            }
        }
    }

    fn place_take(&mut self, track: Id, take: Take) {
        let seconds = take.audio.seconds();
        if seconds < 0.05 {
            return;
        }
        let start = frame_to_tick(self.doc.comp(), take.start, self.audio.sample_rate()).round() as Tick;
        let name = self.audio.pool.free_name("take");
        self.audio.pool.insert(&name, take.audio);
        if self.place_audio(Some(track), name, start, "Record audio") {
            let lost = if take.overrun { ", with gaps: the computer could not keep up" } else { "" };
            self.status = format!("Recorded {seconds:.1} s{lost}");
        }
    }

    /// Put a copy of a track below it. Its plugins start with the settings of the
    /// track's own.
    fn duplicate_track(&mut self, track: Id) -> Option<Id> {
        let index = self.doc.comp().tracks().iter().position(|t| t.id == track)?;
        if !self.doc.apply(Command::DuplicateTrack { track }) {
            return None;
        }
        let comp = self.doc.comp().clone();
        let (old, new) = (&comp.tracks()[index], &comp.tracks()[index + 1]);
        self.audio.copy_plugin_state(old.id, new.id);
        for (from, to) in old.effects().iter().zip(new.effects()) {
            self.audio.copy_plugin_state(from.id, to.id);
        }
        Some(new.id)
    }

    fn add_audio_track(&mut self) {
        let name = format!("Audio {}", self.doc.comp().tracks().len() + 1);
        self.doc.apply(Command::AddTrack { track: Track::new(name, Instrument::Audio), index: None });
    }

    fn choose_soundfont(&mut self) {
        let dialog = pick(
            rfd::FileDialog::new().set_title("Default SoundFont").add_filter("SoundFont", &["sf2", "SF2"]),
            self.config.soundfont.as_deref(),
        );
        self.ask(dialog, Ask::File, Picked::DefaultFont);
    }

    // ---- transport ----

    fn toggle_play(&mut self) {
        if self.audio.is_playing() || self.audio.is_counting() {
            self.audio.pause();
            return;
        }
        // A loop is entered from inside it.
        if let Some((from, to)) = self.loop_range() {
            if self.cursor < from || self.cursor >= to {
                self.seek(from);
            }
        }
        if self.record && self.config.count_in {
            // Count in one bar at the tempo and metre under the cursor.
            let comp = self.doc.comp();
            let sig = comp.meter().sig_at(self.cursor);
            let beat = comp.tempo().tick_to_secs(self.cursor + sig.beat_ticks()) - comp.tempo().tick_to_secs(self.cursor);
            self.audio.count_in(sig.num as u32, beat);
        } else {
            self.audio.play();
        }
    }

    /// The stretch to loop: one pass of the open segment.
    fn loop_range(&self) -> Option<(Tick, Tick)> {
        let seg = self.roll.segment.filter(|_| self.looping).and_then(|id| self.doc.comp().segment(id))?;
        Some((seg.start, seg.start + seg.len))
    }

    /// Keep the engine's loop on the open segment as it moves, grows or the tempo changes.
    fn sync_loop(&mut self) {
        let want = self.loop_range().map(|(a, b)| (a, b, self.doc.revision));
        if want != self.loop_sent {
            self.loop_sent = want;
            self.audio.set_loop(self.doc.comp(), want.map(|(a, b, _)| (a, b)));
        }
    }

    fn add_drum_track(&mut self) {
        let comp = self.doc.comp();
        let len = comp.meter().bar_start(2);
        let segment_id = Id(comp.next_id().0 + 1);
        let track = Track::new("Drums", Instrument::drums()).with_segment(Segment::new("Pattern", 0, len));
        if self.doc.apply(Command::AddTrack { track, index: None }) {
            self.roll.open(Some(segment_id));
            self.view = View::Drums;
        }
    }

    fn set_metronome(&mut self, on: bool) {
        self.config.metronome = on;
        self.audio.set_metronome(on);
        if let Err(e) = self.config.save() {
            self.status = format!("Could not save settings: {e:#}");
        }
    }

    fn seek(&mut self, tick: Tick) {
        self.cursor = tick.max(0);
        self.audio.seek(self.doc.comp(), self.cursor);
    }

    // ---- MIDI input ----

    fn choose_midi_input(&mut self, port: Option<String>, ctx: &egui::Context) {
        self.config.midi_off = port.is_none();
        match &port {
            Some(name) => match self.midi.connect(name, ctx) {
                Ok(()) => {
                    self.config.midi_input = self.midi.port.clone();
                    self.status = format!("MIDI input: {name}");
                }
                Err(e) => self.status = format!("{e:#}"),
            },
            None => {
                self.midi.disconnect();
                self.status = "MIDI input off".into();
            }
        }
        if let Err(e) = self.config.save() {
            self.status = format!("Could not save settings: {e:#}");
        }
    }

    /// Length of a step-input note: the staff's note value, or the roll's grid.
    fn step_len(&self) -> Tick {
        match self.view {
            View::Staff => self.staff.len(),
            _ if self.roll.snap > 1 => self.roll.snap,
            _ => PPQ,
        }
    }

    /// Handle what arrived from the MIDI keyboard: sound it on the open segment's
    /// track, and write it down if recording or step input is on.
    fn midi_input(&mut self) {
        if self.rolling != self.record {
            self.rolling = self.record;
            self.audio.stop_at_end(!self.record);
        }
        let events = self.midi.poll();
        // During a count-in nothing is written down yet.
        let counting = self.audio.is_counting();
        let playing = self.audio.is_playing();
        let recording = playing && self.record;
        // Notes do not go into a segment of recorded sound.
        let segment = self.roll.segment.filter(|id| self.doc.comp().segment(*id).is_some_and(|s| s.audio.is_none()));
        let snap = self.roll.snap;
        if !recording && !self.recorder.is_idle() {
            self.recorder.finish(&mut self.doc, segment, snap, self.cursor);
        }
        if events.is_empty() {
            return;
        }
        let track = self.roll_track();
        let now = std::time::Instant::now();
        let seconds = self.doc.comp().tempo().tick_to_secs(self.cursor);
        for (at, [status, d1, d2]) in events {
            let kind = status & 0xF0;
            let on = kind == 0x90 && d2 > 0;
            let off = kind == 0x80 || (kind == 0x90 && d2 == 0);
            if on {
                if let Some(t) = track {
                    self.audio.note_on(t, d1, d2);
                    self.thru.push((t, d1));
                }
            } else if off {
                for &(t, _) in self.thru.iter().filter(|k| k.1 == d1) {
                    self.audio.note_off(t, d1);
                }
                self.thru.retain(|k| k.1 != d1);
            } else if let (0xB0 | 0xE0, Some(t)) = (kind, track) {
                self.audio.midi(t, [kind, d1, d2]);
            }
            if !(on || off) {
                continue;
            }
            if recording {
                // The message is a little older than this frame's play position.
                let age = now.duration_since(at).as_secs_f64();
                let tick = self.doc.comp().tempo().secs_to_tick((seconds - age).max(0.0)).round() as Tick;
                if on {
                    self.recorder.note_on(tick, d1, d2);
                } else {
                    self.recorder.note_off(&mut self.doc, segment, snap, tick, d1);
                }
            } else if self.step && !playing && !counting && segment.is_some() {
                if on {
                    let len = self.step_len();
                    self.step_input.note_on(&mut self.doc, &mut self.roll, self.cursor, len, d1, d2);
                } else if let Some(advance) = self.step_input.note_off(d1) {
                    self.seek(self.cursor + advance);
                }
            }
        }
        if playing {
            self.step_input.reset();
        }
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
            self.save_as(None);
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
            if hit(Modifiers::NONE, Key::C) {
                self.set_metronome(!self.config.metronome);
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
                if ui.button("Import audio…").on_hover_text("Put a WAV file on a new audio track at the play cursor").clicked() {
                    self.import_audio(None);
                }
                ui.separator();
                if ui.button("Save").clicked() {
                    self.save();
                }
                if ui.button("Save As…").clicked() {
                    self.save_as(None);
                }
                ui.separator();
                if ui.button("Export MIDI…").clicked() {
                    self.export_midi();
                }
                if ui.button("Export WAV…").clicked() {
                    self.export_wav();
                }
                if ui.button("Export Bundle…").on_hover_text("Write the project into a folder of its own together with\nthe SoundFonts it plays, to open on another machine").clicked() {
                    self.export_bundle();
                }
                if ui.button("Export Plugins…").on_hover_text("Copy the VST3 plugins the piece uses into a folder,\nto drop into ~/.vst3 on another machine").clicked() {
                    self.export_plugins();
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
                ui.separator();
                if ui.add_enabled(self.scan.is_none(), egui::Button::new("Look for plugins")).clicked() {
                    self.scan = Some(Scan::start(self.audio.catalog().clone(), ui.ctx().clone()));
                }
                let catalog = self.audio.catalog();
                let found = if self.scan.is_some() { "looking…".to_string() } else { format!("{} plugins", catalog.plugins().len()) };
                ui.label(RichText::new(found).weak());
                for (path, error) in catalog.problems() {
                    ui.label(RichText::new(format!("⚠ {}: {error}", path.display())).weak());
                }
            });
            ui.menu_button("MIDI", |ui| {
                ui.label(RichText::new("Input").weak());
                let current = self.midi.port.clone();
                let mut choice = None;
                if ui.radio(current.is_none(), "None").clicked() {
                    choice = Some(None);
                }
                let ports = self.midi.ports();
                for name in &ports {
                    if ui.radio(current.as_ref() == Some(name), name).clicked() {
                        choice = Some(Some(name.clone()));
                    }
                }
                if ports.is_empty() {
                    ui.label(RichText::new("No MIDI inputs found").weak());
                }
                if let Some(port) = choice {
                    self.choose_midi_input(port, ui.ctx());
                }
            });
        });
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("⏮").on_hover_text("To start (Home)").clicked() {
                self.seek(0);
            }
            let playing = self.audio.is_playing() || self.audio.is_counting();
            let label = if playing { "⏸" } else { "▶" };
            if ui.add_enabled(self.audio.has_output(), egui::Button::new(label)).on_hover_text("Play / pause (Space)").clicked() {
                self.toggle_play();
            }
            let rec = RichText::new("Rec").color(if self.record { Color32::from_rgb(255, 90, 70) } else { ui.visuals().text_color() });
            ui.toggle_value(&mut self.record, rec).on_hover_text("While playing, record the MIDI keyboard into the open segment, and the audio input onto the audio track whose Input is on");
            if let Some(seconds) = self.audio.take_seconds() {
                ui.colored_label(Color32::from_rgb(255, 90, 70), format!("● {seconds:.1} s"));
            }
            if ui.toggle_value(&mut self.config.metronome, "Click").on_hover_text("Metronome (C)").clicked() {
                self.set_metronome(self.config.metronome);
            }
            if ui.checkbox(&mut self.config.count_in, "Count-in").on_hover_text("Count in one bar before recording starts").changed() {
                if let Err(e) = self.config.save() {
                    self.status = format!("Could not save settings: {e:#}");
                }
            }
            ui.toggle_value(&mut self.looping, "Loop").on_hover_text("Play the open segment round and round");
            ui.toggle_value(&mut self.step, "Step").on_hover_text("While stopped, notes played on the MIDI keyboard go in at the cursor");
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

            ui.selectable_value(&mut self.view, View::Tracks, "Tracks").on_hover_text("All tracks on a timeline");
            ui.selectable_value(&mut self.view, View::Roll, "Piano roll");
            ui.selectable_value(&mut self.view, View::Staff, "Staff").on_hover_text("Staff notation");
            ui.selectable_value(&mut self.view, View::Drums, "Drums").on_hover_text("Drum machine: a step grid, one row per sound");
            ui.toggle_value(&mut self.show_mixer, "Mixer").on_hover_text("Faders, pan and effect chains");
            ui.separator();
            ui.selectable_value(&mut self.roll.tool, Tool::Draw, "✏ Draw").on_hover_text("Draw notes (D)");
            ui.selectable_value(&mut self.roll.tool, Tool::Select, "Select").on_hover_text("Select notes (S)");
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
            } else if self.view == View::Drums {
                self.drum_tools(ui);
            } else if self.view == View::Tracks {
                self.arrange_tools(ui);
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
                if ui.button("#").on_hover_text("Raise the selected notes a semitone (+)").clicked() {
                    StaffView::alter(&mut self.doc, &self.roll, 1);
                }
                if ui.button("b").on_hover_text("Lower the selected notes a semitone (-)").clicked() {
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

    /// Segment operations of the track view.
    fn arrange_tools(&mut self, ui: &mut Ui) {
        let comp = self.doc.comp().clone();
        ui.label("Form");
        let field = egui::TextEdit::singleline(&mut self.form_text).desired_width(300.0).hint_text("Intro:4 A:8 B A C A A Outro:4");
        let r = ui.add(field).on_hover_text("The sections of the piece in order. :n plays a section n times; the same name is a repeat. A section is as long as the segments labelled with its name. Enter applies.");
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            match crate::form::parse(&self.form_text, comp.sections()) {
                // Labelled segments are laid out by the form along with it.
                Ok(sections) if sections.as_slice() != comp.sections() => {
                    crate::form::apply_placed(&mut self.doc, Some(Command::SetStructure { sections }));
                }
                Ok(_) => {
                    crate::form::apply_placed(&mut self.doc, None);
                }
                Err(e) => self.status = format!("Form: {e}"),
            }
        } else if !r.has_focus() {
            // Follow the document (undo, opening a project) while not being edited.
            let text = crate::form::to_text(self.doc.comp().sections());
            if self.form_text != text {
                self.form_text = text;
            }
        }
        let fillable = self.roll.segment.is_some_and(|id| crate::form::can_fill(&comp, id));
        let hint = "Put the segment in every section it belongs to, as linked copies: the sections named like its label, or else like the section it sits in";
        if ui.add_enabled(fillable, egui::Button::new("Fill repeats")).on_hover_text(hint).on_disabled_hover_text(format!("{hint}. Needs a form, and a selected segment whose label or place matches a section.")).clicked() {
            if let Some(id) = self.roll.segment {
                let places = crate::form::fill_repeats(&mut self.doc, id);
                self.status = format!("The segment is now in {places} section{}", if places == 1 { "" } else { "s" });
            }
        }
        if let Some(id) = self.roll.segment.filter(|id| arrange::is_free(&comp, *id)) {
            if ui.button("Relink").on_hover_text("Let the form place this segment again; it takes the music of the others with its label").clicked() {
                arrange::relink(&mut self.doc, id);
            }
        } else {
            let tied = self.roll.segment.filter(|id| arrange::can_unlink(&comp, *id));
            let hint = "Edit this segment on its own: no longer a linked copy, and left alone by the form";
            if ui.add_enabled(tied.is_some(), egui::Button::new("Unlink")).on_hover_text(hint).clicked() {
                if let Some(id) = tied {
                    arrange::unlink(&mut self.doc, id);
                }
            }
        }
        ui.separator();
        let seg = self.roll.segment.and_then(|id| comp.segment(id));
        ui.add_enabled_ui(seg.is_some(), |ui| {
            let Some(seg) = seg else {
                ui.label(RichText::new("Pick a segment").weak());
                return;
            };
            ui.label("Label");
            let mut name = seg.name.clone();
            let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(90.0)).on_hover_text("What this segment is: A, Intro, Chorus… or several, as in A B");
            self.gesture_edit(&r, Command::SetSegment { segment: seg.id, name: Some(name), len: None, repeats: None });
            if r.lost_focus() {
                // A finished label says where the segment goes in the form.
                crate::form::apply_placed(&mut self.doc, None);
            }
            let stay = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
            egui::containers::menu::MenuButton::new("Pick")
                .config(stay)
                .ui(ui, |ui| arrange::label_menu(ui, &mut self.doc, seg.id))
                .0
                .on_hover_text("Label the segment with sections of the form: one, or several for music they share");
            let inside = self.cursor > seg.start && self.cursor < seg.start + seg.len;
            if ui.add_enabled(inside, egui::Button::new("Split")).on_hover_text("Cut the segment at the play cursor").clicked() {
                arrange::split(&mut self.doc, seg.id, self.cursor);
            }
            if ui.button("Duplicate").on_hover_text("Put a copy straight after the segment").clicked() {
                if let Some(copy) = arrange::duplicate(&mut self.doc, seg.id) {
                    self.roll.open(Some(copy));
                }
            }
            if ui.button("Join").on_hover_text("Merge with the next segment on the track").clicked() {
                arrange::join_next(&mut self.doc, seg.id);
            }
            if ui.button("Delete").clicked() {
                self.doc.apply(Command::RemoveSegment { segment: seg.id });
            }
            let mut repeats = seg.repeats;
            ui.label("Repeats");
            let r = ui.add(egui::DragValue::new(&mut repeats).range(0..=999).speed(0.05));
            self.gesture_edit(&r, Command::SetSegment { segment: seg.id, name: None, len: None, repeats: Some(repeats) });
        });
        ui.separator();
        ui.label("Zoom");
        let mut zoom = self.arrange.px_per_tick.log2();
        if ui.add(egui::Slider::new(&mut zoom, -9.0..=-1.0).show_value(false)).changed() {
            self.arrange.px_per_tick = zoom.exp2();
        }
    }

    /// The editor a segment opens in: the drum grid for a kit, otherwise the piano roll.
    fn editor_for(&self, segment: Id) -> View {
        let comp = self.doc.comp();
        match comp.locate_segment(segment) {
            Some((track, index)) if comp.tracks()[track].segments()[index].audio.is_some() => View::Tracks,
            Some((track, _)) if drums::is_kit(&comp.tracks()[track].instrument) => View::Drums,
            _ => View::Roll,
        }
    }

    /// Pattern length, repeats and rows of the drum grid.
    fn drum_tools(&mut self, ui: &mut Ui) {
        let comp = self.doc.comp().clone();
        let open = self.roll.segment.and_then(|id| Some((comp.locate_segment(id)?.0, comp.segment(id)?)));
        let Some((track, seg)) = open else { return };
        let set = |len, repeats| Command::SetSegment { segment: seg.id, name: None, len, repeats };
        let meter = comp.meter();
        let first = meter.bar_at(seg.start).0;
        let mut bars = meter.bar_at(seg.start + seg.len - 1).0 - first + 1;
        ui.label("Bars");
        let r = ui.add(egui::DragValue::new(&mut bars).range(1..=64).speed(0.05)).on_hover_text("Length of the pattern");
        self.gesture_edit(&r, set(Some(meter.bar_start(first + bars) - seg.start), None));
        let mut repeats = seg.repeats;
        ui.label("Repeats");
        let r = ui.add(egui::DragValue::new(&mut repeats).range(0..=999).speed(0.05)).on_hover_text("Extra passes of the pattern in the piece");
        self.gesture_edit(&r, set(None, Some(repeats)));
        ui.separator();
        let kit = drums::is_kit(&comp.tracks()[track].instrument);
        egui::ComboBox::from_id_salt("drum-row").width(70.0).selected_text("+ Row").show_ui(ui, |ui| {
            for pitch in (if kit { 27..=87u8 } else { 0..=127 }).rev() {
                if ui.selectable_label(false, format!("{pitch}  {}", drums::track_row_name(&comp.tracks()[track], pitch, kit))).clicked() {
                    self.drums.add_row(pitch);
                }
            }
        });
        if !kit {
            ui.label(RichText::new("Not a drum kit: pick a bank 128 preset on the track").weak());
        }
        ui.separator();
        let lane = &comp.tracks()[track];
        let mut swing = lane.swing;
        ui.label("Swing");
        let mut percent = (swing.amount * 100.0).round();
        let slider = egui::Slider::new(&mut percent, Swing::STRAIGHT * 100.0..=Swing::MAX * 100.0).fixed_decimals(0).suffix("%");
        let r = ui.add(slider).on_hover_text("How late the off-beats of the whole track are played: 50% is straight, 67% a triplet feel");
        swing.amount = percent / 100.0;
        self.gesture_edit(&r, Command::SetSwing { track: lane.id, swing });
        let name = |grid: Tick| if grid == PPQ / 2 { "8ths" } else { "16ths" };
        egui::ComboBox::from_id_salt("drum-swing-grid").width(60.0).selected_text(name(swing.grid)).show_ui(ui, |ui| {
            for grid in [PPQ / 2, PPQ / 4] {
                if ui.selectable_label(swing.grid == grid, name(grid)).clicked() && swing.grid != grid {
                    self.doc.apply(Command::SetSwing { track: lane.id, swing: Swing { grid, ..swing } });
                }
            }
        });
        ui.separator();
        ui.label("Zoom");
        ui.add(egui::Slider::new(&mut self.drums.cell_w, 14.0..=60.0).show_value(false));
        ui.separator();
        ui.label(RichText::new("Shift+drag selects").weak()).on_hover_text(
            "Hold Shift and drag over the grid to select a block of cells; over the ruler, those steps of every row.\nCtrl+C copies, Ctrl+X cuts, Delete clears, Ctrl+V pastes at the selection: straight after it when it is what you just copied, so pasting again repeats the pattern.\nShift+click a cell to say where a paste goes. Ctrl+A selects everything, Escape nothing.",
        );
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
                        if ui.small_button("Copy").on_hover_text("Duplicate track: a copy below, with the same sound, effects and music").clicked() {
                            self.duplicate_track(track.id);
                        }
                        if ui.small_button("🗑").on_hover_text("Remove track").clicked() {
                            self.doc.apply(Command::RemoveTrack { track: track.id });
                        }
                    });

                    let recorded = track.instrument == Instrument::Audio;
                    if recorded {
                        self.audio_controls(ui, track);
                    } else {
                        self.instrument_picker(ui, track);
                    }

                    ui.horizontal(|ui| {
                        let mut gain = track.gain;
                        let r = ui.add(egui::Slider::new(&mut gain, 0.0..=2.0).show_value(false)).on_hover_text("Volume");
                        let mut cmd = set(track.id);
                        if let Command::SetTrack { gain: g, .. } = &mut cmd {
                            *g = Some(gain);
                        }
                        self.gesture_edit(&r, cmd);
                        let peak = self.audio.track_level(index).min(1.0);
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
                            let holds = if seg.audio.is_some() { "audio".to_string() } else { format!("{} notes", seg.notes().len()) };
                            let label = format!("{}  ·  bars {bar}–{last}  ·  {holds}", seg.name);
                            if ui.selectable_label(self.roll.segment == Some(seg.id), label).clicked() {
                                self.roll.open(Some(seg.id));
                            }
                            if ui.small_button("✖").on_hover_text("Remove segment").clicked() {
                                self.doc.apply(Command::RemoveSegment { segment: seg.id });
                            }
                        });
                    }
                    if !recorded && ui.small_button("+ Segment").clicked() {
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
            if ui.button("+ Drum track").on_hover_text("A percussion track with a pattern to program").clicked() {
                self.add_drum_track();
            }
            if ui.button("+ Audio track").on_hover_text("A track of recorded or imported sound").clicked() {
                self.add_audio_track();
            }
            if ui.button("+ Track").clicked() {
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

    /// What an audio track has in place of an instrument: its input switch and import.
    fn audio_controls(&mut self, ui: &mut Ui, track: &Track) {
        ui.horizontal(|ui| {
            let armed = self.audio_target == Some(track.id);
            let red = Color32::from_rgb(255, 90, 70);
            let text = RichText::new("● Input").color(if armed { red } else { ui.visuals().text_color() });
            let hint = match self.audio.input_name().filter(|_| armed) {
                Some(device) => format!("Recording from {device} onto this track while Rec is on and the piece plays"),
                None => "Record the audio input onto this track: switch this on, then Rec, then play".to_string(),
            };
            if ui.selectable_label(armed, text).on_hover_text(hint).clicked() {
                self.audio_target = (!armed).then_some(track.id);
            }
            if ui.button("Import…").on_hover_text("Put a WAV file on this track at the play cursor").clicked() {
                self.import_audio(Some(track.id));
            }
            let name = |c: Channels| match c {
                Channels::Stereo => "Stereo",
                Channels::Mono => "Mono",
                Channels::Left => "Left",
                Channels::Right => "Right",
            };
            let hint = |c: Channels| match c {
                Channels::Stereo => "Each side as it was recorded",
                Channels::Mono => "Both sides mixed, heard in both ears",
                Channels::Left => "The left side only, heard in both ears: for a take with sound on the left alone",
                Channels::Right => "The right side only, heard in both ears: for a take with sound on the right alone",
            };
            egui::ComboBox::from_id_salt(("channels", track.id))
                .width(60.0)
                .selected_text(name(track.channels))
                .show_ui(ui, |ui| {
                    for c in Channels::ALL {
                        if ui.selectable_label(track.channels == c, name(c)).on_hover_text(hint(c)).clicked() && track.channels != c {
                            self.doc.apply(Command::SetChannels { track: track.id, channels: c });
                        }
                    }
                })
                .response
                .on_hover_text("Which sides of the recorded sound are heard");
            if armed {
                // What is coming in.
                let level = self.audio.input_level();
                let (rect, _) = ui.allocate_exact_size(egui::vec2(50.0, 8.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 2.0, Color32::from_gray(40));
                let mut bar = rect;
                bar.set_width(rect.width() * level.min(1.0).sqrt());
                ui.painter().rect_filled(bar, 2.0, if level >= 1.0 { red } else { Color32::from_rgb(90, 200, 120) });
            }
        });
    }

    fn instrument_picker(&mut self, ui: &mut Ui, track: &Track) {
        let (path, current) = match &track.instrument {
            Instrument::SoundFont { path, bank, program } => (path.clone(), Some((*bank, *program))),
            Instrument::None | Instrument::Audio | Instrument::Plugin(_) => (None, None),
        };
        let plugin = match &track.instrument {
            Instrument::Plugin(plugin) => Some(plugin.clone()),
            _ => None,
        };
        let presets = self.audio.presets(path.as_deref());
        let name_of = |bank: u8, program: u8| {
            presets
                .iter()
                .find(|p| (p.0, p.1) == (bank, program))
                .map_or(format!("{bank}:{program}"), |p| format!("{}:{} {}", p.0, p.1, p.2))
        };
        let text = match &plugin {
            Some(plugin) => plugin.name.clone(),
            None => current.map_or("No instrument".to_string(), |(b, p)| name_of(b, p)),
        };
        let mut chosen = current;
        // Taking a plugin off the track, and putting one on.
        let mut clear = false;
        let mut new_plugin = None;
        // `Some(font)` once the user asks for another SoundFont; `Some(None)` is the default one.
        let mut new_font: Option<Option<PathBuf>> = None;
        // The answer of the file dialog opened from here.
        if let Some((_, file)) = self.font_picked.take_if(|(id, _)| *id == track.id) {
            new_font = Some(Some(file));
        }
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("instrument").width(160.0).selected_text(text).show_ui(ui, |ui| {
                if plugin.is_some() {
                    clear = ui.selectable_label(false, "No instrument").clicked();
                } else {
                    ui.selectable_value(&mut chosen, None, "No instrument");
                }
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
                    self.ask(dialog, Ask::File, Picked::TrackFont(track.id));
                }
                if ui.add_enabled(path.is_some(), egui::Button::new("Use default SoundFont")).clicked() {
                    new_font = Some(None);
                }
            })
            .response
            .on_hover_text(format!("SoundFont: {font_name}"));
            let label = if plugin.is_some() { RichText::new("VST").strong() } else { RichText::new("VST") };
            ui.menu_button(label, |ui| {
                new_plugin = plugins::menu(ui, self.audio.catalog(), true, plugin.as_ref());
            })
            .response
            .on_hover_text("Play the track with a plugin instrument");
        });

        let instrument = if let Some(plugin) = new_plugin {
            Instrument::Plugin(plugin)
        } else if clear {
            Instrument::None
        } else if let Some(font) = new_font {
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
            for file in &self.audio.missing {
                ui.colored_label(Color32::from_rgb(230, 170, 60), format!("⚠ audio file {file} is missing"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let peak = self.audio.master_peak();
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
                    self.save_then(action);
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

        self.poll_dialog();
        // While a file dialog is open the window is drawn but takes no orders.
        let asking = self.dialog.is_some();
        if asking {
            ui.disable();
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        } else {
            self.shortcuts(ui);
        }
        self.audio.update_levels();
        let playing = self.audio.is_playing();
        if playing {
            if let Some(pos) = self.audio.position(self.doc.comp()) {
                self.cursor = pos.round() as Tick;
            }
        }
        self.midi_input();
        self.audio_input();
        if let Some(result) = self.scan.as_ref().and_then(Scan::poll) {
            self.scan = None;
            match result {
                Ok((catalog, scanned)) => {
                    if scanned > 0 {
                        self.status = format!("Found {} plugins", catalog.plugins().len());
                    }
                    self.audio.set_catalog(catalog);
                }
                Err(e) => self.status = format!("Looking for plugins failed: {e:#}"),
            }
        }
        if self.audio.pump_editors() {
            // The plugins' windows are drawn and answered from here.
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(15));
        }
        if self.audio.plugins_edited() {
            self.doc.dirty = true;
        }
        self.waves.sync(self.doc.comp(), &self.audio.pool);

        egui::Panel::top("menu").show(ui, |ui| self.menu(ui));
        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("tracks").default_size(250.0).show(ui, |ui| self.tracks(ui));
        if self.show_mixer {
            // Never taller than the room there is: a panel that does not fit is misplaced.
            let height = MIXER_H.min(ui.available_rect_before_wrap().height());
            egui::Panel::bottom("mixer").exact_size(height).show(ui, |ui| self.mixer(ui));
        }
        let mut events = Vec::new();
        egui::CentralPanel::no_frame().show(ui, |ui| {
            match self.view {
                View::Roll => self.roll.ui(ui, &mut self.doc, self.cursor as f64, playing, &mut events),
                View::Tracks => {
                    let opened = self.arrange.ui(ui, &mut self.doc, &mut self.roll, &self.waves, self.cursor as f64, playing, &mut events);
                    if let Some(id) = opened {
                        self.view = self.editor_for(id);
                    }
                }
                View::Drums => self.drums.ui(ui, &mut self.doc, &self.roll, self.cursor as f64, playing, &mut events),
                View::Staff => self.staff.ui(ui, &mut self.doc, &mut self.roll, self.cursor as f64, playing, &mut events),
            }
        });
        if !asking {
            self.confirm(ui);
        }
        // An answer nobody took up is not kept for later.
        self.font_picked = None;

        // The engine must know the document before it gets notes for it.
        self.audio.sync(self.doc.comp(), self.doc.revision);
        self.sync_loop();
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
        if playing || ringing || self.audio.is_counting() || self.audio.levels_moving() {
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
            Ok(Box::new(App::new(comp, path, soundfont, &cc.egui_ctx)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("could not start the window: {e}"))
}
