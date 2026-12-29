//! Score data model, edit commands, undo and quantize.
//! No GUI or audio dependencies.

mod command;
mod effect;
mod history;
mod model;
mod quantize;
mod time;

pub use command::{Command, EditError};
pub use effect::{Effect, EffectKind, ParamSpec};
pub use history::History;
pub use model::{AudioClip, Channels, Composition, Id, Instrument, Note, PluginRef, Section, Segment, Span, Spelling, Track, Tuned, fade_curve};
pub use quantize::{Quantize, quantize_tick};
pub use time::{MeterMap, PPQ, Swing, TempoMap, Tick, TimeSig};
