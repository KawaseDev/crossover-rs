use anyhow::{Context, Result, anyhow};
use cx_core::{
    BottleInfo, CustomEngineProfile, CxIni, GraphicsBackend, OptiScalerConfig, ProxyDllName,
    VulkanBackend, registry,
};
use std::fs;
use std::os::unix::fs as unix_fs;

use crate::runtime::WineEngine;

impl WineEngine {
    fn edit_bottle_conf(&self, bottle: &BottleInfo, mutate: impl FnOnce(&mut CxIni)) -> Result<()> {
        let conf_path = bottle.path.join("cxbottle.conf");
        let mut ini = if conf_path.is_file() {
            CxIni::load(&conf_path)?
        } else {
            CxIni::default()
        };
        mutate(&mut ini);
        ini.save(&conf_path)
            .with_context(|| format!("saving {}", conf_path.display()))
    }

    pub fn set_graphics_backend(
        &self,
        bottle: &BottleInfo,
        backend: GraphicsBackend,
    ) -> Result<()> {
        self.edit_bottle_conf(bottle, |ini| {
            let val = backend.env_value();
            if val.is_empty() {
                ini.remove("EnvironmentVariables", "CX_GRAPHICS_BACKEND");
            } else {
                ini.set("EnvironmentVariables", "CX_GRAPHICS_BACKEND", val);
            }
        })
    }

    pub fn set_vulkan_backend(&self, bottle: &BottleInfo, backend: VulkanBackend) -> Result<()> {
        self.edit_bottle_conf(bottle, |ini| {
            ini.set(
                "EnvironmentVariables",
                "CX_LIBVULKAN",
                backend.env_value(),
            );
        })
    }

    pub fn set_dlss(&self, bottle: &BottleInfo, enabled: bool) -> Result<()> {
        self.edit_bottle_conf(bottle, |ini| {
            if enabled {
                ini.set("EnvironmentVariables", "D3DM_ENABLE_METALFX", "1");
                ini.set("EnvironmentVariables", "DXMT_ENABLE_NVEXT", "1");
            } else {
                ini.remove("EnvironmentVariables", "D3DM_ENABLE_METALFX");
                ini.remove("EnvironmentVariables", "DXMT_ENABLE_NVEXT");
            }
        })
    }

    pub fn set_msync(&self, bottle: &BottleInfo, enabled: bool) -> Result<()> {
        let _ = self.quit_bottle(bottle);
        self.edit_bottle_conf(bottle, |ini| {
            ini.set(
                "EnvironmentVariables",
                "WINEMSYNC",
                if enabled { "1" } else { "0" },
            );
            ini.remove("EnvironmentVariables", "WINEESYNC");
        })
    }

    pub fn set_high_resolution(&self, bottle: &BottleInfo, enabled: bool) -> Result<()> {
        let current_dpi = registry::read_log_pixels(&bottle.path);
        let new_dpi: u32 = if enabled {
            if current_dpi < 144 {
                (current_dpi * 2).max(192)
            } else {
                current_dpi
            }
        } else if current_dpi >= 144 {
            (current_dpi / 2).max(96)
        } else {
            96
        };

        let retina_line = if enabled {
            "\"RetinaMode\"=\"y\""
        } else {
            "\"RetinaMode\"=-"
        };

        let reg_script = format!(
            "Windows Registry Editor Version 5.00\r\n\r\n\
             [HKEY_CURRENT_USER\\Software\\Wine\\Mac Driver]\r\n\
             {retina_line}\r\n\r\n\
             [HKEY_CURRENT_USER\\Control Panel\\Desktop]\r\n\
             \"LogPixels\"=dword:{new_dpi:08x}\r\n"
        );

        let output = self
            .run_regedit_stdin(bottle, &reg_script)
            .context("applying High Resolution Mode via regedit.exe")?;
        if output.status_code != 0 {
            return Err(anyhow!(
                "regedit.exe failed (exit {}): {}",
                output.status_code,
                output.stderr.trim()
            ));
        }

        let _ = self.quit_bottle(bottle);
        Ok(())
    }

    pub fn set_preview(&self, bottle: &BottleInfo, enabled: bool) -> Result<()> {
        self.edit_bottle_conf(bottle, |ini| {
            if enabled {
                ini.set("EnvironmentVariables", "IS_PREVIEW", "1");
            } else {
                ini.remove("EnvironmentVariables", "IS_PREVIEW");
            }
        })
    }

    /// Toggle Apple's Metal Performance HUD (`MTL_HUD_ENABLED=1`) for a bottle.
    pub fn set_metal_hud(&self, bottle: &BottleInfo, enabled: bool) -> Result<()> {
        self.edit_bottle_conf(bottle, |ini| {
            if enabled {
                ini.set("EnvironmentVariables", "MTL_HUD_ENABLED", "1");
            } else {
                ini.remove("EnvironmentVariables", "MTL_HUD_ENABLED");
            }
        })
    }

    /// Persist FSR 4.1 / OptiScaler configuration, `WINEDLLOVERRIDES` proxy clause, and
    /// Proton/Wine FSR 4 upgrade environment variables in `cxbottle.conf`.
    pub fn set_bottle_fsr4(
        &self,
        bottle: &BottleInfo,
        enabled: bool,
        cfg: &OptiScalerConfig,
    ) -> Result<()> {
        self.edit_bottle_conf(bottle, |ini| {
            ini.set("OptiScaler", "Enabled", if enabled { "1" } else { "0" });
            ini.set("OptiScaler", "ProxyDll", cfg.proxy_dll.filename());
            ini.set("OptiScaler", "Mode", cfg.fsr4_mode.id());
            ini.set("OptiScaler", "Preset", &cfg.fsr4_preset.min(5).to_string());
            ini.set(
                "OptiScaler",
                "Overlay",
                if cfg.enable_overlay { "1" } else { "0" },
            );
            ini.set("OptiScaler", "ShortcutVk", &cfg.shortcut_vk.to_string());
            ini.set("OptiScaler", "FrameGen", cfg.frame_gen.ini_value());
            ini.set(
                "OptiScaler",
                "SpoofDxgi",
                if cfg.spoof_dxgi { "1" } else { "0" },
            );
            ini.set(
                "OptiScaler",
                "Fsr4UpgradeEnv",
                if cfg.enable_fsr4_upgrade_env { "1" } else { "0" },
            );
            ini.set(
                "OptiScaler",
                "Watermark",
                if cfg.fsr4_watermark { "1" } else { "0" },
            );
            if let Some(ref dll) = cfg.custom_fsr4_dll {
                ini.set("OptiScaler", "CustomDll", &dll.to_string_lossy());
            } else {
                ini.remove("OptiScaler", "CustomDll");
            }

            // Merge proxy override cleanly into WINEDLLOVERRIDES
            let existing_ovr = ini
                .get("EnvironmentVariables", "WINEDLLOVERRIDES")
                .unwrap_or("")
                .to_string();
            let mut parts: Vec<String> = existing_ovr
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .filter(|s| {
                    let stem = s.split('=').next().unwrap_or("").trim();
                    !ProxyDllName::ALL
                        .iter()
                        .any(|p| p.override_stem().eq_ignore_ascii_case(stem))
                })
                .map(ToString::to_string)
                .collect();

            if enabled {
                parts.push(cfg.dll_override_clause());
                ini.set(
                    "EnvironmentVariables",
                    "WINEDLLOVERRIDES",
                    &parts.join(";"),
                );
                if cfg.enable_fsr4_upgrade_env {
                    ini.set("EnvironmentVariables", "PROTON_FSR4_UPGRADE", "1");
                    ini.set("EnvironmentVariables", "FSR4_UPGRADE", "1");
                    if cfg.fsr4_mode.force_int8() {
                        ini.set("EnvironmentVariables", "PROTON_FSR4_RDNA3_UPGRADE", "1");
                    } else {
                        ini.remove("EnvironmentVariables", "PROTON_FSR4_RDNA3_UPGRADE");
                    }
                } else {
                    ini.remove("EnvironmentVariables", "PROTON_FSR4_UPGRADE");
                    ini.remove("EnvironmentVariables", "FSR4_UPGRADE");
                    ini.remove("EnvironmentVariables", "PROTON_FSR4_RDNA3_UPGRADE");
                }
            } else {
                if parts.is_empty() {
                    ini.remove("EnvironmentVariables", "WINEDLLOVERRIDES");
                } else {
                    ini.set(
                        "EnvironmentVariables",
                        "WINEDLLOVERRIDES",
                        &parts.join(";"),
                    );
                }
                ini.remove("EnvironmentVariables", "PROTON_FSR4_UPGRADE");
                ini.remove("EnvironmentVariables", "FSR4_UPGRADE");
                ini.remove("EnvironmentVariables", "PROTON_FSR4_RDNA3_UPGRADE");
            }
        })
    }

    /// Assign a custom Wine / Proton / GPTK engine profile to a bottle (or `None` to revert to
    /// the default CrossOver Wine engine). Shuts down the bottle cleanly first.
    pub fn set_bottle_engine(
        &self,
        bottle: &BottleInfo,
        profile: Option<&CustomEngineProfile>,
    ) -> Result<()> {
        let _ = self.quit_bottle(bottle);
        self.edit_bottle_conf(bottle, |ini| match profile {
            Some(p) => {
                ini.set("Wine", "EngineID", &p.id);
                ini.set("Wine", "EngineRoot", &p.root_path.to_string_lossy());
                ini.set("Wine", "BinPath", &p.bin_dir().to_string_lossy());
            }
            None => {
                ini.remove("Wine", "EngineID");
                ini.remove("Wine", "EngineRoot");
                ini.remove("Wine", "BinPath");
            }
        })
    }

    pub fn set_default_bottle(&self, bottle_name: &str) -> Result<()> {
        fs::create_dir_all(&self.user.bottles_dir).with_context(|| {
            format!(
                "creating bottles dir {}",
                self.user.bottles_dir.display()
            )
        })?;
        let link = self.user.default_bottle_symlink();
        if fs::symlink_metadata(&link).is_ok() {
            fs::remove_file(&link)
                .with_context(|| format!("removing existing default symlink {}", link.display()))?;
        }
        unix_fs::symlink(bottle_name, &link).with_context(|| {
            format!(
                "creating default bottle symlink {} -> {}",
                link.display(),
                bottle_name
            )
        })?;
        Ok(())
    }

    pub fn set_bottle_description(&self, bottle: &BottleInfo, description: &str) -> Result<()> {
        self.edit_bottle_conf(bottle, |ini| {
            ini.set("Bottle", "Description", description);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cx_core::{AppPreferences, EnginePaths, UserPaths};
    use std::env;
    use uuid::Uuid;

    #[test]
    fn settings_mutations_and_bottle_sorting() {
        let tmp = env::temp_dir().join(format!("cx-engine-settings-test-{}", Uuid::new_v4()));
        let bottles_dir = tmp.join("Bottles");
        let managed_dir = tmp.join("ManagedBottles");
        fs::create_dir_all(&bottles_dir).unwrap();
        fs::create_dir_all(&managed_dir).unwrap();

        let engine = WineEngine::new(
            EnginePaths {
                cx_root: tmp.join("cx"),
                app_resources: None,
            },
            UserPaths {
                home: tmp.join("home"),
                cx_home: tmp.join("cx_home"),
                bottles_dir: bottles_dir.clone(),
                managed_bottles_dirs: vec![managed_dir.clone()],
                programs_dir: tmp.join("Apps"),
                tie_dir: tmp.join("tie"),
                installer_cache_dir: tmp.join("cache"),
                logs_dir: tmp.join("logs"),
            },
        );

        for (dir, name) in [
            (&bottles_dir, "Zebra"),
            (&bottles_dir, "alpha"),
            (&managed_dir, "AaaPublished"),
        ] {
            let b = dir.join(name);
            fs::create_dir_all(&b).unwrap();
            fs::write(b.join("system.reg"), "WINE REGISTRY Version 2\n#arch=win64\n").unwrap();
            fs::write(
                b.join("cxbottle.conf"),
                "[Bottle]\n\"Template\" = \"win10_64\"\n\n[EnvironmentVariables]\n\"WINEESYNC\" = \"1\"\n",
            )
            .unwrap();
        }

        engine.set_default_bottle("Zebra").unwrap();

        let prefs = AppPreferences {
            bottle_dir: Some(bottles_dir.clone()),
            ..Default::default()
        };
        let list = engine.list_bottles(&prefs);
        let names: Vec<&str> = list.iter().map(|b| b.name.as_str()).collect();
        // Default private first, then remaining private alphabetically, then published
        assert_eq!(names, vec!["Zebra", "alpha", "AaaPublished"]);
        assert!(list[0].settings.is_default);
        assert!(!list[1].settings.is_default);
        assert!(list[2].is_published);

        let zebra = &list[0];
        engine
            .set_graphics_backend(zebra, GraphicsBackend::D3DMetal)
            .unwrap();
        engine
            .set_vulkan_backend(zebra, VulkanBackend::MtlVk)
            .unwrap();
        engine.set_dlss(zebra, true).unwrap();
        engine.set_msync(zebra, true).unwrap();
        engine.set_preview(zebra, true).unwrap();
        engine
            .set_bottle_description(zebra, "Gaming bottle")
            .unwrap();

        let reloaded = engine
            .load_bottle("Zebra", &zebra.path, false, Some("Zebra"))
            .unwrap();
        assert_eq!(reloaded.settings.graphics, GraphicsBackend::D3DMetal);
        assert_eq!(reloaded.settings.vulkan, VulkanBackend::MtlVk);
        assert!(reloaded.settings.dlss);
        assert!(reloaded.settings.msync);
        assert!(reloaded.settings.preview);
        assert_eq!(reloaded.settings.description, "Gaming bottle");

        // Verify legacy WINEESYNC was removed
        let conf = CxIni::load(&zebra.path.join("cxbottle.conf")).unwrap();
        assert!(conf.get("EnvironmentVariables", "WINEESYNC").is_none());

        // Auto removes CX_GRAPHICS_BACKEND
        engine
            .set_graphics_backend(&reloaded, GraphicsBackend::Auto)
            .unwrap();
        let conf2 = CxIni::load(&zebra.path.join("cxbottle.conf")).unwrap();
        assert!(conf2.get("EnvironmentVariables", "CX_GRAPHICS_BACKEND").is_none());

        let _ = fs::remove_dir_all(&tmp);
    }
}
