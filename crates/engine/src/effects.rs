//! The built-in effects of a mixer strip: EQ, compressor, delay, reverb, and speed up
//! and slow down.
//!
//! Settings and their order come from [`cc_score::EffectKind::params`]. All memory is
//! taken when an effect is built; processing and changing settings never allocate.

use crate::engine::Slot;
use crate::processor::{PluginSource, Processor, TimedEvent};
use anyhow::{Context, Result};
use cc_score::{Effect, EffectKind, Track};
use std::f32::consts::TAU;

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Build the processor for an effect at its saved settings.
pub fn build(effect: &Effect, sample_rate: u32, plugins: &mut dyn PluginSource) -> Result<Box<dyn Processor>> {
    let rate = sample_rate.max(1) as f32;
    let mut processor: Box<dyn Processor> = match effect.kind {
        EffectKind::Plugin => {
            let plugin = effect.plugin.as_ref().context("effect names no plugin")?;
            return plugins.plugin(effect.id, plugin, sample_rate);
        }
        EffectKind::Eq => Box::new(Eq::new(rate)),
        EffectKind::Compressor => Box::new(Compressor::new(rate)),
        EffectKind::Delay => Box::new(Delay::new(rate)),
        EffectKind::Reverb => Box::new(Reverb::new(rate)),
        EffectKind::SpeedUp => Box::new(Varispeed::new(rate, 1.25)),
        EffectKind::SlowDown => Box::new(Varispeed::new(rate, 0.8)),
    };
    for (index, spec) in effect.kind.params().iter().enumerate() {
        processor.set_param(index, effect.params.get(index).copied().unwrap_or(spec.default));
    }
    Ok(processor)
}

/// Stands in for an effect that could not be built: the sound passes untouched.
struct Through;

impl Processor for Through {
    fn process(&mut self, _events: &[TimedEvent], _left: &mut [f32], _right: &mut [f32]) {}

    fn reset(&mut self) {}
}

/// The effect chain of a track. An effect that cannot be built lets the sound
/// through and is reported in `warnings`, so the chain keeps its positions.
pub fn chain(track: &Track, sample_rate: u32, plugins: &mut dyn PluginSource, warnings: &mut Vec<String>) -> Vec<Slot> {
    track
        .effects()
        .iter()
        .map(|e| {
            let processor = build(e, sample_rate, plugins).unwrap_or_else(|err| {
                warnings.push(format!("{}: {}: {err:#}", track.name, e.name()));
                Box::new(Through)
            });
            Slot { processor, bypass: e.bypass }
        })
        .collect()
}

// ---- EQ ----

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    /// State per channel.
    z: [[f32; 2]; 2],
}

enum Shape {
    LowShelf,
    Peak,
    HighShelf,
}

impl Biquad {
    /// Audio EQ cookbook filters, shelves at slope 1 and peaks at Q 0.9.
    fn set(&mut self, shape: Shape, rate: f32, hz: f32, db: f32) {
        let a = 10f32.powf(db / 40.0);
        let w = TAU * (hz / rate).min(0.45);
        let (sin, cos) = w.sin_cos();
        let (b, a) = match shape {
            Shape::Peak => {
                let alpha = sin / (2.0 * 0.9);
                ([1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a], [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a])
            }
            Shape::LowShelf | Shape::HighShelf => {
                let k = 2.0 * a.sqrt() * sin / 2.0 * std::f32::consts::SQRT_2;
                // The high shelf is the low shelf with the cosine terms mirrored.
                let c = if matches!(shape, Shape::LowShelf) { cos } else { -cos };
                let sign = if matches!(shape, Shape::LowShelf) { 1.0 } else { -1.0 };
                (
                    [a * ((a + 1.0) - (a - 1.0) * c + k), sign * 2.0 * a * ((a - 1.0) - (a + 1.0) * c), a * ((a + 1.0) - (a - 1.0) * c - k)],
                    [(a + 1.0) + (a - 1.0) * c + k, sign * -2.0 * ((a - 1.0) + (a + 1.0) * c), (a + 1.0) + (a - 1.0) * c - k],
                )
            }
        };
        self.b = [b[0] / a[0], b[1] / a[0], b[2] / a[0]];
        self.a = [a[1] / a[0], a[2] / a[0]];
    }

    #[inline]
    fn run(&mut self, channel: usize, x: f32) -> f32 {
        let z = &mut self.z[channel];
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y + 1e-20;
        y
    }
}

struct Eq {
    rate: f32,
    /// Low gain, mid gain, mid frequency, high gain.
    params: [f32; 4],
    bands: [Biquad; 3],
}

impl Eq {
    fn new(rate: f32) -> Eq {
        let mut eq = Eq { rate, params: [0.0, 0.0, 1000.0, 0.0], bands: [Biquad::default(); 3] };
        eq.update();
        eq
    }

    fn update(&mut self) {
        let [low, mid, mid_hz, high] = self.params;
        self.bands[0].set(Shape::LowShelf, self.rate, 120.0, low);
        self.bands[1].set(Shape::Peak, self.rate, mid_hz, mid);
        self.bands[2].set(Shape::HighShelf, self.rate, 6000.0, high);
    }
}

impl Processor for Eq {
    fn process(&mut self, _events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        for band in &mut self.bands {
            for x in left.iter_mut() {
                *x = band.run(0, *x);
            }
            for x in right.iter_mut() {
                *x = band.run(1, *x);
            }
        }
    }

    fn reset(&mut self) {}

    fn param_count(&self) -> usize {
        self.params.len()
    }

    fn param(&self, index: usize) -> f32 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if let Some(p) = self.params.get_mut(index) {
            *p = value;
            self.update();
        }
    }
}

// ---- compressor ----

struct Compressor {
    rate: f32,
    /// Threshold dB, ratio, attack ms, release ms, makeup dB.
    params: [f32; 5],
    attack: f32,
    release: f32,
    level: f32,
}

impl Compressor {
    fn new(rate: f32) -> Compressor {
        let mut c = Compressor { rate, params: [-18.0, 4.0, 10.0, 120.0, 0.0], attack: 0.0, release: 0.0, level: 0.0 };
        c.update();
        c
    }

    fn update(&mut self) {
        let coefficient = |ms: f32| (-1.0 / (ms.max(0.01) * 0.001 * self.rate)).exp();
        self.attack = coefficient(self.params[2]);
        self.release = coefficient(self.params[3]);
    }
}

impl Processor for Compressor {
    fn process(&mut self, _events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        let [threshold, ratio, _, _, makeup] = self.params;
        let slope = 1.0 - 1.0 / ratio.max(1.0);
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            // One detector for both channels keeps the stereo image still.
            let peak = l.abs().max(r.abs());
            let k = if peak > self.level { self.attack } else { self.release };
            self.level = k * self.level + (1.0 - k) * peak + 1e-20;
            let over = 20.0 * (self.level + 1e-9).log10() - threshold;
            let gain = db_to_gain(makeup - over.max(0.0) * slope);
            *l *= gain;
            *r *= gain;
        }
    }

    fn reset(&mut self) {}

    fn param_count(&self) -> usize {
        self.params.len()
    }

    fn param(&self, index: usize) -> f32 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if let Some(p) = self.params.get_mut(index) {
            *p = value;
            self.update();
        }
    }
}

// ---- delay ----

struct Delay {
    rate: f32,
    /// Time ms, feedback, mix.
    params: [f32; 3],
    lines: [Vec<f32>; 2],
    at: usize,
}

impl Delay {
    fn new(rate: f32) -> Delay {
        // Room for the longest time the setting allows.
        let len = (rate * 2.0) as usize + 2;
        Delay { rate, params: [350.0, 0.35, 0.25], lines: [vec![0.0; len], vec![0.0; len]], at: 0 }
    }
}

impl Processor for Delay {
    fn process(&mut self, _events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        let [ms, feedback, mix] = self.params;
        let len = self.lines[0].len();
        let back = ((ms * 0.001 * self.rate) as usize).clamp(1, len - 1);
        for j in 0..left.len() {
            let from = (self.at + len - back) % len;
            for (line, x) in self.lines.iter_mut().zip([&mut left[j], &mut right[j]]) {
                let echo = line[from];
                line[self.at] = *x + echo * feedback + 1e-20;
                *x = *x * (1.0 - mix) + echo * mix;
            }
            self.at = (self.at + 1) % len;
        }
    }

    fn reset(&mut self) {}

    fn param_count(&self) -> usize {
        self.params.len()
    }

    fn param(&self, index: usize) -> f32 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if let Some(p) = self.params.get_mut(index) {
            *p = value;
        }
    }
}

// ---- reverb ----

/// Freeverb: eight damped comb filters in parallel, then four all-pass filters, per
/// channel. Lengths are for 44.1 kHz; the right channel's are a little longer.
const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
const SPREAD: usize = 23;

struct Line {
    buf: Vec<f32>,
    at: usize,
    /// Low-passed feedback of a comb.
    store: f32,
}

impl Line {
    fn new(len: usize) -> Line {
        Line { buf: vec![0.0; len.max(1)], at: 0, store: 0.0 }
    }

    #[inline]
    fn comb(&mut self, x: f32, feedback: f32, damp: f32) -> f32 {
        let y = self.buf[self.at];
        self.store = y * (1.0 - damp) + self.store * damp + 1e-20;
        self.buf[self.at] = x + self.store * feedback;
        self.at = (self.at + 1) % self.buf.len();
        y
    }

    #[inline]
    fn allpass(&mut self, x: f32) -> f32 {
        let delayed = self.buf[self.at];
        self.buf[self.at] = x + delayed * 0.5;
        self.at = (self.at + 1) % self.buf.len();
        delayed - x
    }
}

struct Reverb {
    /// Size, damping, mix.
    params: [f32; 3],
    combs: [Vec<Line>; 2],
    allpasses: [Vec<Line>; 2],
}

impl Reverb {
    fn new(rate: f32) -> Reverb {
        let scaled = |len: usize| (len as f32 * rate / 44100.0) as usize;
        let lines = |lengths: &[usize], extra: usize| lengths.iter().map(|&l| Line::new(scaled(l + extra))).collect::<Vec<_>>();
        Reverb {
            params: [0.6, 0.5, 0.25],
            combs: [lines(&COMBS, 0), lines(&COMBS, SPREAD)],
            allpasses: [lines(&ALLPASSES, 0), lines(&ALLPASSES, SPREAD)],
        }
    }
}

impl Processor for Reverb {
    fn process(&mut self, _events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        let [size, damping, mix] = self.params;
        let feedback = 0.7 + size * 0.28;
        let damp = damping * 0.4;
        for j in 0..left.len() {
            let input = (left[j] + right[j]) * 0.015;
            for (channel, x) in [&mut left[j], &mut right[j]].into_iter().enumerate() {
                let mut wet = 0.0;
                for comb in &mut self.combs[channel] {
                    wet += comb.comb(input, feedback, damp);
                }
                for allpass in &mut self.allpasses[channel] {
                    wet = allpass.allpass(wet);
                }
                *x = *x * (1.0 - mix) + wet * 3.0 * mix;
            }
        }
    }

    fn reset(&mut self) {}

    fn param_count(&self) -> usize {
        self.params.len()
    }

    fn param(&self, index: usize) -> f32 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if let Some(p) = self.params.get_mut(index) {
            *p = value;
        }
    }
}

// ---- speed up, slow down ----

/// How much sound each pass of a read head covers, in seconds.
const VARISPEED_WINDOW: f32 = 0.05;

/// The sound of a tape played faster or slower, without leaving the beat: two heads
/// read a short memory of the sound at the changed speed, half a window apart, and
/// each fades out as it reaches the end of its window while the other takes over.
/// The sound comes out about half a window late.
struct Varispeed {
    /// Speed, mix.
    params: [f32; 2],
    lines: [Vec<f32>; 2],
    at: usize,
    /// The window in frames.
    window: f32,
    /// Where the first head is in its window, 0 to 1.
    phase: f32,
}

impl Varispeed {
    fn new(rate: f32, speed: f32) -> Varispeed {
        let window = (rate * VARISPEED_WINDOW).max(8.0);
        let len = window as usize + 4;
        Varispeed { params: [speed, 1.0], lines: [vec![0.0; len], vec![0.0; len]], at: 0, window, phase: 0.0 }
    }
}

impl Processor for Varispeed {
    fn process(&mut self, _events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        let [speed, mix] = self.params;
        let len = self.lines[0].len();
        // At the speed it was played there is nothing to do, and reading it back late
        // would only add an echo. The memory still fills, ready for a change of speed.
        let through = (speed - 1.0).abs() < 1e-3;
        // A head reading faster than the sound arrives closes in on the newest sample.
        let step = (1.0 - speed) / self.window;
        for j in 0..left.len() {
            let heads = [self.phase, (self.phase + 0.5).fract()];
            for (line, x) in self.lines.iter_mut().zip([&mut left[j], &mut right[j]]) {
                line[self.at] = *x;
                if through {
                    continue;
                }
                let mut wet = 0.0;
                for head in heads {
                    let back = 1.0 + head * self.window;
                    let whole = back as usize;
                    let t = back - whole as f32;
                    let a = line[(self.at + len - whole) % len];
                    let b = line[(self.at + len - whole - 1) % len];
                    let fade = (std::f32::consts::PI * head).sin();
                    wet += (a + (b - a) * t) * fade * fade;
                }
                *x = *x * (1.0 - mix) + wet * mix;
            }
            self.at = (self.at + 1) % len;
            self.phase = (self.phase + step).rem_euclid(1.0);
        }
    }

    fn reset(&mut self) {}

    fn param_count(&self) -> usize {
        self.params.len()
    }

    fn param(&self, index: usize) -> f32 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if let Some(p) = self.params.get_mut(index) {
            *p = value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(kind: EffectKind, set: &[(usize, f32)], input: impl Fn(usize) -> f32, frames: usize) -> Vec<f32> {
        let mut effect = Effect::new(kind);
        for &(i, v) in set {
            effect.params[i] = v;
        }
        let mut p = build(&effect, 48000, &mut crate::NoPlugins).unwrap();
        let mut left: Vec<f32> = (0..frames).map(&input).collect();
        let mut right = left.clone();
        for (l, r) in left.chunks_mut(256).zip(right.chunks_mut(256)) {
            p.process(&[], l, r);
        }
        assert!(left.iter().all(|s| s.is_finite()));
        left
    }

    fn sine(hz: f32) -> impl Fn(usize) -> f32 {
        move |i| (TAU * hz * i as f32 / 48000.0).sin() * 0.5
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0f32, |m, s| m.max(s.abs()))
    }

    #[test]
    fn eq_is_flat_at_zero_and_boosts_its_band() {
        let flat = run(EffectKind::Eq, &[], sine(1000.0), 9600);
        assert!((peak(&flat[4800..]) - 0.5).abs() < 0.01);
        // +12 dB of bass lifts 60 Hz about fourfold and leaves 5 kHz alone.
        let low = run(EffectKind::Eq, &[(0, 12.0)], sine(60.0), 48000);
        assert!((peak(&low[24000..]) / 0.5 - 4.0).abs() < 0.6, "{}", peak(&low[24000..]));
        let high = run(EffectKind::Eq, &[(0, 12.0)], sine(5000.0), 9600);
        assert!((peak(&high[4800..]) - 0.5).abs() < 0.03);
        let treble = run(EffectKind::Eq, &[(3, -12.0)], sine(12000.0), 9600);
        assert!((peak(&treble[4800..]) / 0.5 - 0.25).abs() < 0.06, "{}", peak(&treble[4800..]));
    }

    #[test]
    fn compressor_turns_down_what_is_over_the_threshold() {
        // 0.5 is -6 dB; with the threshold at -18 dB and 4:1, 12 dB over becomes 3.
        let loud = run(EffectKind::Compressor, &[], sine(440.0), 48000);
        let expect = db_to_gain(-15.0);
        assert!((peak(&loud[24000..]) - expect).abs() < 0.03, "{}", peak(&loud[24000..]));
        let quiet = run(EffectKind::Compressor, &[], |i| sine(440.0)(i) * 0.1, 48000);
        assert!((peak(&quiet[24000..]) - 0.05).abs() < 0.002);
    }

    #[test]
    fn delay_repeats_after_its_time() {
        // A single click, 100 ms delay: echoes at 4800 and 9600 frames.
        let out = run(EffectKind::Delay, &[(0, 100.0), (1, 0.5), (2, 0.5)], |i| if i == 0 { 1.0 } else { 0.0 }, 12000);
        assert_eq!(out[0], 0.5);
        assert!((out[4800] - 0.5).abs() < 1e-6 && (out[9600] - 0.25).abs() < 1e-6);
        assert_eq!(peak(&out[1..4800]), 0.0);
    }

    #[test]
    fn reverb_rings_on_and_dies_away() {
        let out = run(EffectKind::Reverb, &[(2, 1.0)], |i| if i < 100 { 0.5 } else { 0.0 }, 5 * 48000);
        assert!(peak(&out[4800..24000]) > 0.01, "a tail after the sound stops");
        assert!(peak(&out[4 * 48000..]) < peak(&out[4800..24000]) * 0.1, "which decays");
        // Fully dry, it leaves the sound alone.
        let dry = run(EffectKind::Reverb, &[(2, 0.0)], sine(440.0), 4800);
        assert!((peak(&dry) - 0.5).abs() < 0.001);
    }

    /// The pitch of a steady tone, from how often it crosses zero going up.
    fn pitch(samples: &[f32]) -> f32 {
        let crossings = samples.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        crossings as f32 * 48000.0 / samples.len() as f32
    }

    #[test]
    fn speed_up_raises_the_pitch_and_slow_down_lowers_it() {
        let up = run(EffectKind::SpeedUp, &[(0, 1.5)], sine(440.0), 2 * 48000);
        assert!((pitch(&up[48000..]) / 660.0 - 1.0).abs() < 0.03, "{}", pitch(&up[48000..]));
        let down = run(EffectKind::SlowDown, &[(0, 0.5)], sine(440.0), 2 * 48000);
        assert!((pitch(&down[48000..]) / 220.0 - 1.0).abs() < 0.03, "{}", pitch(&down[48000..]));
        // About as loud as it went in.
        assert!(peak(&up[48000..]) > 0.3 && peak(&up[48000..]) < 0.75, "{}", peak(&up[48000..]));
        assert!(peak(&down[48000..]) > 0.3 && peak(&down[48000..]) < 0.75, "{}", peak(&down[48000..]));
    }

    #[test]
    fn at_the_same_speed_or_dry_the_sound_is_untouched() {
        let input: Vec<f32> = (0..4800).map(sine(440.0)).collect();
        assert_eq!(run(EffectKind::SpeedUp, &[(0, 1.0)], sine(440.0), 4800), input);
        let dry = run(EffectKind::SlowDown, &[(1, 0.0)], sine(440.0), 4800);
        assert!(dry.iter().zip(&input).all(|(a, b)| (a - b).abs() < 1e-6));
    }
}
