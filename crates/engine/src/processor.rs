use anyhow::Result;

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

/// A sound source or effect. SoundFont synths and plugins all look like this to the
/// mixer.
///
/// `process` and `reset` are called on the audio thread and must not block, allocate
/// or free.
pub trait Processor: Send {
    /// Process one block in place. `left` and `right` hold the input (silence for an
    /// instrument) and receive the output. `events` are sorted by frame.
    fn process(&mut self, events: &[TimedEvent], left: &mut [f32], right: &mut [f32]);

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
