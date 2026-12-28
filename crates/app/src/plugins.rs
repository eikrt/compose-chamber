//! The plugins on this machine: the catalogue file, the scan that fills it, and the
//! menu to pick one from.

use anyhow::{Context, Result};
use cc_plugins::{Catalog, PluginInfo, scan};
use cc_score::{Composition, Instrument, PluginRef};
use eframe::egui::{self, RichText, Ui};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

fn catalog_file() -> Option<PathBuf> {
    Some(crate::config::dir()?.join("plugins.json"))
}

/// The plugins found the last time they were looked for.
pub fn catalog() -> Catalog {
    catalog_file().map(|f| Catalog::load(&f)).unwrap_or_default()
}

/// Look for plugins: bundles that are new or changed are looked into, each by a
/// process of its own. Returns the catalogue and how many bundles that was.
pub fn refresh(mut catalog: Catalog) -> Result<(Catalog, usize)> {
    let program = std::env::current_exe()?;
    let scanned = catalog.refresh(&program, &scan::search_dirs());
    if let Some(file) = catalog_file() {
        catalog.save(&file)?;
    }
    Ok((catalog, scanned))
}

/// A look for plugins going on beside the editor.
pub struct Scan(Receiver<Result<(Catalog, usize)>>);

impl Scan {
    pub fn start(catalog: Catalog, ctx: egui::Context) -> Scan {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(refresh(catalog));
            ctx.request_repaint();
        });
        Scan(rx)
    }

    /// The result, once there is one.
    pub fn poll(&self) -> Option<Result<(Catalog, usize)>> {
        self.0.try_recv().ok()
    }
}

/// The plugins a piece uses, each once.
pub fn used(comp: &Composition) -> Vec<PluginRef> {
    let mut out: Vec<PluginRef> = Vec::new();
    for t in comp.tracks() {
        let instrument = match &t.instrument {
            Instrument::Plugin(p) => Some(p),
            _ => None,
        };
        for p in instrument.into_iter().chain(t.effects().iter().filter_map(|e| e.plugin.as_ref())) {
            if !out.iter().any(|o| o.uid == p.uid) {
                out.push(p.clone());
            }
        }
    }
    out
}

/// What became of the bundles of a plugin pack.
#[derive(Debug, Default, PartialEq)]
pub struct Pack {
    /// Bundles copied into the pack, by file name.
    pub copied: Vec<String>,
    /// Bundles the pack had already.
    pub present: Vec<String>,
    /// A line for each plugin whose bundle is not in the pack.
    pub problems: Vec<String>,
}

impl Pack {
    pub fn summary(&self) -> String {
        let mut text = format!("{} plugin bundles copied", self.copied.len());
        if !self.present.is_empty() {
            text += &format!(", {} already there", self.present.len());
        }
        if !self.problems.is_empty() {
            text += &format!(", {} left out: {}", self.problems.len(), self.problems.join("; "));
        }
        text
    }
}

/// Copy a file or a folder and all in it. Links are followed, so that what is
/// copied stands on its own.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
        for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
            let entry = entry.with_context(|| format!("reading {}", from.display()))?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else {
        std::fs::copy(from, to).with_context(|| format!("copying {}", from.display()))?;
    }
    Ok(())
}

fn remove_tree(path: &Path) {
    let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
}

/// Copy the bundles of the plugins a piece uses into a folder of their own, to be
/// dropped into a plugin folder (such as `~/.vst3`) on another machine. Bundles the
/// folder has already are left as they are.
pub fn export_pack(comp: &Composition, catalog: &Catalog, dir: &Path) -> Result<Pack> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut pack = Pack::default();
    let mut taken: Vec<PathBuf> = Vec::new();
    for plugin in used(comp) {
        let Some(bundle) = catalog.locate(&plugin) else {
            pack.problems.push(format!("{} is not installed here", plugin.name));
            continue;
        };
        let Some(name) = bundle.file_name().map(|n| n.to_string_lossy().to_string()) else {
            pack.problems.push(format!("{}: {} has no name", plugin.name, bundle.display()));
            continue;
        };
        // One bundle can hold several plugins.
        if taken.contains(&bundle) {
            continue;
        }
        if taken.iter().any(|t| t.file_name() == bundle.file_name()) {
            pack.problems.push(format!("{}: another bundle is called {name} too", plugin.name));
            continue;
        }
        taken.push(bundle.clone());
        let to = dir.join(&name);
        if to.exists() {
            pack.present.push(name);
            continue;
        }
        // Copied under another name first, so that half a bundle is never taken for one.
        let part = dir.join(format!(".{name}.part"));
        remove_tree(&part);
        let copied = copy_tree(&bundle, &part)
            .and_then(|()| std::fs::rename(&part, &to).with_context(|| format!("writing {}", to.display())));
        match copied {
            Ok(()) => pack.copied.push(name),
            Err(e) => {
                remove_tree(&part);
                pack.problems.push(format!("{}: {e:#}", plugin.name));
            }
        }
    }
    Ok(pack)
}

fn reference(info: &PluginInfo) -> PluginRef {
    PluginRef { uid: info.uid.clone(), name: info.name.clone(), path: Some(info.path.clone()) }
}

/// A list of the instruments or of the effects to pick one from.
pub fn menu(ui: &mut Ui, catalog: &Catalog, instruments: bool, current: Option<&PluginRef>) -> Option<PluginRef> {
    let plugins: Vec<&PluginInfo> = catalog.plugins().into_iter().filter(|p| p.instrument == instruments).collect();
    if plugins.is_empty() {
        let what = if instruments { "instruments" } else { "effects" };
        ui.label(RichText::new(format!("No plugin {what} found.\nVST3 plugins are looked for in ~/.vst3\nand the system's lib/vst3 folders.")).weak());
        return None;
    }
    // With many plugins, a few letters of the name find one faster than scrolling.
    let find = ui.id().with("find-plugin");
    let mut needle: String = ui.data(|d| d.get_temp(find)).unwrap_or_default();
    if plugins.len() > 12 {
        ui.add(egui::TextEdit::singleline(&mut needle).hint_text("Find").desired_width(180.0));
        ui.data_mut(|d| d.insert_temp(find, needle.clone()));
    }
    let needle = needle.trim().to_lowercase();
    let mut picked = None;
    egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
        for info in plugins.into_iter().filter(|p| needle.is_empty() || p.name.to_lowercase().contains(&needle)) {
            let chosen = current.is_some_and(|c| c.uid == info.uid);
            let hover = format!("{}\n{}", info.vendor, info.path.display());
            if ui.selectable_label(chosen, &info.name).on_hover_text(hover).clicked() {
                picked = Some(reference(info));
                ui.close();
            }
        }
    });
    picked
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_plugins::scan::Entry;
    use cc_score::{Command, Track};

    #[test]
    fn a_pack_holds_the_bundles_of_the_plugins_in_use() {
        let root = std::env::temp_dir().join(format!("cc-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let binary = root.join("installed/Vendor/Synth.vst3/Contents/x86_64-linux");
        std::fs::create_dir_all(&binary).unwrap();
        std::fs::write(binary.join("Synth.so"), b"synth").unwrap();
        std::fs::create_dir_all(root.join("installed/Unused.vst3")).unwrap();

        let info = |uid: &str, name: &str, bundle: &str| PluginInfo {
            uid: uid.into(),
            name: name.into(),
            vendor: "Vendor".into(),
            instrument: true,
            path: root.join("installed").join(bundle),
        };
        let entry = |plugins: Vec<PluginInfo>| Entry { path: plugins[0].path.clone(), modified: 0, plugins, error: None };
        let catalog = Catalog {
            entries: vec![
                entry(vec![info("AA", "Synth", "Vendor/Synth.vst3"), info("AB", "Synth Two", "Vendor/Synth.vst3")]),
                entry(vec![info("CC", "Unused", "Unused.vst3")]),
            ],
        };
        // Remembered where it was on another machine: the class id is what finds it.
        let plugin = |uid: &str, name: &str| {
            Instrument::Plugin(PluginRef { uid: uid.into(), name: name.into(), path: Some("/elsewhere/Synth.vst3".into()) })
        };
        let mut comp = Composition::default();
        for (uid, name) in [("AA", "Synth"), ("AB", "Synth Two"), ("AA", "Synth"), ("DD", "Gone")] {
            comp = Command::AddTrack { track: Track::new(name, plugin(uid, name)), index: None }.apply(&comp).unwrap();
        }
        assert_eq!(used(&comp).len(), 3);

        let dir = root.join("pack");
        let pack = export_pack(&comp, &catalog, &dir).unwrap();
        assert_eq!(pack.copied, ["Synth.vst3"]);
        assert_eq!(pack.problems, ["Gone is not installed here"]);
        assert_eq!(std::fs::read(dir.join("Synth.vst3/Contents/x86_64-linux/Synth.so")).unwrap(), b"synth");
        assert_eq!(scan::bundles(&[dir.clone()]), [dir.join("Synth.vst3")]);

        let again = export_pack(&comp, &catalog, &dir).unwrap();
        assert!(again.copied.is_empty());
        assert_eq!(again.present, ["Synth.vst3"]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
