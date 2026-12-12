use std::env;
use std::path::{Path, PathBuf};

/// Discovered paths to the open-source Wine / DXVK / DXMT / GPTK / MoltenVK engine
/// (reused from an installed CrossOver.app or configured CX_ROOT).
#[derive(Debug, Clone)]
pub struct EnginePaths {
    pub cx_root: PathBuf,
    pub app_resources: Option<PathBuf>,
}

impl EnginePaths {
    /// Discover `$CX_ROOT` in priority order:
    /// 1. Explicit user override
    /// 2. `CX_ROOT` environment variable
    /// 3. Bundled inside our own `.app/Contents/SharedSupport/CrossOver`
    /// 4. `~/Applications/CrossOver.app/Contents/SharedSupport/CrossOver`
    /// 5. `/Applications/CrossOver.app/Contents/SharedSupport/CrossOver`
    /// 6. `~/Downloads/CrossOver.app/Contents/SharedSupport/CrossOver`
    pub fn discover(override_root: Option<&Path>) -> Option<Self> {
        let mut candidates: Vec<PathBuf> = Vec::new();

        if let Some(p) = override_root {
            candidates.push(p.to_path_buf());
        }
        if let Ok(env_root) = env::var("CX_ROOT") {
            if !env_root.trim().is_empty() {
                candidates.push(PathBuf::from(env_root));
            }
        }
        if let Ok(exe) = env::current_exe() {
            if let Some(contents) = exe.parent().and_then(|p| p.parent()) {
                candidates.push(contents.join("SharedSupport/CrossOver"));
            }
        }
        if let Some(home) = home_dir() {
            candidates.push(
                home.join("Applications/CrossOver.app/Contents/SharedSupport/CrossOver"),
            );
        }
        candidates.push(PathBuf::from(
            "/Applications/CrossOver.app/Contents/SharedSupport/CrossOver",
        ));
        if let Some(home) = home_dir() {
            candidates.push(
                home.join("Downloads/CrossOver.app/Contents/SharedSupport/CrossOver"),
            );
        }

        for root in candidates {
            if Self::is_valid_engine_root(&root) {
                let app_resources = root
                    .parent()
                    .and_then(|p| p.parent())
                    .map(|contents| contents.join("Resources"))
                    .filter(|r| r.is_dir());
                return Some(Self {
                    cx_root: root,
                    app_resources,
                });
            }
        }
        None
    }

    pub fn is_valid_engine_root(root: &Path) -> bool {
        root.join("bin/wineloader").is_file()
            || root.join("CrossOver-Hosted Application/wineloader").is_file()
    }

    pub fn bin_dir(&self) -> PathBuf {
        let bin = self.cx_root.join("bin");
        if bin.exists() {
            bin
        } else {
            self.cx_root.join("CrossOver-Hosted Application")
        }
    }

    pub fn wineloader(&self) -> PathBuf {
        self.bin_dir().join("wineloader")
    }

    pub fn wineserver(&self) -> PathBuf {
        self.bin_dir().join("wineserver")
    }

    pub fn winewrapper(&self) -> PathBuf {
        self.cx_root
            .join("lib/wine/x86_64-windows/winewrapper.exe")
    }

    pub fn wine_dll_path(&self, is_64bit: bool) -> String {
        let lib_wine = self.cx_root.join("lib/wine");
        if is_64bit {
            format!(
                "{}:{}:{}",
                lib_wine.join("x86_64-windows").display(),
                lib_wine.join("i386-windows").display(),
                lib_wine.display()
            )
        } else {
            format!(
                "{}:{}",
                lib_wine.join("i386-windows").display(),
                lib_wine.display()
            )
        }
    }

    pub fn gptk_libd3dshared(&self) -> PathBuf {
        self.cx_root
            .join("lib64/apple_gptk/external/libd3dshared.dylib")
    }

    pub fn gstreamer_plugins(&self) -> PathBuf {
        self.cx_root.join("lib64/gstreamer-1.0")
    }

    pub fn bottle_data_dir(&self) -> PathBuf {
        self.cx_root.join("share/crossover/bottle_data")
    }

    pub fn crossover_inf(&self) -> PathBuf {
        self.bottle_data_dir().join("crossover.inf")
    }

    pub fn default_cxbottle_conf(&self) -> PathBuf {
        self.bottle_data_dir().join("cxbottle.conf")
    }

    pub fn crossover_conf(&self) -> PathBuf {
        self.cx_root.join("etc/CrossOver.conf")
    }

    pub fn crossover_tie(&self) -> PathBuf {
        self.cx_root.join("share/crossover/data/crossover.tie")
    }

    pub fn unknown_tie(&self) -> PathBuf {
        self.cx_root.join("share/crossover/data/unknown.tie")
    }

    pub fn license_txt(&self) -> PathBuf {
        self.cx_root.join("license.txt")
    }

    pub fn has_d3dmetal(&self) -> bool {
        self.cx_root
            .join("lib64/apple_gptk/wine/x86_64-windows/d3d11.dll")
            .exists()
    }

    pub fn has_dxmt(&self) -> bool {
        self.cx_root.join("lib/dxmt/x86_64-windows/d3d11.dll").exists()
    }

    pub fn has_dxvk(&self) -> bool {
        self.cx_root.join("lib/dxvk/x86_64-windows/d3d11.dll").exists()
    }

    pub fn build_timestamp(&self) -> String {
        if let Ok(ini) = crate::ini::CxIni::load(&self.crossover_conf()) {
            if let Some(ts) = ini.get("CrossOver", "BuildTimestamp") {
                if !ts.is_empty() {
                    return ts.to_string();
                }
            }
        }
        "20260715T103801Z".to_string()
    }

    pub fn product_version(&self) -> String {
        if let Ok(ini) = crate::ini::CxIni::load(&self.crossover_conf()) {
            if let Some(v) = ini.get("CrossOver", "ProductVersion") {
                if !v.is_empty() {
                    return v.to_string();
                }
            }
        }
        "26.3.0.39832".to_string()
    }
}

/// User-level directories matching CrossOver's exact macOS layout.
#[derive(Debug, Clone)]
pub struct UserPaths {
    pub home: PathBuf,
    pub cx_home: PathBuf,
    pub bottles_dir: PathBuf,
    pub managed_bottles_dirs: Vec<PathBuf>,
    pub programs_dir: PathBuf,
    pub tie_dir: PathBuf,
    pub installer_cache_dir: PathBuf,
    pub logs_dir: PathBuf,
}

impl UserPaths {
    pub fn from_prefs(prefs: &crate::prefs::AppPreferences) -> Self {
        let home = home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
        let cx_home = home.join("Library/Application Support/CrossOver");
        let bottles_dir = prefs
            .bottle_dir
            .clone()
            .unwrap_or_else(|| cx_home.join("Bottles"));
        let programs_dir = prefs
            .programs_dir
            .clone()
            .unwrap_or_else(|| home.join("Applications/CrossOver"));
        let tie_dir = cx_home.join("tie");
        let installer_cache_dir = home.join("Library/Caches/com.codeweavers.CrossOver/Installers");
        let logs_dir = home.join("Library/Logs");
        let managed_bottles_dirs = vec![PathBuf::from(
            "/Library/Application Support/CrossOver/Bottles",
        )];

        Self {
            home,
            cx_home,
            bottles_dir,
            managed_bottles_dirs,
            programs_dir,
            tie_dir,
            installer_cache_dir,
            logs_dir,
        }
    }

    pub fn default_bottle_symlink(&self) -> PathBuf {
        self.bottles_dir.join("default")
    }

    pub fn gstreamer_registry(&self) -> PathBuf {
        self.cx_home.join("gstreamer-1.0-registry.x86_64.bin")
    }

    pub fn optiscaler_dir(&self) -> PathBuf {
        self.cx_home.join("OptiScaler")
    }

    pub fn prefs_file() -> PathBuf {
        let home = home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
        home.join("Library/Preferences/com.crossover-rs.CrossOver.json")
    }

    pub fn legacy_crossover_plist() -> PathBuf {
        let home = home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
        home.join("Library/Preferences/com.codeweavers.CrossOver.plist")
    }
}

pub fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}
