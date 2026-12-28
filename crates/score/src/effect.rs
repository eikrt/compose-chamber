//! Effects on a track's mixer strip: what they are and what can be set on them.
//! The sound itself is made in the engine.

use crate::model::Id;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EffectKind {
    Eq,
    Compressor,
    Delay,
    Reverb,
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
    pub const ALL: [EffectKind; 4] = [EffectKind::Eq, EffectKind::Compressor, EffectKind::Delay, EffectKind::Reverb];

    pub fn name(self) -> &'static str {
        match self {
            EffectKind::Eq => "EQ",
            EffectKind::Compressor => "Compressor",
            EffectKind::Delay => "Delay",
            EffectKind::Reverb => "Reverb",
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
}

impl Effect {
    /// An effect at its default settings.
    pub fn new(kind: EffectKind) -> Effect {
        Effect { id: Id::NEW, kind, bypass: false, params: kind.params().iter().map(|p| p.default).collect() }
    }

    /// Bring the settings to the right count and within range (after loading a file).
    pub(crate) fn sanitize(&mut self) {
        let specs = self.kind.params();
        self.params.resize(specs.len(), 0.0);
        for (value, spec) in self.params.iter_mut().zip(specs) {
            *value = if value.is_finite() { value.clamp(spec.min, spec.max) } else { spec.default };
        }
    }
}
