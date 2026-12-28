//! VST3 plugin hosting: finding plugins, running them, and giving them to the
//! engine as [`cc_engine::Processor`]s.
//!
//! All the unsafe code that talks to plugins is in this crate.

mod com;
mod editor;
mod instance;
mod module;
mod rack;
pub mod scan;

pub use editor::Desk;
pub use instance::{Instance, Param, PluginProcessor};
pub use module::{Module, PluginInfo};
pub use rack::Rack;
pub use scan::Catalog;
