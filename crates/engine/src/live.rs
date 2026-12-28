//! Live output through cpal.

use crate::clips::AudioData;
use crate::engine::{Engine, Garbage, Msg, Shared};
use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// The control side of a running engine.
pub struct Controller {
    tx: Producer<Msg>,
    garbage: Consumer<Garbage>,
    pub shared: Arc<Shared>,
    pub sample_rate: u32,
}

impl Controller {
    /// Queue a request for the audio thread. Returns false if the queue is full.
    pub fn send(&mut self, msg: Msg) -> bool {
        self.collect_garbage();
        self.tx.push(msg).is_ok()
    }

    /// Free what the audio thread has handed back. Call regularly (each GUI frame).
    pub fn collect_garbage(&mut self) {
        while self.garbage.pop().is_ok() {}
    }
}

/// Create an engine and the controller for it, without an audio device.
pub fn engine_pair(sample_rate: u32) -> (Engine, Controller) {
    let (tx, rx) = RingBuffer::new(1024);
    let (garbage_tx, garbage_rx) = RingBuffer::new(1024);
    let engine = Engine::with_queues(sample_rate, rx, garbage_tx);
    let shared = engine.shared();
    (engine, Controller { tx, garbage: garbage_rx, shared, sample_rate })
}

/// A running output stream. Dropping it stops the audio.
pub struct AudioOutput {
    _stream: cpal::Stream,
    pub controller: Controller,
    pub device_name: String,
}

fn run(engine: &mut Engine, out: &mut [f32], channels: usize) {
    #[cfg(debug_assertions)]
    assert_no_alloc::assert_no_alloc(|| engine.process(out, channels));
    #[cfg(not(debug_assertions))]
    engine.process(out, channels);
    for s in out.iter_mut() {
        *s = s.clamp(-1.0, 1.0);
    }
}

/// Open the default output device and start the engine on it.
pub fn start() -> Result<AudioOutput> {
    let host = cpal::default_host();
    let device = host.default_output_device().context("no audio output device")?;
    let supported = device.default_output_config().context("no default output config")?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels as usize;
    let (mut engine, controller) = engine_pair(config.sample_rate);
    let device_name = device.to_string();
    let err = |e| eprintln!("audio error: {e}");
    // Integer formats render into a float buffer sized up front for any plausible
    // device block, so the callback itself never allocates.
    let mut buf = vec![0.0f32; 1 << 16];
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_output_stream(
            config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| run(&mut engine, data, channels),
            err,
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_output_stream(
            config,
            move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                for chunk in data.chunks_mut(buf.len() / channels * channels) {
                    let f = &mut buf[..chunk.len()];
                    run(&mut engine, f, channels);
                    for (d, s) in chunk.iter_mut().zip(f.iter()) {
                        *d = (s * i16::MAX as f32) as i16;
                    }
                }
            },
            err,
            None,
        )?,
        cpal::SampleFormat::I32 => device.build_output_stream(
            config,
            move |data: &mut [i32], _: &cpal::OutputCallbackInfo| {
                for chunk in data.chunks_mut(buf.len() / channels * channels) {
                    let f = &mut buf[..chunk.len()];
                    run(&mut engine, f, channels);
                    for (d, s) in chunk.iter_mut().zip(f.iter()) {
                        *d = (*s as f64 * i32::MAX as f64) as i32;
                    }
                }
            },
            err,
            None,
        )?,
        f => bail!("unsupported sample format {f:?}"),
    };
    stream.play()?;
    Ok(AudioOutput { _stream: stream, controller, device_name })
}

/// What the input callback shares with the rest of the program.
struct InputState {
    /// Keep what comes in while the engine plays.
    armed: AtomicBool,
    /// Engine frame at which the take began, `u64::MAX` before it has.
    start: AtomicU64,
    /// Samples were lost because nobody took them in time.
    overrun: AtomicBool,
    /// Input peak since last read, as `f32` bits.
    peak: AtomicU32,
}

/// A take as it came from the input.
pub struct Take {
    /// Engine frame (at the output's sample rate) at which it starts.
    pub start: u64,
    pub audio: AudioData,
    /// Some of the sound is missing.
    pub overrun: bool,
}

/// A running input stream. While armed it keeps what it hears whenever the engine
/// is playing. Dropping it closes the device.
pub struct AudioInput {
    _stream: cpal::Stream,
    rx: Consumer<f32>,
    state: Arc<InputState>,
    /// Channels kept per frame: one or two.
    channels: usize,
    samples: Vec<f32>,
    pub sample_rate: u32,
    pub device_name: String,
}

impl AudioInput {
    /// Start keeping the input from the moment the engine plays.
    pub fn arm(&mut self) {
        while self.rx.pop().is_ok() {}
        self.samples.clear();
        self.state.start.store(u64::MAX, Ordering::Relaxed);
        self.state.overrun.store(false, Ordering::Relaxed);
        self.state.armed.store(true, Ordering::Release);
    }

    pub fn is_armed(&self) -> bool {
        self.state.armed.load(Ordering::Relaxed)
    }

    /// Whether anything has been kept since arming.
    pub fn has_started(&self) -> bool {
        self.state.start.load(Ordering::Relaxed) != u64::MAX
    }

    /// Take in what the callback has queued. Call regularly (each GUI frame) while armed.
    pub fn poll(&mut self) {
        while let Ok(s) = self.rx.pop() {
            self.samples.push(s);
        }
    }

    /// Seconds kept so far.
    pub fn seconds(&self) -> f64 {
        (self.samples.len() / self.channels) as f64 / self.sample_rate as f64
    }

    /// Loudest input sample since the last call.
    pub fn take_peak(&self) -> f32 {
        crate::engine::take_peak(&self.state.peak)
    }

    /// Stop keeping the input and hand over the take, if there is one.
    pub fn finish(&mut self) -> Option<Take> {
        self.state.armed.store(false, Ordering::Release);
        // Let a callback that is under way put in its last samples.
        std::thread::sleep(std::time::Duration::from_millis(30));
        self.poll();
        let start = self.state.start.load(Ordering::Relaxed);
        let samples = std::mem::take(&mut self.samples);
        if start == u64::MAX || samples.len() < self.channels {
            return None;
        }
        Some(Take {
            start,
            audio: AudioData::from_interleaved(&samples, self.channels, self.sample_rate),
            overrun: self.state.overrun.load(Ordering::Relaxed),
        })
    }
}

/// Feeds the queue from the device's callback.
struct Capture {
    tx: Producer<f32>,
    state: Arc<InputState>,
    shared: Arc<Shared>,
    device_channels: usize,
    keep: usize,
}

impl Capture {
    fn run<T: Copy>(&mut self, data: &[T], to_f32: impl Fn(T) -> f32) {
        let mut peak = 0.0f32;
        let keeping = self.state.armed.load(Ordering::Acquire) && self.shared.playing.load(Ordering::Relaxed);
        if keeping && self.state.start.load(Ordering::Relaxed) == u64::MAX {
            self.state.start.store(self.shared.position.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        for frame in data.chunks_exact(self.device_channels) {
            for s in &frame[..self.keep] {
                let s = to_f32(*s);
                peak = peak.max(s.abs());
                if keeping && self.tx.push(s).is_err() {
                    self.state.overrun.store(true, Ordering::Relaxed);
                }
            }
        }
        if peak > f32::from_bits(self.state.peak.load(Ordering::Relaxed)) {
            self.state.peak.store(peak.to_bits(), Ordering::Relaxed);
        }
    }
}

/// Open the default input device. `shared` is the state of the engine whose playing
/// the takes follow.
pub fn start_input(shared: Arc<Shared>) -> Result<AudioInput> {
    let host = cpal::default_host();
    let device = host.default_input_device().context("no audio input device")?;
    let supported = device.default_input_config().context("no default input config")?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let device_channels = (config.channels as usize).max(1);
    let keep = device_channels.min(2);
    let sample_rate = config.sample_rate;
    // Room for some seconds between two polls.
    let (tx, rx) = RingBuffer::new(sample_rate as usize * keep * 8);
    let state = Arc::new(InputState {
        armed: AtomicBool::new(false),
        start: AtomicU64::new(u64::MAX),
        overrun: AtomicBool::new(false),
        peak: AtomicU32::new(0),
    });
    let mut capture = Capture { tx, state: state.clone(), shared, device_channels, keep };
    let device_name = device.to_string();
    let err = |e| eprintln!("audio input error: {e}");
    let stream = match format {
        cpal::SampleFormat::F32 => {
            device.build_input_stream(config, move |data: &[f32], _: &cpal::InputCallbackInfo| capture.run(data, |s| s), err, None)?
        }
        cpal::SampleFormat::I16 => device.build_input_stream(
            config,
            move |data: &[i16], _: &cpal::InputCallbackInfo| capture.run(data, |s| s as f32 / 32768.0),
            err,
            None,
        )?,
        cpal::SampleFormat::I32 => device.build_input_stream(
            config,
            move |data: &[i32], _: &cpal::InputCallbackInfo| capture.run(data, |s| (s as f64 / 2_147_483_648.0) as f32),
            err,
            None,
        )?,
        f => bail!("unsupported input sample format {f:?}"),
    };
    stream.play()?;
    Ok(AudioInput { _stream: stream, rx, state, channels: keep, samples: Vec::new(), sample_rate, device_name })
}
