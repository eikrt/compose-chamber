//! Recorded and imported sound: the `audio` folder of a project, and the waveforms
//! the track view draws.

use anyhow::{Context, Result};
use cc_engine::{AudioData, AudioPool};
use cc_io::project::AUDIO_DIR;
use cc_io::wav::{self, WavFormat};
use cc_score::Composition;
use std::collections::HashMap;
use std::path::Path;

/// Read the audio files a piece uses from its project directory into the pool.
/// Returns a line for each that could not be read.
pub fn load_all(comp: &Composition, dir: &Path, pool: &mut AudioPool) -> Vec<String> {
    let mut problems = Vec::new();
    for file in comp.audio_files() {
        if pool.contains(file) {
            continue;
        }
        // A name is a file in the audio folder and nothing else.
        if Path::new(file).file_name().and_then(|n| n.to_str()) != Some(file) {
            problems.push(format!("{file}: not a file name"));
            continue;
        }
        match wav::read(&dir.join(AUDIO_DIR).join(file)) {
            Ok(w) => pool.insert(file, AudioData::from_interleaved(&w.samples, w.channels as usize, w.sample_rate)),
            Err(e) => problems.push(format!("{e:#}")),
        }
    }
    problems
}

/// Write one file of the pool into a project's audio folder.
pub fn write(dir: &Path, file: &str, data: &AudioData) -> Result<()> {
    let folder = dir.join(AUDIO_DIR);
    std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    let path = folder.join(file);
    if data.is_mono() {
        wav::write(&path, &data.left, 1, data.sample_rate, WavFormat::Float32)
    } else {
        let samples: Vec<f32> = data.left.iter().zip(&data.right).flat_map(|(l, r)| [*l, *r]).collect();
        wav::write(&path, &samples, 2, data.sample_rate, WavFormat::Float32)
    }
}

/// Write the audio files a piece uses into its project directory, those that are
/// not there yet.
pub fn save_all(comp: &Composition, dir: &Path, pool: &AudioPool) -> Result<()> {
    for file in comp.audio_files() {
        if dir.join(AUDIO_DIR).join(file).exists() {
            continue;
        }
        if let Some(data) = pool.get(file) {
            write(dir, file, data)?;
        }
    }
    Ok(())
}

/// Read a WAV file into the pool under a name of its own. Returns the name.
pub fn import(path: &Path, pool: &mut AudioPool) -> Result<String> {
    let w = wav::read(path)?;
    let data = AudioData::from_interleaved(&w.samples, w.channels as usize, w.sample_rate);
    anyhow::ensure!(data.frames() > 0, "{} is empty", path.display());
    let stem = path.file_stem().map_or("audio".into(), |s| s.to_string_lossy().to_string());
    let name = pool.free_name(&stem);
    pool.insert(&name, data);
    Ok(name)
}

/// The outline of a sound: its loudest sample in each short stretch.
pub struct Wave {
    /// Stretches per second.
    pub rate: f64,
    pub peaks: Vec<f32>,
}

const STRETCH: usize = 256;

impl Wave {
    pub fn of(data: &AudioData) -> Wave {
        let frames = data.frames();
        let peaks = (0..frames.div_ceil(STRETCH))
            .map(|i| {
                let range = i * STRETCH..((i + 1) * STRETCH).min(frames);
                data.left[range.clone()].iter().chain(&data.right[range]).fold(0.0f32, |m, s| m.max(s.abs()))
            })
            .collect();
        Wave { rate: data.sample_rate.max(1) as f64 / STRETCH as f64, peaks }
    }

    pub fn seconds(&self) -> f64 {
        self.peaks.len() as f64 / self.rate
    }

    /// Loudest sample between two times in seconds; `None` outside the sound.
    pub fn peak(&self, from: f64, to: f64) -> Option<f32> {
        if to <= 0.0 || from >= self.seconds() {
            return None;
        }
        let a = ((from.max(0.0) * self.rate) as usize).min(self.peaks.len().saturating_sub(1));
        let b = ((to * self.rate).ceil() as usize).clamp(a + 1, self.peaks.len().max(a + 1));
        Some(self.peaks.get(a..b.min(self.peaks.len()))?.iter().fold(0.0f32, |m, p| m.max(*p)))
    }
}

/// Waveforms of the files in the pool, by file name.
#[derive(Default)]
pub struct Waves {
    waves: HashMap<String, Wave>,
}

impl Waves {
    pub fn get(&self, file: &str) -> Option<&Wave> {
        self.waves.get(file)
    }

    /// Make the waveforms the piece needs and does not have yet.
    pub fn sync(&mut self, comp: &Composition, pool: &AudioPool) {
        for file in comp.audio_files() {
            if !self.waves.contains_key(file) {
                if let Some(data) = pool.get(file) {
                    self.waves.insert(file.to_string(), Wave::of(data));
                }
            }
        }
    }

    pub fn clear(&mut self) {
        self.waves.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_folder_round_trip() {
        let dir = std::env::temp_dir().join(format!("cc-clips-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("in.wav");
        let samples: Vec<f32> = (0..2000).map(|i| ((i % 100) as f32 / 50.0 - 1.0) * 0.5).collect();
        wav::write(&source, &samples, 2, 44100, WavFormat::Pcm16).unwrap();

        let mut pool = AudioPool::new();
        let name = import(&source, &mut pool).unwrap();
        assert_eq!(name, "in.wav");
        assert_eq!(import(&source, &mut pool).unwrap(), "in-2.wav");
        let data = pool.get(&name).unwrap().clone();
        assert_eq!((data.frames(), data.sample_rate, data.is_mono()), (1000, 44100, false));

        use cc_score::{AudioClip, Command, Instrument, Segment, Track};
        let seg = Segment::new("in", 0, 960).with_audio(AudioClip::new(&name));
        let comp = Command::AddTrack { track: Track::new("a", Instrument::Audio).with_segment(seg), index: None }
            .apply(&Composition::default())
            .unwrap();
        let project = dir.join("project");
        save_all(&comp, &project, &pool).unwrap();
        let mut fresh = AudioPool::new();
        assert!(load_all(&comp, &project, &mut fresh).is_empty());
        assert_eq!(fresh.get(&name).unwrap().left, data.left);
        assert_eq!(load_all(&comp, &dir.join("elsewhere"), &mut AudioPool::new()).len(), 1);

        let wave = Wave::of(&data);
        assert_eq!(wave.peaks.len(), 4);
        assert!(wave.peak(0.0, 0.001).unwrap() > 0.4);
        assert!(wave.peak(1.0, 2.0).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
