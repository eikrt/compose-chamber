//! Project directory: `project.json`, plus `audio/` and `plugin-state/` later.

use anyhow::{Context, Result, bail};
use cc_score::Composition;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const FORMAT_VERSION: u32 = 1;
pub const PROJECT_FILE: &str = "project.json";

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
