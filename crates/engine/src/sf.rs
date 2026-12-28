//! SoundFont instrument and the graph builder.

use crate::engine::{Graph, TrackNode};
use crate::processor::{PluginSource, Processor, TimedEvent};
use anyhow::{Context, Result, anyhow};
use cc_score::{Composition, Instrument, Track, Tuned};
use rustysynth::{SoundFont, Synthesizer, SynthesizerSettings};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One SoundFont preset played by its own synthesizer.
pub struct SfSynth {
    synth: Synthesizer,
    channel: i32,
    /// Synthesizers for sounds played away from their own pitch, one per tuning.
    tuned: Vec<Synthesizer>,
    /// By key: the tuned synthesizer that plays it, and the key it plays there.
    routes: [Option<(u8, u8)>; 128],
    scratch: [Vec<f32>; 2],
}

/// Sample rates a synthesizer can run at.
const RATES: std::ops::RangeInclusive<f64> = 16000.0..=192000.0;

fn synthesizer(font: &Arc<SoundFont>, bank: u8, program: u8, sample_rate: u32) -> Result<(Synthesizer, i32)> {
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
    Ok((synth, channel))
}

impl SfSynth {
    pub fn new(font: &Arc<SoundFont>, bank: u8, program: u8, sample_rate: u32) -> Result<SfSynth> {
        SfSynth::with_tuned(font, bank, program, &[], sample_rate)
    }

    /// A preset on which some keys play another key's sound at a pitch of their own.
    ///
    /// A tuned sound comes from a synthesizer running at another sample rate, so it
    /// plays faster or slower, as a retuned drum does. That works whatever the
    /// SoundFont says about how a sample follows its key. Past the rates a
    /// synthesizer can run at, the rest of the way is the channel's own tuning.
    pub fn with_tuned(font: &Arc<SoundFont>, bank: u8, program: u8, tuned: &[Tuned], sample_rate: u32) -> Result<SfSynth> {
        let (synth, channel) = synthesizer(font, bank, program, sample_rate)?;
        let mut out = SfSynth { synth, channel, tuned: Vec::new(), routes: [None; 128], scratch: [vec![0.0; 8192], vec![0.0; 8192]] };
        let mut tunings: Vec<i8> = Vec::new();
        for t in tuned.iter().filter(|t| t.key < 128 && t.sound < 128) {
            let index = match tunings.iter().position(|tune| *tune == t.tune) {
                Some(index) => index,
                None => {
                    let rate = sample_rate as f64;
                    let up = (12.0 * (rate / RATES.start()).log2()).floor() as i32;
                    let down = (12.0 * (RATES.end() / rate).log2()).floor() as i32;
                    let by_rate = (t.tune as i32).clamp(-down, up);
                    let rate = (rate / 2f64.powf(by_rate as f64 / 12.0)).round().clamp(*RATES.start(), *RATES.end());
                    let (mut synth, _) = synthesizer(font, bank, program, rate as u32)?;
                    let rest = t.tune as i32 - by_rate;
                    if rest != 0 {
                        // Coarse tuning, then no parameter chosen, so that a data
                        // entry controller played later does not retune it.
                        for (controller, value) in [(101, 0), (100, 2), (6, (64 + rest).clamp(0, 127)), (101, 127), (100, 127)] {
                            synth.process_midi_message(channel, 0xB0, controller, value);
                        }
                    }
                    out.tuned.push(synth);
                    tunings.push(t.tune);
                    tunings.len() - 1
                }
            };
            out.routes[t.key as usize] = Some((index as u8, t.sound));
        }
        Ok(out)
    }

    fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.synth.render(left, right);
        let [l, r] = &mut self.scratch;
        for synth in &mut self.tuned {
            // In pieces no longer than the scratch space, which is never grown here.
            let mut at = 0;
            while at < left.len() {
                let n = (left.len() - at).min(l.len());
                synth.render(&mut l[..n], &mut r[..n]);
                for i in 0..n {
                    left[at + i] += l[i];
                    right[at + i] += r[i];
                }
                at += n;
            }
        }
    }
}

impl Processor for SfSynth {
    fn process(&mut self, events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        let len = left.len().min(right.len());
        let mut at = 0;
        for e in events {
            let frame = (e.frame as usize).min(len);
            if frame > at {
                self.render(&mut left[at..frame], &mut right[at..frame]);
                at = frame;
            }
            let [status, d1, d2] = e.msg;
            let command = (status & 0xF0) as i32;
            if matches!(command, 0x80 | 0x90 | 0xA0) {
                match self.routes[(d1 & 127) as usize] {
                    Some((index, sound)) => self.tuned[index as usize].process_midi_message(self.channel, command, sound as i32, d2 as i32),
                    None => self.synth.process_midi_message(self.channel, command, d1 as i32, d2 as i32),
                }
            } else {
                // Controllers and bends are for the whole instrument.
                for synth in std::iter::once(&mut self.synth).chain(&mut self.tuned) {
                    synth.process_midi_message(self.channel, command, d1 as i32, d2 as i32);
                }
            }
        }
        if len > at {
            self.render(&mut left[at..len], &mut right[at..len]);
        }
    }

    fn reset(&mut self) {
        for synth in std::iter::once(&mut self.synth).chain(&mut self.tuned) {
            synth.note_off_all(false);
        }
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

    fn instrument(&mut self, track: &Track, sample_rate: u32, plugins: &mut dyn PluginSource) -> Result<Option<Box<dyn Processor>>> {
        let tuned = track.tuned();
        match &track.instrument {
            Instrument::None | Instrument::Audio => Ok(None),
            Instrument::Plugin(plugin) => plugins.plugin(track.id, plugin, sample_rate).map(Some),
            Instrument::SoundFont { path, bank, program } => {
                let path = path
                    .clone()
                    .or_else(|| self.default.clone())
                    .context("no SoundFont: pass one with --sf2 or set CC_SOUNDFONT")?;
                let font = self.get(&path)?;
                Ok(Some(Box::new(SfSynth::with_tuned(&font, *bank, *program, tuned, sample_rate)?)))
            }
        }
    }
}

/// Build the mixer graph for a snapshot. A track whose instrument cannot be built
/// stays silent and is reported in the returned warnings.
pub fn build_graph(comp: &Composition, sample_rate: u32, fonts: &mut FontCache, plugins: &mut dyn PluginSource) -> (Graph, Vec<String>) {
    let mut warnings = Vec::new();
    let any_solo = comp.tracks().iter().any(|t| t.solo);
    let nodes = comp
        .tracks()
        .iter()
        .map(|t| {
            let instrument = fonts.instrument(t, sample_rate, plugins).unwrap_or_else(|e| {
                warnings.push(format!("{}: {e:#}", t.name));
                None
            });
            let mut node = TrackNode::new(instrument, t.gain, t.pan, t.mute || (any_solo && !t.solo));
            node.effects = crate::effects::chain(t, sample_rate, plugins, &mut warnings);
            node
        })
        .collect();
    (Graph::new(nodes), warnings)
}
