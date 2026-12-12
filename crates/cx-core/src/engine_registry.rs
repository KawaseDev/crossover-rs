use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Detected kind of Wine / Proton / CrossOver engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineKind {
    CrossOver,
    Proton,
    CustomWine,
    GamePortingToolkit,
}

impl EngineKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::CrossOver => "CrossOver Wine",
            Self::Proton => "Proton / Custom Proton",
            Self::CustomWine => "Custom Wine",
            Self::GamePortingToolkit => "Game Porting Toolkit",
        }
    }
}

/// A user-registered custom Wine, Proton, GE-Proton, or GPTK engine profile that can be
/// assigned globally or per-bottle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomEngineProfile {
    pub id: String,
    pub name: String,
    pub kind: EngineKind,
    pub root_path: PathBuf,
    pub wineloader: PathBuf,
    pub wineserver: PathBuf,
    pub winewrapper: Option<PathBuf>,
    pub dll_paths_64: Vec<PathBuf>,
    pub dll_paths_32: Vec<PathBuf>,
    pub lib64_path: Option<PathBuf>,
    pub version: String,
}

impl CustomEngineProfile {
    /// Inspect an arbitrary folder or `.app` bundle and auto-detect CrossOver, Proton
    /// (`files/bin/wine64`), Wine-TKG, or Game Porting Toolkit layouts.
    pub fn inspect_directory(input_path: &Path) -> Result<Self> {
        if !input_path.exists() {
            return Err(anyhow!(
                "Engine path does not exist: {}",
                input_path.display()
            ));
        }

        // Unwrap macOS `.app` bundles automatically
        let root = if input_path.extension().and_then(|e| e.to_str()) == Some("app") {
            let cx = input_path.join("Contents/SharedSupport/CrossOver");
            let whisky = input_path.join("Contents/Resources/wine");
            let shared_wine = input_path.join("Contents/SharedSupport/wine");
            if cx.is_dir() {
                cx
            } else if whisky.is_dir() {
                whisky
            } else if shared_wine.is_dir() {
                shared_wine
            } else {
                input_path.to_path_buf()
            }
        } else {
            input_path.to_path_buf()
        };

        // 1. CrossOver layout (`bin/wineloader` or `CrossOver-Hosted Application/wineloader`)
        let cx_bin = if root.join("bin/wineloader").is_file() {
            Some(root.join("bin"))
        } else if root.join("CrossOver-Hosted Application/wineloader").is_file() {
            Some(root.join("CrossOver-Hosted Application"))
        } else {
            None
        };

        if let Some(bin_dir) = cx_bin {
            let wineloader = bin_dir.join("wineloader");
            let wineserver = bin_dir.join("wineserver");
            let winewrapper = root
                .join("lib/wine/x86_64-windows/winewrapper.exe")
                .is_file()
                .then(|| root.join("lib/wine/x86_64-windows/winewrapper.exe"));
            let mut dll64 = Vec::new();
            let mut dll32 = Vec::new();
            for p in [
                root.join("lib/wine/x86_64-windows"),
                root.join("lib/wine/i386-windows"),
                root.join("lib/wine"),
            ] {
                if p.is_dir() {
                    dll64.push(p);
                }
            }
            for p in [root.join("lib/wine/i386-windows"), root.join("lib/wine")] {
                if p.is_dir() {
                    dll32.push(p);
                }
            }
            let lib64_path = root.join("lib64").is_dir().then(|| root.join("lib64"));
            let version = probe_loader_version(&wineloader);
            let name = derive_engine_name(input_path, &version, EngineKind::CrossOver);
            return Ok(Self {
                id: format!("engine-{}", uuid::Uuid::new_v4().simple()),
                name,
                kind: EngineKind::CrossOver,
                root_path: root,
                wineloader,
                wineserver,
                winewrapper,
                dll_paths_64: dll64,
                dll_paths_32: dll32,
                lib64_path,
                version,
            });
        }

        // 2. Proton / GE-Proton / Proton-CachyOS layout (`files/bin/wine64` or `files/bin/wine` or `dist/bin/wine`)
        let proton_base = if root.join("files/bin").is_dir() {
            Some(root.join("files"))
        } else if root.join("dist/bin").is_dir() {
            Some(root.join("dist"))
        } else {
            None
        };

        if let Some(pbase) = proton_base {
            let bin_dir = pbase.join("bin");
            let wineloader = pick_first_file(&[
                bin_dir.join("wine64"),
                bin_dir.join("wine"),
                bin_dir.join("wineloader"),
            ])
            .ok_or_else(|| {
                anyhow!(
                    "Proton directory {} has no wine/wine64 binary in {}",
                    root.display(),
                    bin_dir.display()
                )
            })?;
            let wineserver = pick_first_file(&[bin_dir.join("wineserver")]).ok_or_else(|| {
                anyhow!("Proton directory {} is missing wineserver", root.display())
            })?;

            let mut dll64 = Vec::new();
            let mut dll32 = Vec::new();
            for p in [
                pbase.join("lib64/wine/x86_64-windows"),
                pbase.join("lib64/wine/x86_64-unix"),
                pbase.join("lib64/wine"),
                pbase.join("lib/wine/x86_64-windows"),
                pbase.join("lib/wine/i386-windows"),
                pbase.join("lib/wine"),
                pbase.join("lib64/wine/vkd3d-proton"),
                pbase.join("lib64/wine/dxvk"),
            ] {
                if p.is_dir() {
                    dll64.push(p);
                }
            }
            for p in [
                pbase.join("lib/wine/i386-windows"),
                pbase.join("lib/wine/i386-unix"),
                pbase.join("lib/wine"),
            ] {
                if p.is_dir() {
                    dll32.push(p);
                }
            }
            let lib64_path = pbase.join("lib64").is_dir().then(|| pbase.join("lib64"));
            let version = probe_loader_version(&wineloader);
            let name = derive_engine_name(input_path, &version, EngineKind::Proton);
            return Ok(Self {
                id: format!("engine-{}", uuid::Uuid::new_v4().simple()),
                name,
                kind: EngineKind::Proton,
                root_path: root,
                wineloader,
                wineserver,
                winewrapper: None,
                dll_paths_64: dll64,
                dll_paths_32: dll32,
                lib64_path,
                version,
            });
        }

        // 3. Vanilla / Custom Wine / Wine-TKG / Game Porting Toolkit layout (`bin/wine64` or `bin/wine`)
        let bin_dir = if root.join("bin").is_dir() {
            root.join("bin")
        } else {
            root.clone()
        };
        let wineloader = pick_first_file(&[
            bin_dir.join("wine64"),
            bin_dir.join("wine"),
            bin_dir.join("wineloader"),
        ])
        .ok_or_else(|| {
            anyhow!(
                "No Wine/Proton loader found in {}. Expected bin/wineloader, bin/wine64, bin/wine, or files/bin/wine.",
                root.display()
            )
        })?;
        let wineserver = pick_first_file(&[bin_dir.join("wineserver")]).ok_or_else(|| {
            anyhow!(
                "Found {} but missing wineserver in {}",
                wineloader.display(),
                bin_dir.display()
            )
        })?;

        let has_gptk = root
            .join("lib/external/D3DMetal.framework")
            .exists()
            || root
                .join("lib64/apple_gptk/external/libd3dshared.dylib")
                .exists();
        let kind = if has_gptk {
            EngineKind::GamePortingToolkit
        } else {
            EngineKind::CustomWine
        };

        let mut dll64 = Vec::new();
        let mut dll32 = Vec::new();
        for p in [
            root.join("lib/wine/x86_64-windows"),
            root.join("lib/wine/i386-windows"),
            root.join("lib/wine"),
            root.join("lib64/wine/x86_64-windows"),
            root.join("lib64/wine"),
        ] {
            if p.is_dir() {
                dll64.push(p);
            }
        }
        for p in [root.join("lib/wine/i386-windows"), root.join("lib/wine")] {
            if p.is_dir() {
                dll32.push(p);
            }
        }
        let lib64_path = if root.join("lib64").is_dir() {
            Some(root.join("lib64"))
        } else if root.join("lib").is_dir() {
            Some(root.join("lib"))
        } else {
            None
        };
        let version = probe_loader_version(&wineloader);
        let name = derive_engine_name(input_path, &version, kind);

        Ok(Self {
            id: format!("engine-{}", uuid::Uuid::new_v4().simple()),
            name,
            kind,
            root_path: root,
            wineloader,
            wineserver,
            winewrapper: None,
            dll_paths_64: dll64,
            dll_paths_32: dll32,
            lib64_path,
            version,
        })
    }

    pub fn dll_path_string(&self, is_64bit: bool) -> String {
        let paths = if is_64bit {
            &self.dll_paths_64
        } else {
            &self.dll_paths_32
        };
        paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(":")
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.wineloader
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.root_path.join("bin"))
    }
}

fn pick_first_file(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.is_file()).cloned()
}

fn probe_loader_version(loader: &Path) -> String {
    Command::new(loader)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Custom Wine".to_string())
}

fn derive_engine_name(input_path: &Path, version: &str, kind: EngineKind) -> String {
    if let Some(stem) = input_path.file_stem().and_then(|s| s.to_str()) {
        let clean = stem.trim();
        if !clean.is_empty() && clean != "CrossOver" && clean != "wine" {
            return clean.to_string();
        }
    }
    if !version.is_empty() && version != "Custom Wine" {
        format!("{} ({})", kind.display_name(), version)
    } else {
        kind.display_name().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn detects_proton_and_custom_wine_layouts() {
        let tmp = std::env::temp_dir().join(format!("cx-engine-reg-{}", uuid::Uuid::new_v4()));
        let proton_dir = tmp.join("GE-Proton10-4");
        fs::create_dir_all(proton_dir.join("files/bin")).unwrap();
        fs::create_dir_all(proton_dir.join("files/lib64/wine/x86_64-windows")).unwrap();
        fs::create_dir_all(proton_dir.join("files/lib/wine/i386-windows")).unwrap();
        fs::write(proton_dir.join("files/bin/wine64"), b"#!/bin/sh\necho proton-10.0\n").unwrap();
        fs::write(proton_dir.join("files/bin/wineserver"), b"#!/bin/sh\n").unwrap();

        let prof = CustomEngineProfile::inspect_directory(&proton_dir).unwrap();
        assert_eq!(prof.kind, EngineKind::Proton);
        assert_eq!(prof.name, "GE-Proton10-4");
        assert!(prof.dll_path_string(true).contains("x86_64-windows"));
        assert!(prof.winewrapper.is_none());

        let wine_dir = tmp.join("Wine-TKG-11");
        fs::create_dir_all(wine_dir.join("bin")).unwrap();
        fs::create_dir_all(wine_dir.join("lib/wine/x86_64-windows")).unwrap();
        fs::write(wine_dir.join("bin/wine"), b"#!/bin/sh\necho wine-11.0\n").unwrap();
        fs::write(wine_dir.join("bin/wineserver"), b"#!/bin/sh\n").unwrap();

        let prof2 = CustomEngineProfile::inspect_directory(&wine_dir).unwrap();
        assert_eq!(prof2.kind, EngineKind::CustomWine);
        assert_eq!(prof2.name, "Wine-TKG-11");

        let _ = fs::remove_dir_all(&tmp);
    }
}
