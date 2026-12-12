use anyhow::{anyhow, Context, Result};
use cx_core::{fetch_latest_optiscaler_release, BottleInfo, OptiScalerConfig, ProxyDllName};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use walkdir::WalkDir;

use crate::runtime::WineEngine;

pub const OPTISCALER_MANIFEST_FILE: &str = ".crossover-rs-optiscaler.json";

/// A Windows game installation discovered inside a bottle's `drive_c`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedGame {
    pub name: String,
    pub exe_path: PathBuf,
    pub game_dir: PathBuf,
    pub optiscaler_proxy: Option<String>,
    pub optiscaler_version: Option<String>,
}

/// Manifest stored in `<game_dir>/.crossover-rs-optiscaler.json` to enable lossless uninstall.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptiScalerManifest {
    pub version: String,
    pub proxy_dll: String,
    pub installed_files: Vec<String>,
    pub backed_up_files: Vec<String>,
}

impl WineEngine {
    /// Return the currently downloaded/cached OptiScaler `(tag, extracted_dir)`, if present.
    pub fn installed_optiscaler(&self) -> Option<(String, PathBuf)> {
        let root = self.user.optiscaler_dir();
        if !root.is_dir() {
            return None;
        }
        let mut candidates: Vec<(String, PathBuf)> = fs::read_dir(&root)
            .ok()?
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.is_dir() && find_optiscaler_dll(&p).is_some() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    Some((name, p))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        candidates.into_iter().next()
    }

    /// Download the official `optiscaler/OptiScaler` stable (`v0.9.5+`) or nightly (`Opti v10`)
    /// release from GitHub and extract it natively in pure Rust (supports `.7z` LZMA2/BCJ2 & `.zip`).
    pub fn download_optiscaler(&self, nightly: bool) -> Result<(String, PathBuf)> {
        self.download_optiscaler_with_progress(nightly, &mut |_, _| {})
    }

    /// Download and extract OptiScaler while streaming `(fraction 0.0..=1.0, status_message)` progress updates.
    pub fn download_optiscaler_with_progress(
        &self,
        nightly: bool,
        on_progress: &mut dyn FnMut(f64, &str),
    ) -> Result<(String, PathBuf)> {
        on_progress(0.02, "Checking optiscaler/OptiScaler releases on GitHub…");
        let release = fetch_latest_optiscaler_release(nightly)?;
        let root = self.user.optiscaler_dir();
        fs::create_dir_all(&root)
            .with_context(|| format!("creating OptiScaler cache dir {}", root.display()))?;

        let dest_dir = root.join(&release.tag_name);
        if dest_dir.is_dir() && find_optiscaler_dll(&dest_dir).is_some() && !nightly {
            on_progress(
                1.0,
                &format!("OptiScaler {} already installed.", release.tag_name),
            );
            return Ok((release.tag_name, dest_dir));
        }

        // Unique per-attempt temp paths so concurrent runs can never collide with ENOENT.
        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let part_path = root.join(format!(".dl-{}-{}.part", run_id, release.asset_name));
        let archive_path = root.join(format!(".dl-{}-{}", run_id, release.asset_name));

        let total_mb = release.asset_size as f64 / (1024.0 * 1024.0);
        if release.asset_size > 0 {
            on_progress(
                0.04,
                &format!(
                    "Downloading OptiScaler {} (0.0 / {:.1} MB)…",
                    release.tag_name, total_mb
                ),
            );
        } else {
            on_progress(
                0.04,
                &format!("Downloading OptiScaler {}…", release.tag_name),
            );
        }

        let mut child = Command::new("/usr/bin/curl")
            .args([
                "-fSL",
                "--max-time",
                "300",
                "-H",
                &format!("User-Agent: CrossOver-RS/{}", cx_core::CURRENT_VERSION),
                "-o",
            ])
            .arg(&part_path)
            .arg(&release.asset_url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("starting curl to download OptiScaler from GitHub")?;

        // Poll partial file size while curl downloads for live byte-accurate progress.
        let status = loop {
            if let Some(st) = child.try_wait()? {
                break st;
            }
            let downloaded = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
            if release.asset_size > 0 {
                let dl_frac = (downloaded as f64 / release.asset_size as f64).clamp(0.0, 1.0);
                let overall = 0.04 + dl_frac * 0.76;
                let dl_mb = downloaded as f64 / (1024.0 * 1024.0);
                on_progress(
                    overall,
                    &format!(
                        "Downloading OptiScaler {} ({:.1} / {:.1} MB — {:.0}%)",
                        release.tag_name,
                        dl_mb,
                        total_mb,
                        dl_frac * 100.0
                    ),
                );
            } else {
                let dl_mb = downloaded as f64 / (1024.0 * 1024.0);
                on_progress(
                    0.40,
                    &format!(
                        "Downloading OptiScaler {} ({:.1} MB)…",
                        release.tag_name, dl_mb
                    ),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(80));
        };

        let mut stderr_buf = String::new();
        if let Some(mut se) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut se, &mut stderr_buf);
        }

        if !status.success() || !part_path.is_file() {
            let _ = fs::remove_file(&part_path);
            let detail = stderr_buf.trim();
            return Err(anyhow!(
                "Failed to download OptiScaler {} from {}{}",
                release.tag_name,
                release.asset_url,
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {}", detail)
                }
            ));
        }

        fs::rename(&part_path, &archive_path)
            .with_context(|| format!("finalizing downloaded archive {}", archive_path.display()))?;

        let staging = root.join(format!(".extract-{}", run_id));
        fs::create_dir_all(&staging)?;

        on_progress(0.81, &format!("Extracting {}…", release.asset_name));
        let lower_name = release.asset_name.to_ascii_lowercase();
        let extract_res = if lower_name.ends_with(".7z") {
            extract_7z_archive(&archive_path, &staging, on_progress)
        } else if lower_name.ends_with(".zip") {
            extract_zip_archive(&archive_path, &staging, on_progress)
        } else {
            Err(anyhow!(
                "Unsupported OptiScaler archive format: {}",
                release.asset_name
            ))
        };

        let _ = fs::remove_file(&archive_path);
        if let Err(err) = extract_res {
            let _ = fs::remove_dir_all(&staging);
            return Err(err).context("Failed to extract OptiScaler archive");
        }

        if find_optiscaler_dll(&staging).is_none() {
            let _ = fs::remove_dir_all(&staging);
            return Err(anyhow!(
                "Extracted archive {} did not contain OptiScaler.dll",
                release.asset_name
            ));
        }

        if dest_dir.exists() {
            let _ = fs::remove_dir_all(&dest_dir);
        }
        fs::rename(&staging, &dest_dir)?;
        on_progress(
            1.0,
            &format!("OptiScaler {} installed and ready.", release.tag_name),
        );
        Ok((release.tag_name, dest_dir))
    }

    /// Scan common game install folders inside `bottle` (`Steam/steamapps/common`,
    /// `Epic Games`, `GOG Games`) and resolve the actual executable directory (e.g.
    /// Unreal Engine `*/Binaries/Win64/` where OptiScaler DLLs must live).
    pub fn scan_bottle_games(&self, bottle: &BottleInfo) -> Vec<DetectedGame> {
        let drive_c = bottle.drive_c();
        let search_roots = [
            drive_c.join("Program Files (x86)/Steam/steamapps/common"),
            drive_c.join("Program Files/Steam/steamapps/common"),
            drive_c.join("Program Files/Epic Games"),
            drive_c.join("GOG Games"),
            drive_c.join("Games"),
        ];

        let mut games = Vec::new();
        let mut seen_dirs = std::collections::HashSet::new();

        for root in search_roots {
            if !root.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(&root) else {
                continue;
            };
            for entry in entries.flatten() {
                let game_root = entry.path();
                if !game_root.is_dir() {
                    continue;
                }
                let folder_name = entry.file_name().to_string_lossy().into_owned();
                if is_ignored_game_folder(&folder_name) {
                    continue;
                }
                if let Some(exe_path) = pick_primary_game_exe(&game_root) {
                    if let Some(game_dir) = exe_path.parent() {
                        let dir_buf = game_dir.to_path_buf();
                        if !seen_dirs.insert(dir_buf.clone()) {
                            continue;
                        }
                        let (proxy, version) = read_game_optiscaler_status(&dir_buf);
                        games.push(DetectedGame {
                            name: folder_name,
                            exe_path,
                            game_dir: dir_buf,
                            optiscaler_proxy: proxy,
                            optiscaler_version: version,
                        });
                    }
                }
            }
        }

        games.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        games
    }

    /// Inject OptiScaler + FSR 4.1 SDK DLLs and `OptiScaler.ini` into `game_dir`,
    /// and update `bottle`'s `cxbottle.conf` with the matching DLL override & FSR 4 env vars.
    pub fn inject_optiscaler_into_game(
        &self,
        bottle: &BottleInfo,
        game_dir: &Path,
        cfg: &OptiScalerConfig,
    ) -> Result<OptiScalerManifest> {
        self.inject_optiscaler_into_game_with_progress(bottle, game_dir, cfg, &mut |_, _| {})
    }

    /// Inject OptiScaler + FSR 4.1 while reporting live `(fraction 0.0..=1.0, status_message)` updates.
    pub fn inject_optiscaler_into_game_with_progress(
        &self,
        bottle: &BottleInfo,
        game_dir: &Path,
        cfg: &OptiScalerConfig,
        on_progress: &mut dyn FnMut(f64, &str),
    ) -> Result<OptiScalerManifest> {
        if !game_dir.is_dir() {
            return Err(anyhow!(
                "Target game directory does not exist: {}",
                game_dir.display()
            ));
        }

        let (version, opti_root) = match self.installed_optiscaler() {
            Some(found) => found,
            None => self.download_optiscaler_with_progress(false, &mut |frac, msg| {
                on_progress(frac * 0.85, msg);
            })?,
        };
        on_progress(
            0.88,
            &format!("Injecting OptiScaler {} into game folder…", version),
        );

        let opti_dll = find_optiscaler_dll(&opti_root).ok_or_else(|| {
            anyhow!("OptiScaler.dll not found inside {}", opti_root.display())
        })?;
        let opti_src_dir = opti_dll.parent().unwrap_or(&opti_root);

        // Clean any previous OptiScaler installation in this game folder first
        if game_dir.join(OPTISCALER_MANIFEST_FILE).is_file() {
            let _ = self.remove_optiscaler_from_game(game_dir);
        }

        let mut installed_files = Vec::new();
        let mut backed_up_files = Vec::new();

        // 1. Copy OptiScaler.dll as the chosen proxy DLL (e.g. version.dll / dxgi.dll / winmm.dll)
        let proxy_name = cfg.proxy_dll.filename().to_string();
        let proxy_dest = game_dir.join(&proxy_name);
        if proxy_dest.exists() {
            let backup = game_dir.join(format!("{}.cx_orig", proxy_name));
            if !backup.exists() {
                fs::rename(&proxy_dest, &backup)?;
                backed_up_files.push(proxy_name.clone());
            }
        }
        fs::copy(&opti_dll, &proxy_dest)
            .with_context(|| format!("installing {} into {}", proxy_name, game_dir.display()))?;
        installed_files.push(proxy_name.clone());

        // 2. Copy companion FFX 2.4 / FSR 4.1 / XeSS / XeLL / FakeNVAPI / DLSSG files
        let companion_prefixes = [
            "amd_fidelityfx",
            "amdxcffx",
            "libxess",
            "libxell",
            "fakenvapi",
            "dlssg_to_fsr3",
            "ffx_",
            "nvngx_dlss",
        ];
        if let Ok(rd) = fs::read_dir(opti_src_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let fname = entry.file_name().to_string_lossy().into_owned();
                let lower = fname.to_ascii_lowercase();
                if (lower.ends_with(".dll") || lower == "fakenvapi.ini")
                    && companion_prefixes.iter().any(|pref| lower.starts_with(pref))
                {
                    let dest = game_dir.join(&fname);
                    if !dest.exists() {
                        fs::copy(&p, &dest)?;
                        installed_files.push(fname);
                    }
                }
            }
        }

        // 3. Copy D3D12_Optiscaler folder if included in the release (for FSR 4 / FFX shaders)
        let d3d12_sub = opti_src_dir.join("D3D12_Optiscaler");
        if d3d12_sub.is_dir() {
            let dest_sub = game_dir.join("D3D12_Optiscaler");
            if !dest_sub.exists() {
                copy_dir_recursive(&d3d12_sub, &dest_sub)?;
                installed_files.push("D3D12_Optiscaler".to_string());
            }
        }

        // 4. Optional user-supplied FSR 4.1 DLL (e.g. amdxcffx64.dll or amd_fidelityfx_upscaler_dx12.dll)
        if let Some(ref custom_dll) = cfg.custom_fsr4_dll {
            if custom_dll.is_file() {
                if let Some(fname) = custom_dll.file_name().and_then(|n| n.to_str()) {
                    let dest = game_dir.join(fname);
                    if dest.exists() && !installed_files.iter().any(|f| f.eq_ignore_ascii_case(fname))
                    {
                        let backup = game_dir.join(format!("{}.cx_orig", fname));
                        if !backup.exists() {
                            fs::rename(&dest, &backup)?;
                            backed_up_files.push(fname.to_string());
                        }
                    }
                    fs::copy(custom_dll, &dest)?;
                    if !installed_files.iter().any(|f| f == fname) {
                        installed_files.push(fname.to_string());
                    }
                }
            }
        }

        // 5. Write OptiScaler.ini with FSR 4.1 / INT8 / Overlay / Spoofing settings
        let ini_path = game_dir.join("OptiScaler.ini");
        fs::write(&ini_path, cfg.render_ini())
            .with_context(|| format!("writing {}", ini_path.display()))?;
        installed_files.push("OptiScaler.ini".to_string());

        // 6. Save clean uninstall manifest
        let manifest = OptiScalerManifest {
            version,
            proxy_dll: proxy_name,
            installed_files,
            backed_up_files,
        };
        let manifest_path = game_dir.join(OPTISCALER_MANIFEST_FILE);
        fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?)?;

        // 7. Apply matching bottle-level WINEDLLOVERRIDES & FSR 4 env vars
        on_progress(0.95, "Updating bottle WINEDLLOVERRIDES & FSR 4.1 settings…");
        let mut active_cfg = cfg.clone();
        active_cfg.enabled = true;
        self.set_bottle_fsr4(bottle, true, &active_cfg)?;

        on_progress(1.0, "OptiScaler injected successfully!");
        Ok(manifest)
    }

    /// Cleanly remove OptiScaler from `game_dir` using its manifest and restore any backed-up DLLs.
    pub fn remove_optiscaler_from_game(&self, game_dir: &Path) -> Result<usize> {
        let manifest_path = game_dir.join(OPTISCALER_MANIFEST_FILE);
        let mut removed = 0usize;

        if manifest_path.is_file() {
            let content = fs::read_to_string(&manifest_path)?;
            let manifest: OptiScalerManifest = serde_json::from_str(&content)?;
            for rel in &manifest.installed_files {
                let target = game_dir.join(rel);
                if target.is_dir() {
                    if fs::remove_dir_all(&target).is_ok() {
                        removed += 1;
                    }
                } else if target.is_file() && fs::remove_file(&target).is_ok() {
                    removed += 1;
                }
            }
            for orig in &manifest.backed_up_files {
                let backup = game_dir.join(format!("{}.cx_orig", orig));
                let dest = game_dir.join(orig);
                if backup.exists() {
                    let _ = fs::rename(&backup, &dest);
                }
            }
            let _ = fs::remove_file(&manifest_path);
        } else {
            // Best-effort cleanup if OptiScaler.ini exists without a manifest
            let ini = game_dir.join("OptiScaler.ini");
            if ini.is_file() && fs::remove_file(&ini).is_ok() {
                removed += 1;
            }
        }

        Ok(removed)
    }
}

pub fn read_game_optiscaler_status(game_dir: &Path) -> (Option<String>, Option<String>) {
    let manifest_path = game_dir.join(OPTISCALER_MANIFEST_FILE);
    if let Ok(text) = fs::read_to_string(&manifest_path) {
        if let Ok(m) = serde_json::from_str::<OptiScalerManifest>(&text) {
            return (Some(m.proxy_dll), Some(m.version));
        }
    }
    if game_dir.join("OptiScaler.ini").is_file() {
        for p in ProxyDllName::ALL {
            if game_dir.join(p.filename()).is_file() {
                return (Some(p.filename().to_string()), None);
            }
        }
        return (Some("OptiScaler.ini".to_string()), None);
    }
    (None, None)
}

fn extract_7z_archive(
    archive_path: &Path,
    dest_dir: &Path,
    on_progress: &mut dyn FnMut(f64, &str),
) -> Result<()> {
    let mut extracted_count = 0usize;
    sevenz_rust2::decompress_file_with_extract_fn(archive_path, dest_dir, |entry, reader, path| {
        extracted_count += 1;
        if !entry.is_directory() {
            let short = Path::new(entry.name())
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(entry.name());
            // Asymptotic progress between 0.81 and 0.98 as archive entries stream out
            let frac = 0.81 + 0.17 * (1.0 - 1.0 / (1.0 + extracted_count as f64 / 12.0));
            on_progress(frac, &format!("Extracting {}…", short));
        }
        sevenz_rust2::default_entry_extract_fn(entry, reader, path)
    })
    .map_err(|e| anyhow!("7z decompression error: {}", e))?;
    Ok(())
}

fn extract_zip_archive(
    archive_path: &Path,
    dest_dir: &Path,
    on_progress: &mut dyn FnMut(f64, &str),
) -> Result<()> {
    let file = fs::File::open(archive_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let total = archive.len().max(1);
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let out_path = dest_dir.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let short = rel
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            let frac = 0.81 + 0.17 * ((i + 1) as f64 / total as f64);
            on_progress(frac, &format!("Extracting {}…", short));
            let mut out_file = fs::File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out_file)?;
        }
    }
    Ok(())
}

fn find_optiscaler_dll(root: &Path) -> Option<PathBuf> {
    for entry in WalkDir::new(root).max_depth(4).into_iter().flatten() {
        if entry.file_type().is_file() {
            let name = entry.file_name().to_string_lossy();
            if name.eq_ignore_ascii_case("OptiScaler.dll")
                || name.eq_ignore_ascii_case("nvngx.dll")
            {
                return Some(entry.into_path());
            }
        }
    }
    None
}

fn is_ignored_game_folder(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("steamworks shared")
        || lower.contains("redistributable")
        || lower == "steam controller configs"
}

fn pick_primary_game_exe(game_root: &Path) -> Option<PathBuf> {
    let mut shipping_candidates: Vec<(u64, PathBuf)> = Vec::new();
    let mut normal_candidates: Vec<(u64, PathBuf)> = Vec::new();

    for entry in WalkDir::new(game_root).max_depth(5).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("exe") {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if fname.contains("crashreport")
            || fname.contains("ueprereq")
            || fname.contains("vc_redist")
            || fname.contains("vcredist")
            || fname.contains("dxsetup")
            || fname.contains("unins")
            || fname.contains("installer")
            || fname.contains("setup")
            || fname.contains("eac_")
            || fname.contains("easyanticheat")
        {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if fname.ends_with("-win64-shipping.exe") || path.to_string_lossy().contains("Binaries/Win64")
        {
            shipping_candidates.push((size, path.to_path_buf()));
        } else {
            normal_candidates.push((size, path.to_path_buf()));
        }
    }

    shipping_candidates.sort_by(|a, b| b.0.cmp(&a.0));
    if let Some((_, best)) = shipping_candidates.into_iter().next() {
        return Some(best);
    }
    normal_candidates.sort_by(|a, b| b.0.cmp(&a.0));
    normal_candidates.into_iter().next().map(|(_, p)| p)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in WalkDir::new(src).into_iter().flatten() {
        let rel = entry.path().strip_prefix(src)?;
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cx_core::{BottleSettings, BottleTemplate, EnginePaths, UserPaths};
    use uuid::Uuid;

    #[test]
    fn injects_and_removes_optiscaler_cleanly_preserving_original_dll() {
        let tmp = std::env::temp_dir().join(format!("cx-opti-test-{}", Uuid::new_v4()));
        let cx_home = tmp.join("cx_home");
        let opti_pkg = cx_home.join("OptiScaler/v0.9.5");
        let bottle_dir = tmp.join("Bottles/TestGame");
        let game_dir = bottle_dir
            .join("drive_c/Program Files (x86)/Steam/steamapps/common/SilentHillF/SHf/Binaries/Win64");

        fs::create_dir_all(&opti_pkg).unwrap();
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(opti_pkg.join("OptiScaler.dll"), b"MZ_OPTISCALER").unwrap();
        fs::write(opti_pkg.join("amd_fidelityfx_upscaler_dx12.dll"), b"MZ_FFX41").unwrap();
        fs::write(game_dir.join("SHf-Win64-Shipping.exe"), vec![0u8; 4096]).unwrap();
        fs::write(game_dir.join("version.dll"), b"MZ_ORIG_VERSION").unwrap();
        fs::write(bottle_dir.join("cxbottle.conf"), "[Bottle]\n\"Template\" = \"win10_64\"\n").unwrap();

        let engine = WineEngine::new(
            EnginePaths {
                cx_root: tmp.join("cx"),
                app_resources: None,
            },
            UserPaths {
                home: tmp.join("home"),
                cx_home,
                bottles_dir: tmp.join("Bottles"),
                managed_bottles_dirs: Vec::new(),
                programs_dir: tmp.join("Apps"),
                tie_dir: tmp.join("tie"),
                installer_cache_dir: tmp.join("cache"),
                logs_dir: tmp.join("logs"),
            },
        );

        let bottle = BottleInfo {
            name: "TestGame".into(),
            path: bottle_dir.clone(),
            bottle_id: "id-1".into(),
            template: BottleTemplate::Win10_64,
            wine_arch: "win64".into(),
            version: "26.3.0".into(),
            timestamp: String::new(),
            is_published: false,
            is_32bit: false,
            needs_upgrade: false,
            is_running: false,
            is_busy: false,
            status: "Ready".into(),
            creator_appid: None,
            settings: BottleSettings::default(),
            launchers: Vec::new(),
            control_panels: Vec::new(),
            installed_software: Vec::new(),
        };

        // 1. Scan finds the UE5 Binaries/Win64 shipping exe
        let games = engine.scan_bottle_games(&bottle);
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "SilentHillF");
        assert_eq!(games[0].game_dir, game_dir);
        assert!(games[0].optiscaler_proxy.is_none());

        // 2. Inject OptiScaler with FSR 4.1 INT8
        let cfg = OptiScalerConfig {
            enabled: true,
            proxy_dll: ProxyDllName::Version,
            ..Default::default()
        };
        let manifest = engine.inject_optiscaler_into_game(&bottle, &game_dir, &cfg).unwrap();
        assert_eq!(manifest.version, "v0.9.5");
        assert_eq!(fs::read(game_dir.join("version.dll")).unwrap(), b"MZ_OPTISCALER");
        assert_eq!(fs::read(game_dir.join("version.dll.cx_orig")).unwrap(), b"MZ_ORIG_VERSION");
        assert!(game_dir.join("amd_fidelityfx_upscaler_dx12.dll").is_file());
        assert!(game_dir.join("OptiScaler.ini").is_file());
        let conf_text = fs::read_to_string(bottle_dir.join("cxbottle.conf")).unwrap();
        assert!(conf_text.contains("PROTON_FSR4_UPGRADE"));
        assert!(conf_text.contains("version=n,b"));

        // 3. Remove cleanly restores original version.dll
        let removed = engine.remove_optiscaler_from_game(&game_dir).unwrap();
        assert!(removed >= 3);
        assert_eq!(fs::read(game_dir.join("version.dll")).unwrap(), b"MZ_ORIG_VERSION");
        assert!(!game_dir.join("OptiScaler.ini").is_file());
        assert!(!game_dir.join(OPTISCALER_MANIFEST_FILE).is_file());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    #[ignore]
    fn live_download_and_extract_real_optiscaler_7z() {
        let tmp = std::env::temp_dir().join(format!("cx_opti_live_{}", uuid::Uuid::new_v4().simple()));
        let mut user = UserPaths::from_prefs(&cx_core::AppPreferences::default());
        user.cx_home = tmp.join("support");
        let engine = WineEngine::new(
            EnginePaths {
                cx_root: tmp.join("cx"),
                app_resources: None,
            },
            user,
        );
        let mut last_bucket = 0usize;
        let (tag, dir) = engine
            .download_optiscaler_with_progress(false, &mut |frac, msg| {
                let bucket = (frac * 10.0) as usize;
                if bucket != last_bucket || frac >= 0.80 {
                    last_bucket = bucket;
                    println!("[{:3.0}%] {}", frac * 100.0, msg);
                }
            })
            .expect("live OptiScaler .7z download + pure-Rust extraction must succeed");
        println!("Extracted {} -> {}", tag, dir.display());
        assert!(find_optiscaler_dll(&dir).is_some());
        let _ = fs::remove_dir_all(&tmp);
    }
}
