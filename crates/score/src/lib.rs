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
pub use model::{Composition, Id, Instrument, Note, Section, Segment, Span, Spelling, Track};
pub use quantize::{Quantize, quantize_tick};
pub use time::{MeterMap, PPQ, TempoMap, Tick, TimeSig};
