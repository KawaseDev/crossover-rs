use anyhow::{Context, Result, anyhow};
use cx_core::{
    AppPreferences, BottleInfo, BottleSettings, BottleTemplate, ControlPanelEntry, CxIni,
    GraphicsBackend, VulkanBackend, registry, validate_bottle_name,
};
use std::fs;
use std::os::unix::fs as unix_fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::runtime::WineEngine;

const INIT_DLL_OVERRIDES: &str =
    "advpack=b;atl=b;oleaut32=b;rpcrt4=b;shdocvw=b;*iexplore.exe=b";

const MANAGED_ENV_KEYS: &[&str] = &[
    "CX_GRAPHICS_BACKEND",
    "CX_LIBVULKAN",
    "D3DM_ENABLE_METALFX",
    "DXMT_ENABLE_NVEXT",
    "WINEMSYNC",
    "WINEESYNC",
    "IS_PREVIEW",
];

impl WineEngine {
    /// Discover all private and published bottles, sorted with private before published,
    /// default bottle first, then case-insensitive alphabetical.
    pub fn list_bottles(&self, prefs: &AppPreferences) -> Vec<BottleInfo> {
        let bottles_dir = prefs
            .bottle_dir
            .as_deref()
            .unwrap_or(&self.user.bottles_dir);

        let default_name = read_default_bottle_name(&bottles_dir.join("default"));
        let mut bottles = Vec::new();

        // Scan private bottles
        self.scan_bottles_dir(bottles_dir, false, default_name.as_deref(), &mut bottles);

        // Scan published / managed bottles
        for managed_dir in &self.user.managed_bottles_dirs {
            if managed_dir != bottles_dir {
                self.scan_bottles_dir(managed_dir, true, None, &mut bottles);
            }
        }

        bottles.sort_by(|a, b| {
            a.is_published
                .cmp(&b.is_published)
                .then_with(|| b.settings.is_default.cmp(&a.settings.is_default))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        bottles
    }

    fn scan_bottles_dir(
        &self,
        dir: &Path,
        is_published: bool,
        default_name: Option<&str>,
        out: &mut Vec<BottleInfo>,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if name == "default" || name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if !is_valid_bottle_dir(&path) {
                continue;
            }
            if let Ok(info) = self.load_bottle(name, &path, is_published, default_name) {
                out.push(info);
            }
        }
    }

    /// Load metadata, settings, running state, launchers, control panels, and installed software
    /// for a single bottle directory.
    pub fn load_bottle(
        &self,
        name: &str,
        path: &Path,
        is_published: bool,
        default_name: Option<&str>,
    ) -> Result<BottleInfo> {
        if !path.is_dir() {
            return Err(anyhow!("Bottle directory does not exist: {}", path.display()));
        }

        let conf_path = path.join("cxbottle.conf");
        let ini = if conf_path.is_file() {
            CxIni::load(&conf_path).unwrap_or_default()
        } else {
            CxIni::default()
        };

        let bottle_id = ini.get("Bottle", "BottleID").unwrap_or("").to_string();
        let version = ini.get("Bottle", "Version").unwrap_or("").to_string();
        let timestamp = ini.get("Bottle", "Timestamp").unwrap_or("").to_string();
        let description = ini.get("Bottle", "Description").unwrap_or("").to_string();
        let creator_appid = ini
            .get("Bottle", "CreatorAppID")
            .or_else(|| ini.get("Bottle", "Creator"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let reg_arch = registry::read_wine_arch(path);
        let template_from_conf = ini.get("Bottle", "Template").and_then(BottleTemplate::from_id);

        let wine_arch = ini
            .get("Bottle", "WineArch")
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .or(reg_arch)
            .or_else(|| template_from_conf.map(|t| t.wine_arch().to_string()))
            .unwrap_or_else(|| "win64".to_string());

        let is_32bit = wine_arch.eq_ignore_ascii_case("win32");

        let template = template_from_conf.unwrap_or_else(|| {
            if let Some(wv) = ini.get("Bottle", "WindowsVersion") {
                template_from_winver(wv, !is_32bit)
            } else if is_32bit {
                BottleTemplate::Win10
            } else {
                BottleTemplate::Win10_64
            }
        });

        let engine_ts = self.engine.build_timestamp();
        let needs_upgrade = !timestamp.is_empty() && timestamp.as_str() < engine_ts.as_str();

        let graphics =
            GraphicsBackend::from_env_value(ini.get("EnvironmentVariables", "CX_GRAPHICS_BACKEND"));
        let vulkan =
            VulkanBackend::from_env_value(ini.get("EnvironmentVariables", "CX_LIBVULKAN"));
        let dlss = ini
            .get("EnvironmentVariables", "D3DM_ENABLE_METALFX")
            .map(is_truthy)
            .unwrap_or(false)
            || ini
                .get("EnvironmentVariables", "DXMT_ENABLE_NVEXT")
                .map(is_truthy)
                .unwrap_or(false);
        let metal_hud = ini
            .get("EnvironmentVariables", "MTL_HUD_ENABLED")
            .map(is_truthy)
            .unwrap_or(false);
        let fsr4_enabled = ini
            .get("OptiScaler", "Enabled")
            .map(is_truthy)
            .unwrap_or(false)
            || ini
                .get("EnvironmentVariables", "PROTON_FSR4_UPGRADE")
                .map(is_truthy)
                .unwrap_or(false);
        let optiscaler = cx_core::OptiScalerConfig {
            enabled: fsr4_enabled,
            proxy_dll: ini
                .get("OptiScaler", "ProxyDll")
                .map(cx_core::ProxyDllName::from_name)
                .unwrap_or(cx_core::ProxyDllName::Version),
            fsr4_mode: ini
                .get("OptiScaler", "Mode")
                .map(cx_core::Fsr4Mode::from_id)
                .unwrap_or(cx_core::Fsr4Mode::Fsr41Int8),
            fsr4_preset: ini
                .get("OptiScaler", "Preset")
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(0)
                .min(5),
            enable_overlay: ini
                .get("OptiScaler", "Overlay")
                .map(is_truthy)
                .unwrap_or(true),
            shortcut_vk: ini
                .get("OptiScaler", "ShortcutVk")
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(0x2D),
            frame_gen: ini
                .get("OptiScaler", "FrameGen")
                .map(cx_core::FrameGenMode::from_ini)
                .unwrap_or(cx_core::FrameGenMode::Disabled),
            spoof_dxgi: ini
                .get("OptiScaler", "SpoofDxgi")
                .map(is_truthy)
                .unwrap_or(true),
            enable_fsr4_upgrade_env: ini
                .get("OptiScaler", "Fsr4UpgradeEnv")
                .map(is_truthy)
                .unwrap_or(true),
            fsr4_watermark: ini
                .get("OptiScaler", "Watermark")
                .map(is_truthy)
                .unwrap_or(false),
            custom_fsr4_dll: ini
                .get("OptiScaler", "CustomDll")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
        };
        let custom_engine_id = ini
            .get("Wine", "EngineID")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let custom_engine_root = ini
            .get("Wine", "EngineRoot")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let msync = ini
            .get("EnvironmentVariables", "WINEMSYNC")
            .map(is_truthy)
            .unwrap_or(false);
        let preview = ini
            .get("EnvironmentVariables", "IS_PREVIEW")
            .map(is_truthy)
            .unwrap_or(false);
        let high_resolution = registry::read_retina_mode(path);
        let is_default = !is_published && default_name == Some(name);

        let custom_env: Vec<(String, String)> = ini
            .section_entries("EnvironmentVariables")
            .into_iter()
            .filter(|(k, _)| !MANAGED_ENV_KEYS.contains(&k.as_str()))
            .collect();

        let settings = BottleSettings {
            graphics,
            vulkan,
            dlss,
            fsr4_enabled,
            metal_hud,
            msync,
            high_resolution,
            preview,
            is_default,
            description,
            custom_engine_id,
            custom_engine_root,
            optiscaler,
            custom_env,
        };

        let is_running = self.is_bottle_running(path, !is_32bit);
        let launchers = self.load_bottle_launchers(name, path);
        let control_panels = ControlPanelEntry::standard_items();
        let installed_software = registry::list_installed_software(path);

        Ok(BottleInfo {
            name: name.to_string(),
            path: path.to_path_buf(),
            bottle_id,
            template,
            wine_arch,
            version,
            timestamp,
            is_published,
            is_32bit,
            needs_upgrade,
            is_running,
            is_busy: false,
            status: if is_running {
                "Running".into()
            } else {
                String::new()
            },
            creator_appid,
            settings,
            launchers,
            control_panels,
            installed_software,
        })
    }

    /// Check whether a bottle's `wineserver` is currently active (`wineserver -k0` exits 0).
    pub fn is_bottle_running(&self, bottle_dir: &Path, is_64bit: bool) -> bool {
        if !self.engine.wineserver().is_file() {
            return false;
        }
        self.run_wineserver(bottle_dir, is_64bit, &["-k0"])
            .map(|status| status.success())
            .unwrap_or(false)
    }

    /// Create and initialize a brand-new bottle directly via Wine (`rundll32 setupapi.dll`).
    pub fn create_bottle(
        &self,
        name: &str,
        template: BottleTemplate,
        description: Option<&str>,
        extra_env: &[(String, String)],
        progress: &mut dyn FnMut(&str),
    ) -> Result<BottleInfo> {
        let name = name.trim();
        validate_bottle_name(name).map_err(|e| anyhow!(e))?;

        fs::create_dir_all(&self.user.bottles_dir).with_context(|| {
            format!(
                "creating bottles directory {}",
                self.user.bottles_dir.display()
            )
        })?;

        let bottle_dir = self.user.bottles_dir.join(name);
        if bottle_dir.exists() {
            return Err(anyhow!("A bottle named '{}' already exists.", name));
        }

        progress("Creating bottle directory...");
        // Do NOT pre-create `dosdevices/` before Wine runs — Wine checks for the absence
        // of `dosdevices/` to trigger first-time creation of `c: -> ../drive_c` and `z: -> /`.
        fs::create_dir_all(&bottle_dir)
            .with_context(|| format!("creating {}", bottle_dir.display()))?;

        // Seed cxbottle.conf from engine template if available
        let conf_dest = bottle_dir.join("cxbottle.conf");
        let default_conf = self.engine.default_cxbottle_conf();
        let mut ini = if default_conf.is_file() {
            CxIni::load(&default_conf).unwrap_or_default()
        } else {
            CxIni::default()
        };

        let bottle_id = Uuid::new_v4().to_string();
        ini.set("Bottle", "BottleID", &bottle_id);
        ini.set("Bottle", "Version", &self.engine.product_version());
        ini.set("Bottle", "Timestamp", &self.engine.build_timestamp());
        ini.set("Bottle", "Encoding", "UTF-8");
        ini.set("Bottle", "Template", template.id());
        ini.set("Bottle", "WindowsVersion", template.winver());
        ini.set("Bottle", "Description", description.unwrap_or(""));
        ini.set("Bottle", "MenuRoot", "/Windows Applications");
        ini.set("Bottle", "MenuStrip", "1");
        ini.set("Bottle", "MenuMode", "ignore");
        ini.set("Bottle", "AssocMode", "ignore");
        ini.set("Bottle", "WineArch", template.wine_arch());

        ini.set("EnvironmentVariables", "WINEMSYNC", "1");
        for (k, v) in extra_env {
            if k != "CX_BOTTLE" && k != "WINEPREFIX" {
                ini.set("EnvironmentVariables", k, v);
            }
        }
        ini.save(&conf_dest)?;

        // Write stub system.reg with #arch header so Wine initializes with the right architecture
        let stub_reg = format!("WINE REGISTRY Version 2\n#arch={}\n", template.wine_arch());
        fs::write(bottle_dir.join("system.reg"), stub_reg)
            .context("writing stub system.reg")?;

        progress("Initializing Windows registry and system files...");
        let inf_path = self.engine.crossover_inf();
        let inf_path_str = inf_path.to_string_lossy().into_owned();
        let init_env = vec![
            ("WINEDLLOVERRIDES".to_string(), INIT_DLL_OVERRIDES.to_string()),
            ("CX_WINDOWS_VERSION".to_string(), template.winver().to_string()),
        ];

        let output = self
            .run_wl_app(
                name,
                &bottle_dir,
                template.is_64bit(),
                "rundll32.exe",
                &[
                    "setupapi.dll,InstallHinfSection",
                    template.inf_install_section(),
                    "128",
                    &inf_path_str,
                ],
                &init_env,
                true,
            )
            .context("running Wine prefix initialization")?;

        if output.status_code != 0 {
            let _ = fs::remove_dir_all(&bottle_dir);
            return Err(anyhow!(
                "Failed to initialize bottle '{}' (exit {}): {}",
                name,
                output.status_code,
                output.stderr.trim()
            ));
        }

        // Ensure standard dosdevices symlinks exist, including y: -> $HOME
        let dosdevices = bottle_dir.join("dosdevices");
        let _ = fs::create_dir_all(&dosdevices);
        let y_drive = dosdevices.join("y:");
        if fs::symlink_metadata(&y_drive).is_err() {
            let _ = unix_fs::symlink(&self.user.home, &y_drive);
        }

        progress("Finalizing Wine services...");
        let _ = self.run_wineserver(&bottle_dir, template.is_64bit(), &["-w"]);

        // Set as default bottle if no default symlink exists yet
        let default_link = self.user.default_bottle_symlink();
        if fs::symlink_metadata(&default_link).is_err() {
            self.set_default_bottle(name)?;
        }

        progress("Bottle ready.");
        let default_name = read_default_bottle_name(&default_link);
        self.load_bottle(name, &bottle_dir, false, default_name.as_deref())
    }

    /// Duplicate an existing bottle to a new name with a fresh `BottleID`.
    pub fn duplicate_bottle(&self, src: &BottleInfo, new_name: &str) -> Result<BottleInfo> {
        let new_name = new_name.trim();
        validate_bottle_name(new_name).map_err(|e| anyhow!(e))?;

        let dest_dir = self.user.bottles_dir.join(new_name);
        if dest_dir.exists() {
            return Err(anyhow!("A bottle named '{}' already exists.", new_name));
        }

        let _ = self.quit_bottle(src);

        copy_bottle_tree(&src.path, &dest_dir)
            .with_context(|| format!("copying bottle '{}' to '{}'", src.name, new_name))?;

        // Generate a fresh BottleID in the duplicate's cxbottle.conf
        let conf_path = dest_dir.join("cxbottle.conf");
        let mut ini = if conf_path.is_file() {
            CxIni::load(&conf_path).unwrap_or_default()
        } else {
            CxIni::default()
        };
        ini.set("Bottle", "BottleID", &Uuid::new_v4().to_string());
        ini.save(&conf_path)?;

        // Refresh symbolic links inside the duplicated bottle when wineloader is available
        if self.engine.wineloader().is_file() {
            let _ = self.run_wl_app(
                new_name,
                &dest_dir,
                !src.is_32bit,
                "rundll32.exe",
                &["shell32.dll,wine_update_symbolic_links"],
                &[],
                true,
            );
            let _ = self.run_wineserver(&dest_dir, !src.is_32bit, &["-w"]);
        }

        let default_name = read_default_bottle_name(&self.user.default_bottle_symlink());
        self.load_bottle(new_name, &dest_dir, false, default_name.as_deref())
    }

    /// Rename a private bottle, updating the `default` symlink and Programs folder if applicable.
    pub fn rename_bottle(&self, bottle: &BottleInfo, new_name: &str) -> Result<PathBuf> {
        let new_name = new_name.trim();
        validate_bottle_name(new_name).map_err(|e| anyhow!(e))?;
        if bottle.is_published {
            return Err(anyhow!("Cannot rename a published bottle."));
        }

        let parent = bottle
            .path
            .parent()
            .unwrap_or(&self.user.bottles_dir);
        let new_path = parent.join(new_name);
        if new_path.exists() {
            return Err(anyhow!("A bottle named '{}' already exists.", new_name));
        }

        let _ = self.quit_bottle(bottle);

        fs::rename(&bottle.path, &new_path).with_context(|| {
            format!(
                "renaming bottle '{}' to '{}'",
                bottle.path.display(),
                new_path.display()
            )
        })?;

        // Update default symlink if it pointed to the old name
        let default_link = self.user.default_bottle_symlink();
        if read_default_bottle_name(&default_link).as_deref() == Some(bottle.name.as_str()) {
            let _ = self.set_default_bottle(new_name);
        }

        // Rename Programs folder subfolder if present
        let old_prog = self.user.programs_dir.join(&bottle.name);
        let new_prog = self.user.programs_dir.join(new_name);
        if old_prog.is_dir() && !new_prog.exists() {
            let _ = fs::rename(&old_prog, &new_prog);
        }

        Ok(new_path)
    }

    /// Force-quit and permanently delete a bottle, its default symlink (if pointing to it),
    /// and its macOS Programs folder.
    pub fn delete_bottle(&self, bottle: &BottleInfo) -> Result<()> {
        if bottle.is_published {
            return Err(anyhow!("Cannot delete a published bottle."));
        }

        let _ = self.force_quit_bottle(bottle);

        if bottle.path.exists() {
            fs::remove_dir_all(&bottle.path)
                .with_context(|| format!("deleting bottle {}", bottle.path.display()))?;
        }

        let default_link = self.user.default_bottle_symlink();
        if read_default_bottle_name(&default_link).as_deref() == Some(bottle.name.as_str()) {
            let _ = fs::remove_file(&default_link);
        }

        let prog_dir = self.user.programs_dir.join(&bottle.name);
        if prog_dir.exists() {
            let _ = fs::remove_dir_all(&prog_dir);
        }

        Ok(())
    }

    /// Gracefully shut down a running bottle via `wineboot.exe` and wait up to 5 seconds.
    pub fn quit_bottle(&self, bottle: &BottleInfo) -> Result<()> {
        if !self.is_bottle_running(&bottle.path, !bottle.is_32bit) {
            return Ok(());
        }

        let _ = self.run_wl_app(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            "wineboot.exe",
            &["--end-session", "--shutdown", "--force", "--kill"],
            &[],
            false,
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !self.is_bottle_running(&bottle.path, !bottle.is_32bit) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(150));
        }

        let _ = self.force_quit_bottle(bottle);
        Ok(())
    }

    /// Immediately terminate all processes in a bottle via `wineserver -k`.
    pub fn force_quit_bottle(&self, bottle: &BottleInfo) -> Result<()> {
        if !self.engine.wineserver().is_file() {
            return Ok(());
        }
        let _ = self.run_wineserver(&bottle.path, !bottle.is_32bit, &["-k"]);
        Ok(())
    }

    /// Simulate a Windows reboot in the bottle via `wineboot.exe --restart`.
    pub fn simulate_reboot(&self, bottle: &BottleInfo) -> Result<()> {
        self.run_wl_app(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            "wineboot.exe",
            &["--restart"],
            &[],
            true,
        )?;
        Ok(())
    }

    /// Repair / upgrade a bottle by updating its timestamp and re-running `crossover.inf`
    /// and symbolic link updates.
    pub fn repair_bottle(&self, bottle: &BottleInfo) -> Result<()> {
        let conf_path = bottle.path.join("cxbottle.conf");
        let mut ini = if conf_path.is_file() {
            CxIni::load(&conf_path).unwrap_or_default()
        } else {
            CxIni::default()
        };
        ini.set("Bottle", "Timestamp", &self.engine.build_timestamp());
        ini.set("Bottle", "Version", &self.engine.product_version());
        ini.save(&conf_path)?;

        let inf_path = self.engine.crossover_inf();
        let inf_path_str = inf_path.to_string_lossy().into_owned();
        let init_env = vec![("WINEDLLOVERRIDES".to_string(), INIT_DLL_OVERRIDES.to_string())];

        let output = self.run_wl_app(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            "rundll32.exe",
            &[
                "setupapi.dll,InstallHinfSection",
                bottle.template.inf_install_section(),
                "128",
                &inf_path_str,
            ],
            &init_env,
            true,
        )?;
        if output.status_code != 0 {
            return Err(anyhow!(
                "Bottle repair failed (exit {}): {}",
                output.status_code,
                output.stderr.trim()
            ));
        }

        let _ = self.run_wl_app(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            "rundll32.exe",
            &["shell32.dll,wine_update_symbolic_links"],
            &[],
            true,
        );
        let _ = self.run_wineserver(&bottle.path, !bottle.is_32bit, &["-w"]);
        Ok(())
    }

    /// Open the bottle's `drive_c` folder in Finder.
    pub fn open_c_drive(&self, bottle: &BottleInfo) -> Result<()> {
        let drive_c = bottle.drive_c();
        if !drive_c.exists() {
            return Err(anyhow!("drive_c does not exist at {}", drive_c.display()));
        }
        Command::new("open")
            .arg(&drive_c)
            .spawn()
            .with_context(|| format!("opening {}", drive_c.display()))?;
        Ok(())
    }

    /// Open a macOS Terminal.app window pre-configured with `CX_ROOT`, `WINEPREFIX`,
    /// `CX_BOTTLE`, and `PATH` for this bottle.
    pub fn open_shell(&self, bottle: &BottleInfo) -> Result<()> {
        let shell_cmd = format!(
            "export CX_ROOT={} WINEPREFIX={} CX_BOTTLE={} PATH={}:$PATH; cd {} 2>/dev/null || true; clear; echo \"CrossOver Bottle: {}\"",
            sh_single_quote(&self.engine.cx_root.to_string_lossy()),
            sh_single_quote(&bottle.path.to_string_lossy()),
            sh_single_quote(&bottle.name),
            sh_single_quote(&self.engine.bin_dir().to_string_lossy()),
            sh_single_quote(&bottle.drive_c().to_string_lossy()),
            bottle.name.replace('"', "\\\"")
        );

        let apple_escaped = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "tell application \"Terminal\"\n    do script \"{}\"\n    activate\nend tell",
            apple_escaped
        );

        Command::new("osascript")
            .arg("-e")
            .arg(&script)
            .spawn()
            .context("opening Terminal.app via osascript")?;
        Ok(())
    }
}

pub(crate) fn is_valid_bottle_dir(path: &Path) -> bool {
    path.join("system.reg").is_file() || path.join("cxbottle.conf").is_file()
}

pub(crate) fn read_default_bottle_name(default_link: &Path) -> Option<String> {
    let target = fs::read_link(default_link).ok()?;
    target
        .file_name()
        .and_then(|n| n.to_str())
        .map(ToString::to_string)
}

fn is_truthy(val: &str) -> bool {
    let v = val.trim();
    v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("y")
}

fn template_from_winver(winver: &str, is_64bit: bool) -> BottleTemplate {
    match (winver.trim().to_lowercase().as_str(), is_64bit) {
        ("win11", _) => BottleTemplate::Win11_64,
        ("win10", true) => BottleTemplate::Win10_64,
        ("win10", false) => BottleTemplate::Win10,
        ("win8" | "win81", true) => BottleTemplate::Win8_64,
        ("win8" | "win81", false) => BottleTemplate::Win8,
        ("win7", true) => BottleTemplate::Win7_64,
        ("win7", false) => BottleTemplate::Win7,
        ("vista" | "winvista", true) => BottleTemplate::WinVista_64,
        ("vista" | "winvista", false) => BottleTemplate::WinVista,
        ("winxp", true) => BottleTemplate::WinXp_64,
        ("winxp", false) => BottleTemplate::WinXp,
        ("win2000", _) => BottleTemplate::Win2000,
        ("win98", _) => BottleTemplate::Win98,
        (_, true) => BottleTemplate::Win10_64,
        (_, false) => BottleTemplate::Win10,
    }
}

fn copy_bottle_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;

    for entry in WalkDir::new(src).follow_links(false) {
        let entry = entry?;
        let rel = match entry.path().strip_prefix(src) {
            Ok(r) if !r.as_os_str().is_empty() => r,
            _ => continue,
        };

        // Exclude desktopdata and .wineserver
        if let Some(first) = rel.components().next() {
            let name = first.as_os_str();
            if name == "desktopdata" || name == ".wineserver" {
                continue;
            }
        }

        let target = dst.join(rel);
        let ft = entry.file_type();
        if ft.is_symlink() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let link_target = fs::read_link(entry.path())?;
            unix_fs::symlink(&link_target, &target)?;
        } else if ft.is_dir() {
            fs::create_dir_all(&target)?;
        } else if ft.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }

    Ok(())
}

fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
