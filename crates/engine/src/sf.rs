//! SoundFont instrument and the graph builder.

use crate::engine::{Graph, TrackNode};
use crate::processor::{Processor, TimedEvent};
use anyhow::{Context, Result, anyhow};
use cc_score::{Composition, Instrument};
use rustysynth::{SoundFont, Synthesizer, SynthesizerSettings};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One SoundFont preset played by its own synthesizer.
pub struct SfSynth {
    synth: Synthesizer,
    channel: i32,
}

impl SfSynth {
    pub fn new(font: &Arc<SoundFont>, bank: u8, program: u8, sample_rate: u32) -> Result<SfSynth> {
        let mut settings = SynthesizerSettings::new(sample_rate as i32);
        settings.maximum_polyphony = 64;
        // The synthesizer's own reverb and chorus would colour every track (MIDI's
        // default reverb send is 40 of 127). Effects belong to the mixer strip instead.
        settings.enable_reverb_and_chorus = false;
        let mut synth = Synthesizer::new(font, &settings).map_err(|e| anyhow!("{e:?}"))?;
        // Channel 9 is the percussion channel; its bank is fixed at 128.
        let channel = if bank >= 128 { 9 } else { 0 };
        if channel == 0 {
            synth.process_midi_message(0, 0xB0, 0x00, bank as i32);
        }
        synth.process_midi_message(channel, 0xC0, program.min(127) as i32, 0);
        Ok(SfSynth { synth, channel })
    }
}

impl Processor for SfSynth {
    fn process(&mut self, events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        let len = left.len().min(right.len());
        let mut at = 0;
        for e in events {
            let frame = (e.frame as usize).min(len);
            if frame > at {
                self.synth.render(&mut left[at..frame], &mut right[at..frame]);
                at = frame;
            }
            let [status, d1, d2] = e.msg;
            self.synth.process_midi_message(self.channel, (status & 0xF0) as i32, d1 as i32, d2 as i32);
        }
        if len > at {
            self.synth.render(&mut left[at..len], &mut right[at..len]);
        }
    }

    fn reset(&mut self) {
        self.synth.note_off_all(false);
    }
}

/// Where to look for a SoundFont when none is given: `$CC_SOUNDFONT`, then the usual
/// system folders.
pub fn find_default_soundfont() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CC_SOUNDFONT").map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    let mut dirs = vec![
        PathBuf::from("/run/current-system/sw/share/soundfonts"),
        PathBuf::from("/usr/share/soundfonts"),
        PathBuf::from("/usr/share/sounds/sf2"),
    ];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.insert(0, home.join(".nix-profile/share/soundfonts"));
        dirs.insert(0, home.join(".local/share/soundfonts"));
    }
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut fonts: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("sf2")))
            .collect();
        fonts.sort();
        if let Some(first) = fonts.into_iter().next() {
            return Some(first);
        }
    }
    None
}

/// Loaded SoundFonts, shared between tracks.
#[derive(Default)]
pub struct FontCache {
    pub default: Option<PathBuf>,
    loaded: HashMap<PathBuf, Arc<SoundFont>>,
}

impl FontCache {
    pub fn new(default: Option<PathBuf>) -> FontCache {
        FontCache { default, loaded: HashMap::new() }
    }

    pub fn get(&mut self, path: &Path) -> Result<Arc<SoundFont>> {
        if let Some(font) = self.loaded.get(path) {
            return Ok(font.clone());
        }
        let font = crate::sf_load::load(path)?;
        self.loaded.insert(path.to_path_buf(), font.clone());
        Ok(font)
    }

    fn instrument(&mut self, inst: &Instrument, sample_rate: u32) -> Result<Option<Box<dyn Processor>>> {
        match inst {
            Instrument::None => Ok(None),
            Instrument::SoundFont { path, bank, program } => {
                let path = path
                    .clone()
                    .or_else(|| self.default.clone())
                    .context("no SoundFont: pass one with --sf2 or set CC_SOUNDFONT")?;
                let font = self.get(&path)?;
                Ok(Some(Box::new(SfSynth::new(&font, *bank, *program, sample_rate)?)))
            }
        }
    }
}

/// Build the mixer graph for a snapshot. A track whose instrument cannot be built
/// stays silent and is reported in the returned warnings.
pub fn build_graph(comp: &Composition, sample_rate: u32, fonts: &mut FontCache) -> (Graph, Vec<String>) {
    let mut warnings = Vec::new();
    let any_solo = comp.tracks().iter().any(|t| t.solo);
    let nodes = comp
        .tracks()
        .iter()
        .map(|t| {
            let instrument = fonts.instrument(&t.instrument, sample_rate).unwrap_or_else(|e| {
                warnings.push(format!("{}: {e:#}", t.name));
                None
            });
            let mut node = TrackNode::new(instrument, t.gain, t.pan, t.mute || (any_solo && !t.solo));
            node.effects = crate::effects::chain(t, sample_rate);
            node
        })
        .collect();
    (Graph::new(nodes), warnings)
}
