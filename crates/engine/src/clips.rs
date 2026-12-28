//! Recorded sound: the samples of audio files, and the pool that holds them.

use std::collections::HashMap;
use std::sync::Arc;

/// The samples of one audio file or take. Mono sound has the same samples on both sides.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioData {
    pub sample_rate: u32,
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}

impl AudioData {
    /// From interleaved samples. One channel goes to both sides; of more than two,
    /// the first two are kept.
    pub fn from_interleaved(samples: &[f32], channels: usize, sample_rate: u32) -> AudioData {
        let channels = channels.max(1);
        let left: Vec<f32> = samples.chunks_exact(channels).map(|f| f[0]).collect();
        let right = if channels == 1 { left.clone() } else { samples.chunks_exact(channels).map(|f| f[1]).collect() };
        AudioData { sample_rate, left, right }
    }

    pub fn frames(&self) -> usize {
        self.left.len().min(self.right.len())
    }

    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / self.sample_rate.max(1) as f64
    }

    pub fn is_mono(&self) -> bool {
        self.left == self.right
    }

    /// The same sound at another sample rate, by cubic interpolation.
    pub fn resampled(&self, sample_rate: u32) -> AudioData {
        if sample_rate == self.sample_rate || self.sample_rate == 0 {
            return AudioData { sample_rate, ..self.clone() };
        }
        let step = self.sample_rate as f64 / sample_rate as f64;
        let frames = (self.frames() as f64 / step).round() as usize;
        let run = |src: &[f32]| -> Vec<f32> {
            let at = |i: isize| src[i.clamp(0, src.len() as isize - 1) as usize];
            (0..frames)
                .map(|j| {
                    let pos = j as f64 * step;
                    let i = pos.floor() as isize;
                    let t = (pos - i as f64) as f32;
                    let (a, b, c, d) = (at(i - 1), at(i), at(i + 1), at(i + 2));
                    // Catmull-Rom spline through the four samples around the position.
                    b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)))
                })
                .collect()
        };
        if self.frames() == 0 {
            return AudioData { sample_rate, left: Vec::new(), right: Vec::new() };
        }
        let left = run(&self.left[..self.frames()]);
        let right = if self.is_mono() { left.clone() } else { run(&self.right[..self.frames()]) };
        AudioData { sample_rate, left, right }
    }
}

/// The audio files of a project in memory, by file name, and converted to the sample
/// rates they are played at.
#[derive(Default)]
pub struct AudioPool {
    files: HashMap<String, Arc<AudioData>>,
    converted: HashMap<(String, u32), Arc<AudioData>>,
}

impl AudioPool {
    pub fn new() -> AudioPool {
        AudioPool::default()
    }

    pub fn contains(&self, file: &str) -> bool {
        self.files.contains_key(file)
    }

    pub fn insert(&mut self, file: impl Into<String>, data: AudioData) {
        let file = file.into();
        self.converted.retain(|(name, _), _| *name != file);
        self.files.insert(file, Arc::new(data));
    }

    /// A file as it was recorded or imported.
    pub fn get(&self, file: &str) -> Option<&Arc<AudioData>> {
        self.files.get(file)
    }

    /// A file at the given sample rate.
    pub fn at_rate(&mut self, file: &str, sample_rate: u32) -> Option<Arc<AudioData>> {
        let data = self.files.get(file)?;
        if data.sample_rate == sample_rate {
            return Some(data.clone());
        }
        let key = (file.to_string(), sample_rate);
        Some(self.converted.entry(key).or_insert_with(|| Arc::new(data.resampled(sample_rate))).clone())
    }

    /// A name no file in the pool has: `stem.wav`, or `stem-2.wav` and so on.
    pub fn free_name(&self, stem: &str) -> String {
        let stem: String = stem.chars().map(|c| if c.is_alphanumeric() || "-_ .".contains(c) { c } else { '_' }).collect();
        let stem = stem.trim_matches(|c| c == ' ' || c == '.');
        let stem = if stem.is_empty() { "audio" } else { stem };
        (1..)
            .map(|n| if n == 1 { format!("{stem}.wav") } else { format!("{stem}-{n}.wav") })
            .find(|name| !self.contains(name))
            .expect("some name is free")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_length_and_shape() {
        let sine: Vec<f32> = (0..44100).map(|i| (i as f32 * std::f32::consts::TAU * 440.0 / 44100.0).sin()).collect();
        let data = AudioData::from_interleaved(&sine, 1, 44100);
        let up = data.resampled(48000);
        assert_eq!(up.frames(), 48000);
        assert!(up.is_mono());
        for (j, s) in up.left.iter().enumerate().skip(4).take(40000) {
            let want = (j as f32 * std::f32::consts::TAU * 440.0 / 48000.0).sin();
            assert!((s - want).abs() < 2e-3, "{j}: {s} vs {want}");
        }
    }

    #[test]
    fn names_are_unique_and_tame() {
        let mut pool = AudioPool::new();
        assert_eq!(pool.free_name("take"), "take.wav");
        pool.insert("take.wav", AudioData::default());
        assert_eq!(pool.free_name("take"), "take-2.wav");
        assert_eq!(pool.free_name("../a/b"), "_a_b.wav");
    }
}
