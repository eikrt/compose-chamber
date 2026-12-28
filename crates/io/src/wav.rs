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
