//! Effects on a track's mixer strip: what they are and what can be set on them.
//! The sound itself is made in the engine.

use crate::model::{Id, PluginRef};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EffectKind {
    Eq,
    Compressor,
    Delay,
    Reverb,
    /// The sound as if played faster: higher and brighter. Its timing stays in step.
    SpeedUp,
    /// The sound as if played slower: lower and darker. Its timing stays in step.
    SlowDown,
    /// A plugin, named by [`Effect::plugin`]. It keeps its own settings.
    Plugin,
}

/// One setting of an effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamSpec {
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub unit: &'static str,
    /// Better set on a logarithmic slider (frequencies, times).
    pub log: bool,
}

const fn spec(name: &'static str, min: f32, max: f32, default: f32, unit: &'static str, log: bool) -> ParamSpec {
    ParamSpec { name, min, max, default, unit, log }
}

impl EffectKind {
    /// The built-in effects.
    pub const ALL: [EffectKind; 6] =
        [EffectKind::Eq, EffectKind::Compressor, EffectKind::Delay, EffectKind::Reverb, EffectKind::SpeedUp, EffectKind::SlowDown];

    pub fn name(self) -> &'static str {
        match self {
            EffectKind::Eq => "EQ",
            EffectKind::Compressor => "Compressor",
            EffectKind::Delay => "Delay",
            EffectKind::Reverb => "Reverb",
            EffectKind::SpeedUp => "Speed Up",
            EffectKind::SlowDown => "Slow Down",
            EffectKind::Plugin => "Plugin",
        }
    }

    /// The settings, in the order of [`Effect::params`].
    pub fn params(self) -> &'static [ParamSpec] {
        match self {
            EffectKind::Eq => {
                const P: &[ParamSpec] = &[
                spec("Low", -18.0, 18.0, 0.0, " dB", false),
                spec("Mid", -18.0, 18.0, 0.0, " dB", false),
                spec("Mid freq", 200.0, 8000.0, 1000.0, " Hz", true),
                spec("High", -18.0, 18.0, 0.0, " dB", false),
                ];
                P
            }
            EffectKind::Compressor => {
                const P: &[ParamSpec] = &[
                spec("Threshold", -60.0, 0.0, -18.0, " dB", false),
                spec("Ratio", 1.0, 20.0, 4.0, ":1", true),
                spec("Attack", 0.1, 100.0, 10.0, " ms", true),
                spec("Release", 10.0, 1000.0, 120.0, " ms", true),
                spec("Makeup", 0.0, 24.0, 0.0, " dB", false),
                ];
                P
            }
            EffectKind::Delay => {
                const P: &[ParamSpec] = &[
                spec("Time", 10.0, 2000.0, 350.0, " ms", true),
                spec("Feedback", 0.0, 0.95, 0.35, "", false),
                spec("Mix", 0.0, 1.0, 0.25, "", false),
                ];
                P
            }
            EffectKind::Reverb => {
                const P: &[ParamSpec] = &[
                spec("Size", 0.0, 1.0, 0.6, "", false),
                spec("Damping", 0.0, 1.0, 0.5, "", false),
                spec("Mix", 0.0, 1.0, 0.25, "", false),
                ];
                P
            }
            EffectKind::SpeedUp => {
                const P: &[ParamSpec] = &[
                spec("Speed", 1.0, 2.0, 1.25, "x", true),
                spec("Mix", 0.0, 1.0, 1.0, "", false),
                ];
                P
            }
            EffectKind::SlowDown => {
                const P: &[ParamSpec] = &[
                spec("Speed", 0.5, 1.0, 0.8, "x", true),
                spec("Mix", 0.0, 1.0, 1.0, "", false),
                ];
                P
            }
            EffectKind::Plugin => &[],
        }
    }
}

/// An effect in a track's chain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub id: Id,
    pub kind: EffectKind,
    #[serde(default)]
    pub bypass: bool,
    /// One value per entry of [`EffectKind::params`].
    pub params: Vec<f32>,
    /// The plugin, for [`EffectKind::Plugin`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginRef>,
}

impl Effect {
    /// An effect at its default settings.
    pub fn new(kind: EffectKind) -> Effect {
        Effect { id: Id::NEW, kind, bypass: false, params: kind.params().iter().map(|p| p.default).collect(), plugin: None }
    }

    /// A plugin as an effect.
    pub fn plugin(plugin: PluginRef) -> Effect {
        Effect { id: Id::NEW, kind: EffectKind::Plugin, bypass: false, params: Vec::new(), plugin: Some(plugin) }
    }

    /// What to call it in a list.
    pub fn name(&self) -> &str {
        self.plugin.as_ref().map_or(self.kind.name(), |p| p.name.as_str())
    }

    /// Bring the settings to the right count and within range (after loading a file).
    pub(crate) fn sanitize(&mut self) {
        if self.kind != EffectKind::Plugin {
            self.plugin = None;
        }
        let specs = self.kind.params();
        self.params.resize(specs.len(), 0.0);
        for (value, spec) in self.params.iter_mut().zip(specs) {
            *value = if value.is_finite() { value.clamp(spec.min, spec.max) } else { spec.default };
        }
    }
}
