use anyhow::{Result, bail};
use cc_score::{Id, PluginRef};

/// A MIDI message at a frame offset within the block being processed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimedEvent {
    pub frame: u32,
    /// Status byte and two data bytes. The channel nibble is ignored: every track
    /// owns its instrument.
    pub msg: [u8; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParamInfo {
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

/// Where the music is at the start of a block, for processors that keep time with
/// it (delays in beats, arpeggiators).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transport {
    pub playing: bool,
    /// Frames from the start of the composition.
    pub frame: u64,
    /// Quarter notes from the start of the composition.
    pub beats: f64,
    /// Quarter notes from the start of the composition to the start of this bar.
    pub bar_beats: f64,
    /// Quarter notes a minute.
    pub tempo: f64,
    pub time_sig: (u8, u8),
}

impl Default for Transport {
    fn default() -> Self {
        Transport { playing: false, frame: 0, beats: 0.0, bar_beats: 0.0, tempo: 120.0, time_sig: (4, 4) }
    }
}

/// A sound source or effect. SoundFont synths and plugins all look like this to the
/// mixer.
///
/// `process` and `reset` are called on the audio thread and must not block, allocate
/// or free.
pub trait Processor: Send {
    /// Process one block in place. `left` and `right` hold the input (silence for an
    /// instrument) and receive the output. `events` are sorted by frame.
    fn process(&mut self, events: &[TimedEvent], left: &mut [f32], right: &mut [f32]);

    /// Told before each block where the music is. Most processors do not care.
    fn set_transport(&mut self, _transport: &Transport) {}

    /// Release all sounding notes (transport stopped or jumped).
    fn reset(&mut self);

    /// Delay this processor adds, in frames.
    fn latency(&self) -> u32 {
        0
    }

    fn param_count(&self) -> usize {
        0
    }

    fn param_info(&self, _index: usize) -> Option<ParamInfo> {
        None
    }

    fn param(&self, _index: usize) -> f32 {
        0.0
    }

    fn set_param(&mut self, _index: usize, _value: f32) {}

    /// Opaque state for the project file. Not called on the audio thread.
    fn save_state(&self) -> Vec<u8> {
        Vec::new()
    }

    fn load_state(&mut self, _state: &[u8]) -> Result<()> {
        Ok(())
    }
}

/// Where the mixer graph gets its plugins.
///
/// A plugin belongs to a place in the composition: `slot` is the id of the track it
/// is the instrument of, or of the effect it is. Asking again for the same slot gives
/// a processor on the same running plugin, so a graph can be rebuilt without the
/// plugins in it starting over.
pub trait PluginSource {
    fn plugin(&mut self, slot: Id, plugin: &PluginRef, sample_rate: u32) -> Result<Box<dyn Processor>>;
}

/// For a program that hosts no plugins: every one is reported as missing.
pub struct NoPlugins;

impl PluginSource for NoPlugins {
    fn plugin(&mut self, _slot: Id, plugin: &PluginRef, _sample_rate: u32) -> Result<Box<dyn Processor>> {
        bail!("plugin {} is not available", plugin.name)
    }
}
