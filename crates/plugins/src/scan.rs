//! Finding the plugins on this machine.
//!
//! Looking inside a bundle means loading it, and a broken plugin can take the process
//! down with it. So each bundle is looked into by a child process (the program
//! itself, started with [`SCAN_COMMAND`]), and what it found is kept in a catalogue
//! file so that it is only done again when the bundle changes.

use crate::module::{Module, PluginInfo};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// The subcommand that looks into one bundle.
pub const SCAN_COMMAND: &str = "scan-plugin";
/// Starts the line of a scan's output that holds the result: plugins print things
/// of their own while they load.
const MARKER: &str = "CC-PLUGINS:";
/// How long a bundle gets to load and answer.
const TIME_LIMIT: Duration = Duration::from_secs(30);
/// How deep under a plugin folder bundles are looked for (vendors use subfolders).
const DEPTH: usize = 3;

/// Where plugins are looked for: `$VST3_PATH` (folders separated by `:`), then the
/// user's folder, the Nix profiles and the system folders.
pub fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("VST3_PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".vst3"));
        dirs.push(home.join(".nix-profile/lib/vst3"));
    }
    if let Some(user) = std::env::var_os("USER") {
        dirs.push(Path::new("/etc/profiles/per-user").join(user).join("lib/vst3"));
    }
    dirs.extend(["/run/current-system/sw/lib/vst3", "/usr/local/lib/vst3", "/usr/lib/vst3"].map(PathBuf::from));
    let mut seen = Vec::new();
    dirs.retain(|d| !d.as_os_str().is_empty() && !seen.contains(d) && { seen.push(d.clone()); true });
    dirs
}

/// The bundles under some folders, each once, in order of path.
pub fn bundles(dirs: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("vst3")) {
                out.push(path);
            } else if depth > 0 && path.is_dir() {
                walk(&path, depth - 1, out);
            }
        }
    }
    let mut out = Vec::new();
    for dir in dirs {
        walk(dir, DEPTH, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

/// Look into a bundle in this process, and print what is there for the parent.
/// This is what the scan subcommand runs.
pub fn scan_here(bundle: &Path) -> Result<()> {
    let plugins = Module::load(bundle)?.plugins();
    println!("\n{MARKER}{}", serde_json::to_string(&plugins)?);
    Ok(())
}

/// Look into a bundle by running `program scan-plugin BUNDLE`.
pub fn scan_bundle(program: &Path, bundle: &Path) -> Result<Vec<PluginInfo>> {
    // The child's own complaint is not heard, so say this one here.
    crate::module::refuse_windows(bundle)?;
    let mut child = Command::new(program)
        .arg(SCAN_COMMAND)
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {}", program.display()))?;
    // Read on a thread of its own so a chatty plugin cannot fill the pipe and hang.
    let mut stdout = child.stdout.take().context("no output from the scan")?;
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stdout.read_to_end(&mut text);
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if started.elapsed() > TIME_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("did not answer in {} s", TIME_LIMIT.as_secs());
            }
            None => std::thread::sleep(Duration::from_millis(15)),
        }
    };
    let text = String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned();
    match text.lines().rev().find_map(|line| line.strip_prefix(MARKER)) {
        Some(json) => serde_json::from_str(json).context("the scan gave a garbled answer"),
        None if status.success() => bail!("the scan gave no answer"),
        None => bail!("could not be loaded ({status})"),
    }
}

/// What was found in one bundle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    /// When the bundle's binary was last changed, in seconds since 1970.
    pub modified: u64,
    #[serde(default)]
    pub plugins: Vec<PluginInfo>,
    /// Why it could not be looked into.
    #[serde(default)]
    pub error: Option<String>,
}

fn modified(bundle: &Path) -> u64 {
    crate::module::binary_of(bundle)
        .and_then(|b| Ok(std::fs::metadata(b)?.modified()?))
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// The plugins known on this machine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    pub entries: Vec<Entry>,
}

impl Catalog {
    /// Read a catalogue file. One that is missing or unreadable is an empty catalogue.
    pub fn load(file: &Path) -> Catalog {
        std::fs::read_to_string(file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self, file: &Path) -> Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(file, serde_json::to_string_pretty(self)?).with_context(|| format!("writing {}", file.display()))
    }

    /// Bring the catalogue up to date with the bundles under `dirs`: bundles that are
    /// gone are dropped, new and changed ones are looked into with `program`, and so
    /// are those that could not be looked into before.
    /// Returns how many were looked into.
    pub fn refresh(&mut self, program: &Path, dirs: &[PathBuf]) -> usize {
        let mut scanned = 0;
        let mut entries = Vec::new();
        for path in bundles(dirs) {
            let modified = modified(&path);
            // A bundle that failed is tried again: what it lacked (a system library,
            // a bridge) may be there now though the bundle itself is unchanged.
            if let Some(known) = self.entries.iter().find(|e| e.path == path && e.modified == modified && e.error.is_none()) {
                entries.push(known.clone());
                continue;
            }
            scanned += 1;
            let (plugins, error) = match scan_bundle(program, &path) {
                Ok(plugins) => (plugins, None),
                Err(e) => (Vec::new(), Some(format!("{e:#}"))),
            };
            entries.push(Entry { path, modified, plugins, error });
        }
        self.entries = entries;
        scanned
    }

    /// Every plugin, sorted by name.
    pub fn plugins(&self) -> Vec<&PluginInfo> {
        let mut all: Vec<&PluginInfo> = self.entries.iter().flat_map(|e| &e.plugins).collect();
        all.sort_by_key(|p| (p.name.to_lowercase(), p.vendor.to_lowercase()));
        all
    }

    /// The plugin with a class id, wherever it is now.
    pub fn find(&self, uid: &str) -> Option<&PluginInfo> {
        self.entries.iter().flat_map(|e| &e.plugins).find(|p| p.uid == uid)
    }

    /// The bundle a plugin of a composition is in on this machine: where the
    /// composition remembers it, if that is still there, or else wherever the
    /// plugin with its class id is now.
    pub fn locate(&self, plugin: &cc_score::PluginRef) -> Option<PathBuf> {
        plugin.path.clone().filter(|p| p.exists()).or_else(|| self.find(&plugin.uid).map(|p| p.path.clone()))
    }

    /// Bundles that could not be looked into, with the reason.
    pub fn problems(&self) -> impl Iterator<Item = (&Path, &str)> {
        self.entries.iter().filter_map(|e| Some((e.path.as_path(), e.error.as_deref()?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundles_are_found_under_vendor_folders_and_not_inside_each_other() {
        let root = std::env::temp_dir().join(format!("cc-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["A.vst3/Contents/x86_64-linux", "Vendor/B.vst3/Contents", "A.vst3/Inner.vst3", "not-a-plugin"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        assert_eq!(bundles(&[root.clone(), root.clone()]), [root.join("A.vst3"), root.join("Vendor/B.vst3")]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_bundle_that_cannot_be_started_is_an_error_not_a_crash() {
        // `false` stands in for a scan that dies; `true` for one that says nothing.
        for (program, expect) in [("false", "could not be loaded"), ("true", "gave no answer")] {
            let err = scan_bundle(Path::new(program), Path::new("/nonexistent.vst3")).unwrap_err();
            assert!(format!("{err:#}").contains(expect), "{err:#}");
        }
    }
}
