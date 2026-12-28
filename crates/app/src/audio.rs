//! Keeps the audio engine in step with the document.

use cc_engine::live::{self, AudioOutput};
use cc_engine::{FontCache, Msg, Playback, build_graph, frame_to_tick, take_peak, tick_to_frame};
use cc_score::{Composition, Id, Instrument, Tick};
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
    meters: Arc<[AtomicU32]>,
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
            let any_solo = comp.tracks().iter().any(|t| t.solo);
            for (i, t) in comp.tracks().iter().enumerate() {
                let mute = t.mute || (any_solo && !t.solo);
                self.send(Msg::SetMix { track: i, gain: t.gain, pan: t.pan, mute });
            }
        }
        self.send(Msg::SetPlayback(Box::new(Playback::compile(comp, rate))));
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

    /// Peak level of a track since the last call.
    pub fn track_peak(&self, track: usize) -> f32 {
        self.meters.get(track).map_or(0.0, take_peak)
    }

    pub fn master_peak(&self) -> (f32, f32) {
        match &self.out {
            Some(o) => (take_peak(&o.controller.shared.peak[0]), take_peak(&o.controller.shared.peak[1])),
            None => (0.0, 0.0),
        }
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
