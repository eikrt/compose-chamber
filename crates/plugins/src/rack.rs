//! The plugins of an open composition.

use crate::editor::Desk;
use crate::instance::Instance;
use crate::module::Module;
use crate::scan::Catalog;
use anyhow::{Context, Result};
use cc_engine::{PluginSource, Processor};
use cc_score::{Id, PluginRef};
use std::collections::HashMap;
use std::path::PathBuf;

/// The running plugins of a composition, by the place each has in it: the id of the
/// track it is the instrument of, or of the effect it is.
///
/// The rack is what lets the mixer graph be rebuilt without the plugins starting
/// over: it hands out a new processor on the plugin that is already running.
#[derive(Default)]
pub struct Rack {
    /// The plugins' own windows, once one has been asked for. First, so that the
    /// windows go before the plugins they belong to when the rack is dropped.
    desk: Option<Desk>,
    modules: HashMap<PathBuf, Module>,
    running: HashMap<Id, Instance>,
    /// Saved states of places with no running plugin: read from a project and not
    /// used yet, or kept from a plugin that was taken out so undo can bring it back.
    shelved: HashMap<Id, Vec<u8>>,
    /// Where plugins are when the path a composition remembers is no good.
    pub catalog: Catalog,
}

impl Rack {
    pub fn new(catalog: Catalog) -> Rack {
        Rack { catalog, ..Rack::default() }
    }

    /// Give the plugins of a project their saved states. Running plugins are
    /// stopped: they belong to the composition that was open before.
    pub fn set_states(&mut self, states: HashMap<Id, Vec<u8>>) {
        if let Some(desk) = &mut self.desk {
            desk.retain(|_| false);
        }
        self.running.clear();
        self.shelved = states;
    }

    /// The state of every plugin, running or shelved, for the places `keep` wants.
    pub fn states(&self, keep: impl Fn(Id) -> bool) -> Vec<(Id, Vec<u8>)> {
        let mut out: Vec<(Id, Vec<u8>)> = self.running.iter().filter(|(id, _)| keep(**id)).map(|(id, p)| (*id, p.state())).collect();
        out.extend(self.shelved.iter().filter(|(id, _)| keep(**id) && !self.running.contains_key(id)).map(|(id, s)| (*id, s.clone())));
        out.sort_by_key(|(id, _)| *id);
        out
    }

    /// Stop the plugins whose places are gone, keeping their states in case the
    /// places come back.
    pub fn retain(&mut self, keep: impl Fn(Id) -> bool) {
        let gone: Vec<Id> = self.running.keys().copied().filter(|id| !keep(*id)).collect();
        if let Some(desk) = &mut self.desk {
            desk.retain(|id| !gone.contains(&id));
        }
        for id in gone {
            if let Some(plugin) = self.running.remove(&id) {
                self.shelved.insert(id, plugin.state());
            }
        }
    }

    /// Give a place the state of the plugin in another, for a plugin that starts
    /// there to take up: a copy begins with the settings of what it was copied from.
    pub fn copy_state(&mut self, from: Id, to: Id) {
        let state = self.running.get(&from).map(|p| p.state()).or_else(|| self.shelved.get(&from).cloned());
        if let Some(state) = state {
            self.shelved.insert(to, state);
        }
    }

    pub fn get(&self, slot: Id) -> Option<&Instance> {
        self.running.get(&slot)
    }

    /// Open the window of the plugin at a place, or bring it to the front.
    pub fn open_editor(&mut self, slot: Id, title: &str) -> Result<()> {
        let plugin = self.running.get(&slot).context("the plugin is not running")?;
        if self.desk.is_none() {
            self.desk = Some(Desk::new()?);
        }
        self.desk.as_mut().unwrap().open(slot, plugin, title)
    }

    pub fn close_editor(&mut self, slot: Id) {
        if let Some(desk) = &mut self.desk {
            desk.close(slot);
        }
    }

    pub fn editor_open(&self, slot: Id) -> bool {
        self.desk.as_ref().is_some_and(|d| d.is_open(slot))
    }

    /// Keep the plugins' windows going. Returns whether any is open: while one is,
    /// this wants calling some sixty times a second.
    pub fn pump_editors(&mut self) -> bool {
        match &mut self.desk {
            Some(desk) => {
                desk.pump();
                desk.any_open()
            }
            None => false,
        }
    }

    /// Whether any plugin has become later or earlier than it was since the last
    /// call: the tracks then need lining up again.
    pub fn latency_changed(&self) -> bool {
        self.running.values().fold(false, |any, p| p.latency_changed() || any)
    }

    /// Whether any plugin was changed from its own side since the last call.
    pub fn take_edited(&self) -> bool {
        self.running.values().fold(false, |any, p| p.take_edited() || any)
    }

    fn start(&mut self, slot: Id, plugin: &PluginRef, sample_rate: u32) -> Result<Instance> {
        let path = self.catalog.locate(plugin).with_context(|| format!("plugin {} is not installed", plugin.name))?;
        if !self.modules.contains_key(&path) {
            self.modules.insert(path.clone(), Module::load(&path)?);
        }
        let state = self.shelved.get(&slot).map(Vec::as_slice);
        let instance = Instance::new(&self.modules[&path], &plugin.uid, sample_rate, state).with_context(|| format!("plugin {}", plugin.name))?;
        self.shelved.remove(&slot);
        Ok(instance)
    }
}

impl PluginSource for Rack {
    fn plugin(&mut self, slot: Id, plugin: &PluginRef, sample_rate: u32) -> Result<Box<dyn Processor>> {
        if let Some(running) = self.running.get(&slot) {
            if running.uid() == plugin.uid && running.sample_rate() == sample_rate {
                return Ok(running.processor());
            }
            // Another plugin in this place, or another rate: start again. The state
            // is carried over; a different plugin will not take it.
            let state = running.state();
            self.close_editor(slot);
            self.running.remove(&slot);
            self.shelved.insert(slot, state);
        }
        let instance = self.start(slot, plugin, sample_rate)?;
        let processor = instance.processor();
        self.running.insert(slot, instance);
        Ok(processor)
    }
}
