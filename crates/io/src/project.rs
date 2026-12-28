//! Project directory: `project.json`, with recorded sound in `audio/` and what the
//! plugins want kept in `plugin-state/` beside it.

use anyhow::{Context, Result, bail};
use cc_score::{Composition, Id};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// 2: plugins as instruments and effects.
pub const FORMAT_VERSION: u32 = 2;
pub const PROJECT_FILE: &str = "project.json";
/// Folder in the project directory holding recorded and imported sound.
pub const AUDIO_DIR: &str = "audio";
/// Folder in the project directory holding the saved state of each plugin, in a file
/// named after the id of the track or effect the plugin is.
pub const PLUGIN_STATE_DIR: &str = "plugin-state";
const STATE_EXT: &str = "bin";

#[derive(Serialize)]
struct FileRef<'a> {
    format: &'static str,
    version: u32,
    composition: &'a Composition,
}

#[derive(Deserialize)]
struct FileHead {
    format: String,
    version: u32,
}

#[derive(Deserialize)]
struct FileV1 {
    composition: Composition,
}

const FORMAT: &str = "compose-chamber";

pub fn to_json(comp: &Composition) -> Result<String> {
    let file = FileRef { format: FORMAT, version: FORMAT_VERSION, composition: comp };
    Ok(serde_json::to_string(&file)?)
}

pub fn from_json(json: &str) -> Result<Composition> {
    let head: FileHead = serde_json::from_str(json).context("not a Compose Chamber project")?;
    if head.format != FORMAT {
        bail!("not a Compose Chamber project");
    }
    if head.version > FORMAT_VERSION {
        bail!(
            "project format version {} is newer than this program understands ({})",
            head.version,
            FORMAT_VERSION
        );
    }
    let file: FileV1 = serde_json::from_str(json).context("reading project")?;
    let mut comp = file.composition;
    comp.repair_ids();
    Ok(comp)
}

/// Save into the project directory, creating it if needed. The file is written beside
/// the old one and renamed over it, so a crash leaves one or the other intact.
pub fn save(dir: &Path, comp: &Composition) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = dir.join(format!("{PROJECT_FILE}.tmp"));
    let path = dir.join(PROJECT_FILE);
    std::fs::write(&tmp, to_json(comp)?).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Load from a project directory (or from the `project.json` inside it).
pub fn load(path: &Path) -> Result<Composition> {
    let file = if path.is_dir() { path.join(PROJECT_FILE) } else { path.to_path_buf() };
    let json =
        std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    from_json(&json).with_context(|| format!("loading {}", file.display()))
}

/// Write the states of a project's plugins, and remove those of plugins that are no
/// longer in it.
pub fn save_plugin_states(dir: &Path, states: &[(Id, Vec<u8>)]) -> Result<()> {
    let folder = dir.join(PLUGIN_STATE_DIR);
    if states.is_empty() && !folder.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    for (id, state) in states {
        let path = folder.join(format!("{}.{STATE_EXT}", id.0));
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, state).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))?;
    }
    for path in std::fs::read_dir(&folder).with_context(|| format!("reading {}", folder.display()))?.flatten().map(|e| e.path()) {
        if state_id(&path).is_some_and(|id| !states.iter().any(|(kept, _)| *kept == id)) {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(())
}

/// The id a state file is for, if it is one.
fn state_id(path: &Path) -> Option<Id> {
    if path.extension()? != STATE_EXT {
        return None;
    }
    path.file_stem()?.to_str()?.parse().ok().map(Id)
}

/// Read the states of a project's plugins. A plugin whose state is missing or
/// unreadable starts as new.
pub fn load_plugin_states(dir: &Path) -> HashMap<Id, Vec<u8>> {
    let Ok(entries) = std::fs::read_dir(dir.join(PLUGIN_STATE_DIR)) else { return HashMap::new() };
    entries.flatten().map(|e| e.path()).filter_map(|path| Some((state_id(&path)?, std::fs::read(&path).ok()?))).collect()
}
