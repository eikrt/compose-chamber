//! Keeps the audio engine in step with the document.

use cc_engine::live::{self, AudioOutput};
use cc_engine::{FontCache, Msg, Playback, build_graph, frame_to_tick, take_peak, tick_to_frame};
use cc_engine::effects;
use cc_score::{Composition, Effect, Id, Instrument, Tick};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub type Presets = Arc<Vec<(u8, u8, String)>>;

pub struct Audio {
    out: Option<AudioOutput>,
    /// Device description, or why there is no sound.
    pub status: String,
    fonts: FontCache,
    presets: HashMap<PathBuf, Presets>,
    signature: Option<Vec<(Id, Instrument)>>,
    synced: Option<u64>,
    /// Effect chains as the engine has them, per track.
    effects: Vec<Vec<Effect>>,
    meters: Arc<[AtomicU32]>,
    /// Meter readings of this frame, falling back slowly: per track, and master left/right.
    levels: Vec<f32>,
    master_level: (f32, f32),
    master_peak: f32,
    pub warnings: Vec<String>,
    /// Auditioned notes waiting for their note-off: (when, track, pitch).
    ringing: Vec<(Instant, usize, u8)>,
}

impl Audio {
    pub fn new(default_font: Option<PathBuf>) -> Audio {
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
            presets: HashMap::new(),
            signature: None,
            synced: None,
            effects: Vec::new(),
            levels: Vec::new(),
            master_level: (0.0, 0.0),
            master_peak: 0.0,
            meters: Arc::from(Vec::new()),
            warnings: Vec::new(),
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
        if self.synced == Some(revision) {
            return;
        }
        self.synced = Some(revision);
        let rate = self.sample_rate();
        let signature: Vec<(Id, Instrument)> =
            comp.tracks().iter().map(|t| (t.id, t.instrument.clone())).collect();
        if self.signature.as_ref() != Some(&signature) {
            // Instruments changed: rebuild the graph (this restarts every synth).
            let (graph, warnings) = build_graph(comp, rate, &mut self.fonts);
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
                let same_chain = now.len() == sent.len() && now.iter().zip(sent).all(|(a, b)| (a.id, a.kind) == (b.id, b.kind));
                if !same_chain {
                    self.send(Msg::SetEffects { track: i, effects: effects::chain(t, rate) });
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
        self.effects = comp.tracks().iter().map(|t| t.effects().to_vec()).collect();
        self.send(Msg::SetMaster(comp.master()));
        self.send(Msg::SetPlayback(Box::new(Playback::compile(comp, rate))));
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
        self.levels.iter().chain([&self.master_level.0, &self.master_level.1]).any(|l| *l > 0.001)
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
