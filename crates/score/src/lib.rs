//! Score data model, edit commands, undo and quantize.
//! No GUI or audio dependencies.

mod command;
mod history;
mod model;
mod quantize;
mod time;

pub use command::{Command, EditError};
pub use history::History;
pub use model::{Composition, Id, Instrument, Note, Segment, Spelling, Track};
pub use quantize::{Quantize, quantize_tick};
pub use time::{MeterMap, PPQ, TempoMap, Tick, TimeSig};
