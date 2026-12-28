//! Transport, scheduler, mixer graph and SoundFont synth.
//!
//! The same [`Engine`] renders live (driven by the audio callback, see [`live`]) and
//! offline (see [`render`]). Inside [`Engine::process`] nothing locks, allocates or
//! frees: data arrives and leaves through queues.

mod engine;
pub mod effects;
pub mod live;
mod playback;
mod processor;
pub mod render;
mod sf;
mod sf_load;

pub use engine::{Engine, Garbage, Graph, MAX_BLOCK, Msg, Shared, Slot, TrackNode, take_peak};
pub use playback::{Click, PlayEvent, Playback, frame_to_tick, tick_to_frame};
pub use processor::{ParamInfo, Processor, TimedEvent};
pub use sf::{FontCache, SfSynth, build_graph, find_default_soundfont};
pub use sf_load::load as load_soundfont;
