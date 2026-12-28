//! A bundle: a project directory that carries the SoundFonts its tracks play, to be
//! opened as it is on another machine.

use anyhow::{Context, Result};
use cc_engine::AudioPool;
use cc_io::project::{self, SOUNDFONT_DIR};
use cc_score::{Composition, Id, Instrument};
use std::path::{Path, PathBuf};

/// What became of the SoundFonts of a bundle.
#[derive(Debug, Default, PartialEq)]
pub struct Bundle {
    /// SoundFonts copied into the bundle, by file name.
    pub copied: Vec<String>,
    /// SoundFonts the bundle had already.
    pub present: Vec<String>,
    /// A line for each track whose SoundFont is not in the bundle.
    pub problems: Vec<String>,
}

impl Bundle {
    pub fn summary(&self) -> String {
        let mut text = format!("{} SoundFonts copied", self.copied.len());
        if !self.present.is_empty() {
            text += &format!(", {} already there", self.present.len());
        }
        if !self.problems.is_empty() {
            text += &format!(", {} left out: {}", self.problems.len(), self.problems.join("; "));
        }
        text
    }
}

/// A file name in the bundle for a SoundFont, not one that another has taken.
fn free_name(font: &Path, taken: &[(PathBuf, String)]) -> String {
    let stem = font.file_stem().map_or("soundfont".into(), |s| s.to_string_lossy().to_string());
    let ext = font.extension().map_or("sf2".into(), |s| s.to_string_lossy().to_string());
    let mut name = format!("{stem}.{ext}");
    let mut n = 2;
    while taken.iter().any(|(_, t)| *t == name) {
        name = format!("{stem}-{n}.{ext}");
        n += 1;
    }
    name
}

/// Whether two paths name the same file on disk.
fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Copy a SoundFont into the bundle, unless a file of that name and size is there.
/// Returns whether it was copied.
fn copy_font(from: &Path, to: &Path) -> Result<bool> {
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    if same_file(from, to) || (to.is_file() && size(from) == size(to)) {
        return Ok(false);
    }
    // Copied under another name first, so that half a font is never taken for one.
    let part = to.with_extension("part");
    let copied = std::fs::copy(from, &part)
        .with_context(|| format!("copying {}", from.display()))
        .and_then(|_| std::fs::rename(&part, to).with_context(|| format!("writing {}", to.display())));
    if copied.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    copied.map(|()| true)
}

/// Write the piece into `dir` as a project of its own, with the SoundFonts its
/// tracks play copied into it and named from there. Tracks on the default SoundFont
/// are given the one in use here, so that they sound the same elsewhere. A track
/// whose font cannot be copied keeps naming the one it has.
pub fn export(
    comp: &Composition,
    default_font: Option<&Path>,
    pool: &AudioPool,
    plugin_states: &[(Id, Vec<u8>)],
    dir: &Path,
) -> Result<Bundle> {
    let folder = dir.join(SOUNDFONT_DIR);
    let mut bundle = Bundle::default();
    // Each font with the name it has in the bundle.
    let mut taken: Vec<(PathBuf, String)> = Vec::new();
    let mut failed: Vec<PathBuf> = Vec::new();
    for track in comp.tracks() {
        let Instrument::SoundFont { path, .. } = &track.instrument else { continue };
        let Some(font) = path.as_deref().or(default_font) else {
            bundle.problems.push(format!("{}: no SoundFont", track.name));
            continue;
        };
        if taken.iter().any(|(t, _)| t == font) || failed.iter().any(|f| f == font) {
            continue;
        }
        if !font.is_file() {
            bundle.problems.push(format!("{}: {} not found", track.name, font.display()));
            failed.push(font.to_path_buf());
            continue;
        }
        let name = free_name(font, &taken);
        std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
        match copy_font(font, &folder.join(&name)) {
            Ok(true) => bundle.copied.push(name.clone()),
            Ok(false) => bundle.present.push(name.clone()),
            Err(e) => {
                bundle.problems.push(format!("{}: {e:#}", track.name));
                failed.push(font.to_path_buf());
                continue;
            }
        }
        taken.push((font.to_path_buf(), name));
    }
    let bundled = project::map_fonts(comp, |path| {
        let font = path.or(default_font)?;
        match taken.iter().find(|(t, _)| t == font) {
            Some((_, name)) => Some(folder.join(name)),
            None => path.map(Path::to_path_buf),
        }
    })?;
    project::save(dir, &bundled)?;
    crate::clips::save_all(&bundled, dir, pool)?;
    project::save_plugin_states(dir, plugin_states)?;
    Ok(bundle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_score::{Command, Track};

    #[test]
    fn a_bundle_carries_its_soundfonts_and_opens_elsewhere() {
        let root = std::env::temp_dir().join(format!("cc-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (file, bytes) in [("a/Piano.sf2", &b"piano"[..]), ("b/Piano.sf2", b"other piano"), ("General.sf2", b"general")] {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), bytes).unwrap();
        }
        let font = |path: Option<&str>| Instrument::SoundFont { path: path.map(|p| root.join(p)), bank: 0, program: 3 };
        let mut comp = Composition::default();
        for (name, path) in [("one", Some("a/Piano.sf2")), ("two", Some("b/Piano.sf2")), ("same", Some("a/Piano.sf2")), ("default", None), ("gone", Some("Gone.sf2"))] {
            comp = Command::AddTrack { track: Track::new(name, font(path)), index: None }.apply(&comp).unwrap();
        }

        let dir = root.join("bundle");
        let default = root.join("General.sf2");
        let bundle = export(&comp, Some(&default), &AudioPool::new(), &[], &dir).unwrap();
        assert_eq!(bundle.copied, ["Piano.sf2", "Piano-2.sf2", "General.sf2"]);
        assert_eq!(bundle.problems.len(), 1);
        assert!(bundle.problems[0].starts_with("gone: "));

        // Moved, as to another machine: the fonts are found where the project is.
        let moved = root.join("moved");
        std::fs::rename(&dir, &moved).unwrap();
        let json = std::fs::read_to_string(moved.join(project::PROJECT_FILE)).unwrap();
        assert!(json.contains("soundfonts/Piano-2.sf2") && !json.contains("a/Piano.sf2"));
        let back = project::load(&moved).unwrap();
        let fonts: Vec<PathBuf> = back
            .tracks()
            .iter()
            .map(|t| match &t.instrument {
                Instrument::SoundFont { path, program: 3, .. } => path.clone().unwrap(),
                other => panic!("{other:?}"),
            })
            .collect();
        let inside = |name: &str| moved.join(SOUNDFONT_DIR).join(name);
        assert_eq!(fonts, [inside("Piano.sf2"), inside("Piano-2.sf2"), inside("Piano.sf2"), inside("General.sf2"), root.join("Gone.sf2")]);
        assert_eq!(std::fs::read(&fonts[1]).unwrap(), b"other piano");

        // Bundled again from the bundle itself: nothing is copied, nothing is lost.
        let again = export(&back, None, &AudioPool::new(), &[], &moved).unwrap();
        assert!(again.copied.is_empty());
        assert_eq!(again.present, ["Piano.sf2", "Piano-2.sf2", "General.sf2"]);
        assert_eq!(project::load(&moved).unwrap(), back);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
