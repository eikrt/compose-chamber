use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Settings kept between runs in `$XDG_CONFIG_HOME/compose-chamber/config.json`.
#[derive(Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub soundfont: Option<PathBuf>,
    /// MIDI input port; `None` picks the first one found.
    #[serde(default)]
    pub midi_input: Option<String>,
    #[serde(default)]
    pub metronome: bool,
    /// Count in one bar before recording.
    #[serde(default = "yes")]
    pub count_in: bool,
    /// MIDI input switched off.
    #[serde(default)]
    pub midi_off: bool,
}

fn yes() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Config { soundfont: None, metronome: false, count_in: true, midi_input: None, midi_off: false }
    }
}

/// The folder the program keeps its own files in.
pub fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("compose-chamber"))
}

fn path() -> Option<PathBuf> {
    Some(dir()?.join("config.json"))
}

impl Config {
    pub fn load() -> Config {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = path().ok_or_else(|| anyhow::anyhow!("no config directory"))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}
