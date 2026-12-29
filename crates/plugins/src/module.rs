//! Loading a VST3 bundle and listing what is in it.

use crate::com::from_chars;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use vst3::ComPtr;
use vst3::Steinberg::*;

/// The class category of the audio half of a plugin, the one that is instantiated.
const AUDIO_CLASS: &str = "Audio Module Class";

/// One plugin of a bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInfo {
    /// Class id, as 32 hex digits.
    pub uid: String,
    pub name: String,
    pub vendor: String,
    /// Makes sound from notes, rather than changing sound.
    pub instrument: bool,
    /// The bundle it is in.
    pub path: PathBuf,
}

pub fn uid_to_hex(uid: &TUID) -> String {
    uid.iter().map(|b| format!("{:02X}", *b as u8)).collect()
}

pub fn uid_from_hex(hex: &str) -> Option<TUID> {
    if hex.len() != 32 || !hex.is_ascii() {
        return None;
    }
    let mut uid: TUID = [0; 16];
    for (i, byte) in uid.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()? as _;
    }
    Some(uid)
}

/// The shared object of a bundle: `X.vst3/Contents/<arch>-linux/X.so`, or the path
/// itself if it is a file.
pub fn binary_of(bundle: &Path) -> Result<PathBuf> {
    if bundle.is_file() {
        return Ok(bundle.to_path_buf());
    }
    let stem = bundle.file_stem().context("bundle has no name")?;
    let dir = bundle.join("Contents").join(format!("{}-linux", std::env::consts::ARCH));
    let binary = dir.join(stem).with_extension("so");
    if binary.is_file() {
        return Ok(binary);
    }
    // Some bundles are renamed after they are built: take the one object there is.
    let mut objects: Vec<PathBuf> = std::fs::read_dir(&dir)
        .with_context(|| format!("{} has no {} binary", bundle.display(), std::env::consts::ARCH))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "so"))
        .collect();
    objects.sort();
    objects.into_iter().next().with_context(|| format!("{} has no binary", bundle.display()))
}

/// Whether a bundle was built for Windows only: a single file that is a Windows
/// library, or a folder with a Windows binary and none for Linux.
pub fn is_windows(bundle: &Path) -> bool {
    if bundle.is_file() {
        use std::io::Read;
        let mut magic = [0u8; 2];
        return std::fs::File::open(bundle).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && &magic == b"MZ";
    }
    let Ok(entries) = std::fs::read_dir(bundle.join("Contents")) else { return false };
    let names: Vec<String> = entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.iter().any(|n| n.ends_with("-win")) && !names.iter().any(|n| n.ends_with("-linux"))
}

/// Refuse a Windows bundle, saying what it is, before anything tries to load it.
pub fn refuse_windows(bundle: &Path) -> Result<()> {
    if is_windows(bundle) {
        bail!("is a Windows plugin: it needs a bridge such as yabridge to run on Linux");
    }
    Ok(())
}

/// A loaded bundle. The library stays in the process for good: plugins leave threads
/// and globals behind that do not survive being unloaded.
pub struct Module {
    pub path: PathBuf,
    factory: ComPtr<IPluginFactory>,
}

impl Module {
    /// Load a bundle. This runs the plugin's own start-up code.
    #[cfg(target_os = "linux")]
    pub fn load(bundle: &Path) -> Result<Module> {
        use libloading::os::unix::Library;
        refuse_windows(bundle).with_context(|| bundle.display().to_string())?;
        let binary = binary_of(bundle)?;
        unsafe {
            let handle = Library::new(&binary).with_context(|| format!("loading {}", binary.display()))?.into_raw();
            let lib = Library::from_raw(handle);
            if let Ok(entry) = lib.get::<unsafe extern "C" fn(*mut c_void) -> bool>(b"ModuleEntry\0") {
                if !entry(handle) {
                    bail!("{} refused to start", bundle.display());
                }
            }
            let get = lib
                .get::<unsafe extern "C" fn() -> *mut IPluginFactory>(b"GetPluginFactory\0")
                .with_context(|| format!("{} is not a VST3 plugin", binary.display()))?;
            let factory = ComPtr::from_raw(get()).with_context(|| format!("{} gave no plugin factory", bundle.display()))?;
            std::mem::forget(lib);
            Ok(Module { path: bundle.to_path_buf(), factory })
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub fn load(bundle: &Path) -> Result<Module> {
        let _ = (binary_of(bundle)?, std::ptr::null_mut::<c_void>());
        bail!("plugins are only hosted on Linux so far")
    }

    /// The plugins in the bundle.
    pub fn plugins(&self) -> Vec<PluginInfo> {
        let mut out = Vec::new();
        unsafe {
            let mut factory_info: PFactoryInfo = std::mem::zeroed();
            self.factory.getFactoryInfo(&mut factory_info);
            let factory_vendor = from_chars(&factory_info.vendor);
            let factory2 = self.factory.cast::<IPluginFactory2>();
            for index in 0..self.factory.countClasses().max(0) {
                let mut info: PClassInfo = std::mem::zeroed();
                if self.factory.getClassInfo(index, &mut info) != kResultOk || from_chars(&info.category) != AUDIO_CLASS {
                    continue;
                }
                let (mut vendor, mut categories) = (String::new(), String::new());
                if let Some(factory2) = &factory2 {
                    let mut info2: PClassInfo2 = std::mem::zeroed();
                    if factory2.getClassInfo2(index, &mut info2) == kResultOk {
                        vendor = from_chars(&info2.vendor);
                        categories = from_chars(&info2.subCategories);
                    }
                }
                if vendor.is_empty() {
                    vendor = factory_vendor.clone();
                }
                out.push(PluginInfo {
                    uid: uid_to_hex(&info.cid),
                    name: from_chars(&info.name),
                    vendor,
                    instrument: categories.split('|').any(|c| c == "Instrument"),
                    path: self.path.clone(),
                });
            }
        }
        out
    }

    /// Make an object of one of the bundle's classes.
    pub(crate) fn create<I: vst3::Interface>(&self, class: &TUID) -> Option<ComPtr<I>> {
        let mut obj: *mut c_void = std::ptr::null_mut();
        unsafe {
            let result = self.factory.createInstance(class.as_ptr(), I::IID.as_ptr() as FIDString, &mut obj);
            if result != kResultOk {
                return None;
            }
            ComPtr::from_raw(obj as *mut I)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_ids_survive_hex() {
        let uid: TUID = std::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_sub(90) as _);
        let hex = uid_to_hex(&uid);
        assert_eq!(hex.len(), 32);
        assert_eq!(uid_from_hex(&hex), Some(uid));
        assert_eq!(uid_from_hex("nope"), None);
        assert_eq!(uid_from_hex(&"é".repeat(16)), None);
    }

    #[test]
    fn windows_bundles_are_told_apart() {
        let root = std::env::temp_dir().join(format!("cc-module-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["Win.vst3/Contents/x86_64-win", "Both.vst3/Contents/x86_64-win", "Both.vst3/Contents/x86_64-linux", "Empty.vst3"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("Dll.vst3"), b"MZ\x90\0rest").unwrap();
        std::fs::write(root.join("Elf.vst3"), b"\x7fELFrest").unwrap();
        for (name, windows) in [("Win", true), ("Dll", true), ("Both", false), ("Elf", false), ("Empty", false), ("Missing", false)] {
            assert_eq!(is_windows(&root.join(name).with_extension("vst3")), windows, "{name}");
        }
        let err = refuse_windows(&root.join("Dll.vst3")).unwrap_err();
        assert!(format!("{err:#}").contains("Windows plugin"), "{err:#}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
