//! Keeps the audio engine in step with the document.

use cc_engine::live::{self, AudioInput, AudioOutput, Take};
use cc_engine::{AudioPool, FontCache, Msg, Playback, build_graph, frame_to_tick, take_peak, tick_to_frame};
use cc_plugins::{Catalog, Rack};
use cc_engine::effects;
use cc_score::{Composition, Effect, Id, Instrument, PluginRef, Tick, Tuned};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub type Presets = Arc<Vec<(u8, u8, String)>>;

/// What a track's part of the mixer graph is made of: when it changes the graph is
/// built again.
type Signature = Vec<(Id, Instrument, Vec<Tuned>, Vec<(Id, PluginRef)>)>;

/// The places in a composition that hold a plugin: tracks with a plugin instrument
/// and effects that are plugins.
pub fn plugin_slots(comp: &Composition) -> HashSet<Id> {
    let mut slots = HashSet::new();
    for t in comp.tracks() {
        if matches!(t.instrument, Instrument::Plugin(_)) {
            slots.insert(t.id);
        }
        slots.extend(t.effects().iter().filter(|e| e.plugin.is_some()).map(|e| e.id));
    }
    slots
}

pub struct Audio {
    out: Option<AudioOutput>,
    /// Device description, or why there is no sound.
    pub status: String,
    fonts: FontCache,
    /// The running plugins of the open project.
    plugins: Rack,
    presets: HashMap<PathBuf, Presets>,
    signature: Option<Signature>,
    synced: Option<u64>,
    /// Effect chains as the engine has them, per track.
    effects: Vec<Vec<Effect>>,
    meters: Arc<[AtomicU32]>,
    /// Meter readings of this frame, falling back slowly: per track, and master left/right.
    levels: Vec<f32>,
    master_level: (f32, f32),
    master_peak: f32,
    pub warnings: Vec<String>,
    /// Recorded and imported sound of the open project.
    pub pool: AudioPool,
    /// Audio files the piece uses that are not in the pool.
    pub missing: Vec<String>,
    /// The input device, once recording from it has been asked for.
    input: Option<AudioInput>,
    input_level: f32,
    /// Auditioned notes waiting for their note-off: (when, track, pitch).
    ringing: Vec<(Instant, usize, u8)>,
}

impl Audio {
    pub fn new(default_font: Option<PathBuf>, catalog: Catalog) -> Audio {
        let (out, status) = match live::start() {
            Ok(out) => {
                let status = format!("{} · {} Hz", out.device_name, out.controller.sample_rate);
                (Some(out), status)
            }
            Err(e) => (None, format!("No audio: {e:#}")),
        };
        Audio {
            out,
            status,
            fonts: FontCache::new(default_font),
            plugins: Rack::new(catalog),
            presets: HashMap::new(),
            signature: None,
            synced: None,
            effects: Vec::new(),
            levels: Vec::new(),
            master_level: (0.0, 0.0),
            master_peak: 0.0,
            meters: Arc::from(Vec::new()),
            warnings: Vec::new(),
            pool: AudioPool::new(),
            missing: Vec::new(),
            input: None,
            input_level: 0.0,
            ringing: Vec::new(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.out.as_ref().map_or(48000, |o| o.controller.sample_rate)
    }

    pub fn default_font(&self) -> Option<&Path> {
        self.fonts.default.as_deref()
    }

    pub fn set_default_font(&mut self, path: Option<PathBuf>) {
        self.fonts.default = path;
        self.signature = None;
        self.synced = None;
    }

    /// Load a SoundFont into the cache, to learn whether it is usable.
    pub fn check_font(&mut self, path: &Path) -> anyhow::Result<()> {
        self.fonts.get(path).map(drop)
    }

    fn send(&mut self, msg: Msg) {
        if let Some(out) = &mut self.out {
            out.controller.send(msg);
        }
    }

    /// Bring the engine up to date with the document. Cheap when nothing changed.
    pub fn sync(&mut self, comp: &Composition, revision: u64) {
        if let Some(out) = &mut self.out {
            out.controller.collect_garbage();
        }
        if self.plugins.latency_changed() {
            // Line the tracks up again.
            self.signature = None;
            self.synced = None;
        }
        if self.synced == Some(revision) {
            return;
        }
        self.synced = Some(revision);
        let rate = self.sample_rate();
        let signature: Signature = comp
            .tracks()
            .iter()
            .map(|t| {
                let plugins = t.effects().iter().filter_map(|e| Some((e.id, e.plugin.clone()?))).collect();
                (t.id, t.instrument.clone(), t.tuned().to_vec(), plugins)
            })
            .collect();
        if self.signature.as_ref() != Some(&signature) {
            // Instruments or plugins changed: rebuild the graph. This restarts every
            // SoundFont synth and built-in effect; plugins that stay keep running.
            let (graph, warnings) = build_graph(comp, rate, &mut self.fonts, &mut self.plugins);
            self.meters = graph.meters.clone();
            self.warnings = warnings;
            self.signature = Some(signature);
            self.send(Msg::SetGraph(Box::new(graph)));
        } else {
            // Effects: swap a chain whose make-up changed, otherwise send what moved.
            for (i, t) in comp.tracks().iter().enumerate() {
                let (now, sent) = (t.effects(), self.effects.get(i).map_or(&[][..], |e| e.as_slice()));
                if now == sent {
                    continue;
                }
                let same_chain = now.len() == sent.len() && now.iter().zip(sent).all(|(a, b)| (a.id, a.kind, &a.plugin) == (b.id, b.kind, &b.plugin));
                if !same_chain {
                    // Plugins in the chain are the ones already running, and any that
                    // could not start were reported when the graph was built.
                    let chain = effects::chain(t, rate, &mut self.plugins, &mut Vec::new());
                    self.send(Msg::SetEffects { track: i, effects: chain });
                    continue;
                }
                let mut changes = Vec::new();
                for (j, (a, b)) in now.iter().zip(sent).enumerate() {
                    if a.bypass != b.bypass {
                        changes.push(Msg::SetBypass { track: i, effect: j, on: a.bypass });
                    }
                    for (index, value) in a.params.iter().enumerate().filter(|(k, v)| b.params.get(*k) != Some(*v)) {
                        changes.push(Msg::SetParam { track: i, effect: j, index, value: *value });
                    }
                }
                for msg in changes {
                    self.send(msg);
                }
            }
            let any_solo = comp.tracks().iter().any(|t| t.solo);
            for (i, t) in comp.tracks().iter().enumerate() {
                let mute = t.mute || (any_solo && !t.solo);
                self.send(Msg::SetMix { track: i, gain: t.gain, pan: t.pan, mute });
            }
        }
        let slots = plugin_slots(comp);
        self.plugins.retain(|id| slots.contains(&id));
        self.effects = comp.tracks().iter().map(|t| t.effects().to_vec()).collect();
        self.send(Msg::SetMaster(comp.master()));
        let (playback, missing) = Playback::compile_with_audio(comp, rate, &mut self.pool);
        self.missing = missing;
        self.send(Msg::SetPlayback(Box::new(playback)));
    }

    // ---- plugins ----

    pub fn catalog(&self) -> &Catalog {
        &self.plugins.catalog
    }

    /// The running plugin of a place in the piece: a track's id for its instrument,
    /// an effect's for the effect.
    pub fn plugin(&self, slot: Id) -> Option<&cc_plugins::Instance> {
        self.plugins.get(slot)
    }

    /// Open the plugin's own window, or bring it to the front.
    pub fn open_editor(&mut self, slot: Id, title: &str) -> anyhow::Result<()> {
        self.plugins.open_editor(slot, title)
    }

    pub fn close_editor(&mut self, slot: Id) {
        self.plugins.close_editor(slot);
    }

    pub fn editor_open(&self, slot: Id) -> bool {
        self.plugins.editor_open(slot)
    }

    /// Keep the plugins' windows going. Returns whether any is open.
    pub fn pump_editors(&mut self) -> bool {
        self.plugins.pump_editors()
    }

    /// Take a new list of the plugins on this machine, and try again for those of
    /// the piece that were missing.
    pub fn set_catalog(&mut self, catalog: Catalog) {
        self.plugins.catalog = catalog;
        if !self.warnings.is_empty() {
            self.signature = None;
            self.synced = None;
        }
    }

    /// Let the plugin that starts in one place begin with the settings of another's.
    pub fn copy_plugin_state(&mut self, from: Id, to: Id) {
        self.plugins.copy_state(from, to);
    }

    /// Start the plugins of a newly opened project from their saved states.
    pub fn set_plugin_states(&mut self, states: HashMap<Id, Vec<u8>>) {
        self.plugins.set_states(states);
        self.signature = None;
        self.synced = None;
    }

    /// What each plugin of the piece wants kept, by its place in the piece.
    pub fn plugin_states(&self, comp: &Composition) -> Vec<(Id, Vec<u8>)> {
        let slots = plugin_slots(comp);
        self.plugins.states(|id| slots.contains(&id))
    }

    /// A rack of its own for rendering the piece somewhere else than the output
    /// device, with every plugin as it is now.
    pub fn offline_plugins(&self, comp: &Composition) -> Rack {
        let mut rack = Rack::new(self.plugins.catalog.clone());
        rack.set_states(self.plugin_states(comp).into_iter().collect());
        rack
    }

    /// Whether a plugin's settings were changed from its own side since last asked.
    pub fn plugins_edited(&self) -> bool {
        self.plugins.take_edited()
    }

    // ---- recording from the input device ----

    /// Open the default input device, if it is not open yet.
    pub fn open_input(&mut self) -> anyhow::Result<()> {
        if self.input.is_none() {
            let out = self.out.as_ref().ok_or_else(|| anyhow::anyhow!("no audio output to record along with"))?;
            self.input = Some(live::start_input(out.controller.shared.clone())?);
        }
        Ok(())
    }

    pub fn has_input(&self) -> bool {
        self.input.is_some()
    }

    pub fn close_input(&mut self) {
        self.input = None;
        self.input_level = 0.0;
    }

    /// Name and sample rate of the open input device.
    pub fn input_name(&self) -> Option<String> {
        self.input.as_ref().map(|i| format!("{} · {} Hz", i.device_name, i.sample_rate))
    }

    /// Keep what the input hears from the moment playback starts.
    pub fn arm_input(&mut self) {
        if let Some(input) = &mut self.input {
            input.arm();
        }
    }

    pub fn input_armed(&self) -> bool {
        self.input.as_ref().is_some_and(|i| i.is_armed())
    }

    /// Seconds recorded since arming, once the take is under way.
    pub fn take_seconds(&self) -> Option<f64> {
        self.input.as_ref().filter(|i| i.is_armed() && i.has_started()).map(|i| i.seconds())
    }

    /// Take in what was recorded since the last frame, and read the input meter.
    pub fn poll_input(&mut self) {
        if let Some(input) = &mut self.input {
            input.poll();
            self.input_level = input.take_peak().max(self.input_level * 0.88);
        }
    }

    pub fn input_level(&self) -> f32 {
        self.input_level
    }

    /// Stop recording and hand over the take, if anything was recorded.
    pub fn finish_take(&mut self) -> Option<Take> {
        self.input.as_mut()?.finish()
    }

    /// Read the meters. Call once a frame; the getters below return what was read.
    pub fn update_levels(&mut self) {
        const FALL: f32 = 0.88;
        self.levels.resize(self.meters.len(), 0.0);
        for (level, meter) in self.levels.iter_mut().zip(self.meters.iter()) {
            *level = take_peak(meter).max(*level * FALL);
        }
        let (l, r) = match &self.out {
            Some(o) => (take_peak(&o.controller.shared.peak[0]), take_peak(&o.controller.shared.peak[1])),
            None => (0.0, 0.0),
        };
        self.master_peak = l.max(r);
        self.master_level = (l.max(self.master_level.0 * FALL), r.max(self.master_level.1 * FALL));
    }

    /// Whether any meter is still falling (so the display should keep refreshing).
    pub fn levels_moving(&self) -> bool {
        self.input.is_some() || self.levels.iter().chain([&self.master_level.0, &self.master_level.1]).any(|l| *l > 0.001)
    }

    pub fn track_level(&self, track: usize) -> f32 {
        self.levels.get(track).copied().unwrap_or(0.0)
    }

    pub fn master_levels(&self) -> (f32, f32) {
        self.master_level
    }

    /// Loudest master sample since the previous frame.
    pub fn master_peak(&self) -> f32 {
        self.master_peak
    }

    pub fn is_playing(&self) -> bool {
        self.out.as_ref().is_some_and(|o| o.controller.shared.playing.load(Ordering::Relaxed))
    }

    pub fn has_output(&self) -> bool {
        self.out.is_some()
    }

    pub fn position(&self, comp: &Composition) -> Option<f64> {
        let out = self.out.as_ref()?;
        let frame = out.controller.shared.position.load(Ordering::Relaxed);
        Some(frame_to_tick(comp, frame, out.controller.sample_rate))
    }

    pub fn play(&mut self) {
        self.send(Msg::Play);
    }

    pub fn pause(&mut self) {
        self.send(Msg::Pause);
    }

    pub fn seek(&mut self, comp: &Composition, tick: Tick) {
        let frame = tick_to_frame(comp, tick, self.sample_rate());
        self.send(Msg::Seek(frame));
    }

    pub fn note_on(&mut self, track: usize, pitch: u8, vel: u8) {
        self.send(Msg::Midi { track, msg: [0x90, pitch, vel] });
    }

    pub fn note_off(&mut self, track: usize, pitch: u8) {
        self.send(Msg::Midi { track, msg: [0x80, pitch, 0] });
    }

    /// Loop between two ticks, or play straight through.
    pub fn set_loop(&mut self, comp: &Composition, range: Option<(Tick, Tick)>) {
        let rate = self.sample_rate();
        let frames = range.map(|(a, b)| (tick_to_frame(comp, a, rate), tick_to_frame(comp, b, rate)));
        self.send(Msg::SetLoop(frames));
    }

    /// A count-in is sounding before playback starts.
    pub fn is_counting(&self) -> bool {
        self.out.as_ref().is_some_and(|o| o.controller.shared.counting.load(Ordering::Relaxed))
    }

    /// Click `beats` times, `seconds` apart, then play.
    pub fn count_in(&mut self, beats: u32, seconds: f64) {
        let beat_frames = (seconds * self.sample_rate() as f64).round() as u32;
        self.send(Msg::CountIn { beats, beat_frames });
    }

    pub fn set_metronome(&mut self, on: bool) {
        self.send(Msg::SetMetronome(on));
    }

    /// Whether playback stops at the end of the piece (off while recording).
    pub fn stop_at_end(&mut self, on: bool) {
        self.send(Msg::SetStopAtEnd(on));
    }

    /// Pass a channel message (controller, pitch bend) to a track's instrument.
    pub fn midi(&mut self, track: usize, msg: [u8; 3]) {
        self.send(Msg::Midi { track, msg });
    }

    /// Sound a note for a moment.
    pub fn audition(&mut self, track: usize, pitch: u8, vel: u8) {
        if self.is_playing() {
            return;
        }
        self.note_on(track, pitch, vel);
        self.ringing.push((Instant::now() + Duration::from_millis(220), track, pitch));
    }

    /// Release auditioned notes that have rung long enough. Returns true while any
    /// are still sounding.
    pub fn release_due(&mut self) -> bool {
        let now = Instant::now();
        let (due, rest): (Vec<_>, Vec<_>) = self.ringing.drain(..).partition(|r| r.0 <= now);
        self.ringing = rest;
        for (_, track, pitch) in due {
            self.note_off(track, pitch);
        }
        !self.ringing.is_empty()
    }

    /// Presets of a SoundFont (the default one for `None`), sorted by bank and program.
    pub fn presets(&mut self, path: Option<&Path>) -> Presets {
        let Some(path) = path.map(Path::to_path_buf).or_else(|| self.fonts.default.clone()) else {
            return Presets::default();
        };
        if let Some(p) = self.presets.get(&path) {
            return p.clone();
        }
        let mut list: Vec<(u8, u8, String)> = match self.fonts.get(&path) {
            Ok(font) => font
                .get_presets()
                .iter()
                .map(|p| {
                    (
                        p.get_bank_number().clamp(0, 128) as u8,
                        p.get_patch_number().clamp(0, 127) as u8,
                        p.get_name().trim().to_string(),
                    )
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        list.sort();
        let list = Arc::new(list);
        self.presets.insert(path, list.clone());
        list
    }
}
