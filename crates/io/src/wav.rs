use anyhow::{Context, Result};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavFormat {
    Pcm16,
    Pcm24,
    Float32,
}

/// Write interleaved samples. Integer formats clip at full scale and are not dithered,
/// so the same input always gives the same file.
pub fn write(
    path: &Path,
    samples: &[f32],
    channels: u16,
    sample_rate: u32,
    format: WavFormat,
) -> Result<()> {
    let spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: match format {
            WavFormat::Pcm16 => 16,
            WavFormat::Pcm24 => 24,
            WavFormat::Float32 => 32,
        },
        sample_format: match format {
            WavFormat::Float32 => hound::SampleFormat::Float,
            _ => hound::SampleFormat::Int,
        },
    };
    let ctx = || format!("writing {}", path.display());
    let mut w = hound::WavWriter::create(path, spec).with_context(ctx)?;
    for &s in samples {
        match format {
            WavFormat::Pcm16 => w.write_sample((s.clamp(-1.0, 1.0) * 32767.0).round() as i16),
            WavFormat::Pcm24 => w.write_sample((s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32),
            WavFormat::Float32 => w.write_sample(s),
        }
        .with_context(ctx)?;
    }
    w.finalize().with_context(ctx)
}

/// Interleaved samples read from a WAV file.
pub struct Wav {
    pub samples: Vec<f32>,
    pub channels: u16,
    pub sample_rate: u32,
}

/// Read a WAV file of any PCM or float format as samples between -1 and 1.
pub fn read(path: &Path) -> Result<Wav> {
    let ctx = || format!("reading {}", path.display());
    let mut r = hound::WavReader::open(path).with_context(ctx)?;
    let spec = r.spec();
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().collect::<std::result::Result<_, _>>().with_context(ctx)?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32;
            r.samples::<i32>().map(|s| s.map(|s| s as f32 * scale)).collect::<std::result::Result<_, _>>().with_context(ctx)?
        }
    };
    anyhow::ensure!(spec.channels > 0 && spec.sample_rate > 0, "{}: not a usable WAV file", path.display());
    Ok(Wav { samples, channels: spec.channels, sample_rate: spec.sample_rate })
}
