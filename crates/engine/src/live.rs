//! Live output through cpal.

use crate::engine::{Engine, Garbage, Msg, Shared};
use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;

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
