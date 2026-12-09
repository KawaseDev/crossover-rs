use anyhow::{Context, Result};
use cx_core::{BottleInfo, LauncherEntry};
use image::{Rgba, RgbaImage, imageops::FilterType};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::runtime::WineEngine;

/// Edge-opacity threshold above which a Windows icon is treated as a full-bleed square
/// and masked into a macOS rounded-rect squircle (port of `LauncherIconUtils`).
const EDGE_OPACITY_MASK_THRESHOLD: f32 = 0.35;
/// Standard macOS Big Sur+ icon inset margin (`100 / 1024 ≈ 9.77%`, matching CrossOver's `LauncherIconUtils`).
const ROUNDRECT_INSET_FRACTION: f32 = 100.0 / 1024.0;

const LSREGISTER_PATH: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

impl WineEngine {
    /// Path to the standalone macOS `.app` launcher for a specific bottle entry.
    /// Placed directly in `~/Applications/<App> (CrossOver).app` (when `programs_dir` is
    /// `~/Applications/CrossOver`) so macOS Spotlight / Alt+Space indexes it immediately
    /// as a top-level application and clearly distinguishes it from native macOS apps.
    pub fn launcher_bundle_path(&self, bottle_name: &str, entry_name: &str) -> PathBuf {
        let display = format!("{} (CrossOver)", sanitize_bundle_name(entry_name));
        let is_default_programs = self
            .user
            .programs_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n == "CrossOver")
            .unwrap_or(false);
        if is_default_programs {
            if let Some(apps_dir) = self.user.programs_dir.parent() {
                return apps_dir.join(format!("{}.app", display));
            }
        }
        self.user
            .programs_dir
            .join(sanitize_bundle_name(bottle_name))
            .join(format!("{}.app", display))
    }

    /// Whether a standalone `.app` launcher bundle currently exists for this app.
    pub fn has_app_launcher(&self, bottle_name: &str, entry_name: &str) -> bool {
        self.launcher_bundle_path(bottle_name, entry_name).is_dir()
    }

    /// Create (or refresh) a standalone native Mach-O macOS `.app` launcher bundle for a single
    /// app and register it with LaunchServices + Spotlight so it appears in Alt+Space.
    pub fn create_app_launcher(
        &self,
        bottle: &BottleInfo,
        entry: &LauncherEntry,
        boot_crossover: bool,
    ) -> Result<PathBuf> {
        let bundle_dir = self.launcher_bundle_path(&bottle.name, &entry.name);
        if let Some(parent) = bundle_dir.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("creating launcher folder {}", parent.display())
            })?;
        }

        let bundle_dir = self.create_launcher_bundle_at(
            bottle,
            entry,
            &bundle_dir,
            &format!("{} (CrossOver)", entry.name),
            boot_crossover,
        )?;

        // Ad-hoc sign the bundle so macOS LaunchServices launches the Mach-O executable natively
        let _ = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&bundle_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        // Register with LaunchServices & Spotlight so it's immediately searchable in Alt+Space
        let _ = Command::new(LSREGISTER_PATH)
            .arg("-f")
            .arg(&bundle_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("/usr/bin/mdimport")
            .arg(&bundle_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        Ok(bundle_dir)
    }

    /// Remove a single app's standalone `.app` launcher (also unpinning it from the Dock
    /// and unregistering from LaunchServices).
    pub fn remove_app_launcher(&self, bottle_name: &str, entry_name: &str) -> Result<()> {
        let bundle_dir = self.launcher_bundle_path(bottle_name, entry_name);
        if Self::is_app_in_dock(&bundle_dir) {
            let _ = Self::remove_app_from_dock(&bundle_dir);
        }
        if bundle_dir.exists() {
            let _ = Command::new(LSREGISTER_PATH)
                .arg("-u")
                .arg(&bundle_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            fs::remove_dir_all(&bundle_dir)
                .with_context(|| format!("removing {}", bundle_dir.display()))?;
        }
        // Clean up bottle subfolder if now empty
        if let Some(parent) = bundle_dir.parent() {
            if let Ok(mut rd) = fs::read_dir(parent) {
                if rd.next().is_none() {
                    let _ = fs::remove_dir(parent);
                }
            }
        }
        Ok(())
    }

    /// Check whether the given `.app` bundle path is currently pinned in the macOS Dock.
    pub fn is_app_in_dock(bundle_path: &Path) -> bool {
        let Some(dock_plist) = dock_plist_path() else {
            return false;
        };
        let Ok(val) = plist::Value::from_file(&dock_plist) else {
            return false;
        };
        dock_plist_contains_path(&val, bundle_path)
    }

    /// Ensure the standalone `.app` launcher exists and pin it to the macOS Dock.
    pub fn pin_app_to_dock(
        &self,
        bottle: &BottleInfo,
        entry: &LauncherEntry,
        boot_crossover: bool,
    ) -> Result<PathBuf> {
        let bundle_dir = self.create_app_launcher(bottle, entry, boot_crossover)?;
        if Self::is_app_in_dock(&bundle_dir) {
            return Ok(bundle_dir);
        }

        let path_str = bundle_dir.to_string_lossy();
        let escaped = xml_escape(&path_str);
        let tile_xml = format!(
            "<dict><key>tile-data</key><dict><key>file-data</key><dict><key>_CFURLString</key><string>{}</string><key>_CFURLStringType</key><integer>0</integer></dict></dict></dict>",
            escaped
        );

        let status = Command::new("/usr/bin/defaults")
            .args(["write", "com.apple.dock", "persistent-apps", "-array-add", &tile_xml])
            .status()
            .context("running defaults write com.apple.dock")?;
        if !status.success() {
            return Err(anyhow::anyhow!("defaults write com.apple.dock failed"));
        }

        restart_dock();
        Ok(bundle_dir)
    }

    /// Remove a pinned `.app` bundle from the macOS Dock (`com.apple.dock` `persistent-apps`).
    pub fn remove_app_from_dock(bundle_path: &Path) -> Result<()> {
        let Some(dock_plist) = dock_plist_path() else {
            return Ok(());
        };
        let Ok(mut val) = plist::Value::from_file(&dock_plist) else {
            return Ok(());
        };
        if !remove_path_from_dock_plist(&mut val, bundle_path) {
            return Ok(());
        }

        let mut buf = Vec::new();
        val.to_writer_binary(&mut buf)
            .context("serializing updated com.apple.dock plist")?;

        let mut child = Command::new("/usr/bin/defaults")
            .args(["import", "com.apple.dock", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("spawning defaults import com.apple.dock")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&buf)?;
        }
        let status = child.wait()?;
        if !status.success() {
            return Err(anyhow::anyhow!("defaults import com.apple.dock failed"));
        }

        restart_dock();
        Ok(())
    }

    /// Clean and regenerate `~/Applications/CrossOver/<Bottle>/<App>.app` macOS launcher bundles.
    pub fn rebuild_programs_folder(&self, bottles: &[BottleInfo]) -> Result<usize> {
        fs::create_dir_all(&self.user.programs_dir).with_context(|| {
            format!(
                "creating programs folder {}",
                self.user.programs_dir.display()
            )
        })?;

        // Clean existing contents inside programs_dir
        if let Ok(entries) = fs::read_dir(&self.user.programs_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let _ = fs::remove_dir_all(&p);
                } else {
                    let _ = fs::remove_file(&p);
                }
            }
        }

        let mut created_count = 0usize;
        for bottle in bottles {
            if bottle.launchers.is_empty() {
                continue;
            }
            let bottle_folder = self
                .user
                .programs_dir
                .join(sanitize_bundle_name(&bottle.name));
            fs::create_dir_all(&bottle_folder)?;

            for launcher in &bottle.launchers {
                let bundle = self.create_launcher_bundle_opts(bottle, launcher, &bottle_folder, true)?;
                let _ = Command::new(LSREGISTER_PATH)
                    .arg("-f")
                    .arg(&bundle)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                created_count += 1;
            }
        }

        Ok(created_count)
    }

    fn create_launcher_bundle_opts(
        &self,
        bottle: &BottleInfo,
        entry: &LauncherEntry,
        parent_dir: &Path,
        boot_crossover: bool,
    ) -> Result<PathBuf> {
        let app_name = sanitize_bundle_name(&entry.name);
        let bundle_dir = parent_dir.join(format!("{}.app", app_name));
        self.create_launcher_bundle_at(bottle, entry, &bundle_dir, &entry.name, boot_crossover)
    }

    fn create_launcher_bundle_at(
        &self,
        bottle: &BottleInfo,
        entry: &LauncherEntry,
        bundle_dir: &Path,
        display_name: &str,
        boot_crossover: bool,
    ) -> Result<PathBuf> {
        let contents_dir = bundle_dir.join("Contents");
        let macos_dir = contents_dir.join("MacOS");
        let resources_dir = contents_dir.join("Resources");

        fs::create_dir_all(&macos_dir)?;
        fs::create_dir_all(&resources_dir)?;

        let target_key = if !entry.raw_path.is_empty() {
            entry.raw_path.as_str()
        } else if !entry.shortcut_path.is_empty() {
            entry.shortcut_path.as_str()
        } else {
            entry.command.as_str()
        };

        // Write Info.plist with CXLauncher* metadata read natively by the cloned Mach-O binary
        let bundle_id = format!(
            "com.crossover-rs.launcher.{}.{}",
            sanitize_identifier(&bottle.name),
            sanitize_identifier(&entry.name)
        );
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "CFBundleName".into(),
            plist::Value::String(display_name.to_string()),
        );
        dict.insert(
            "CFBundleDisplayName".into(),
            plist::Value::String(display_name.to_string()),
        );
        dict.insert("CFBundleIdentifier".into(), plist::Value::String(bundle_id));
        dict.insert("CFBundleVersion".into(), plist::Value::String("1.0".into()));
        dict.insert(
            "CFBundleShortVersionString".into(),
            plist::Value::String("1.0".into()),
        );
        dict.insert(
            "CFBundlePackageType".into(),
            plist::Value::String("APPL".into()),
        );
        dict.insert(
            "CFBundleExecutable".into(),
            plist::Value::String("launcher".into()),
        );
        dict.insert(
            "CFBundleIconFile".into(),
            plist::Value::String("AppIcon".into()),
        );
        dict.insert(
            "LSMinimumSystemVersion".into(),
            plist::Value::String("13.0".into()),
        );
        dict.insert("NSHighResolutionCapable".into(), plist::Value::Boolean(true));
        dict.insert("LSUIElement".into(), plist::Value::Boolean(true));
        dict.insert(
            "CXLauncherBottle".into(),
            plist::Value::String(bottle.name.clone()),
        );
        dict.insert(
            "CXLauncherEntry".into(),
            plist::Value::String(target_key.to_string()),
        );
        dict.insert(
            "CXLauncherBootCrossOver".into(),
            plist::Value::Boolean(boot_crossover),
        );

        let plist_path = contents_dir.join("Info.plist");
        plist::Value::Dictionary(dict)
            .to_file_xml(&plist_path)
            .with_context(|| format!("writing {}", plist_path.display()))?;

        // Build AppIcon.icns if an icon is available, using CrossOver's roundrect mask when present
        let icns_dest = resources_dir.join("AppIcon.icns");
        let mut wrote_icon = false;
        if let Some(ref icon_src) = entry.icon_path {
            if icon_src.is_file() {
                if icon_src
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("icns"))
                    .unwrap_or(false)
                {
                    wrote_icon = fs::copy(icon_src, &icns_dest).is_ok();
                } else {
                    let mask_path = self
                        .engine
                        .app_resources
                        .as_ref()
                        .map(|r| r.join("app-icon-roundrect-mask.png"))
                        .filter(|p| p.is_file());
                    wrote_icon = build_icns_from_image_with_mask(
                        icon_src,
                        &icns_dest,
                        mask_path.as_deref(),
                    )
                    .is_ok();
                }
            }
        }
        if !wrote_icon {
            if let Some(fallback) = self
                .engine
                .app_resources
                .as_ref()
                .map(|r| r.join("exeIcon.icns"))
                .filter(|p| p.is_file())
            {
                let _ = fs::copy(fallback, &icns_dest);
            }
        }

        // Install a genuine native Mach-O executable via APFS CoW clone of CrossOver.app's binary
        // (macOS LaunchServices blocks unsigned `#!/bin/sh` scripts as CFBundleExecutable).
        // Fall back to shell script only in unit tests where no CrossOver binary exists.
        let launcher_path = macos_dir.join("launcher");
        let _ = fs::remove_file(&launcher_path);
        let cloned_macho = if let Some(cx_bin) = find_crossover_rs_binary(&self.user.home) {
            let cow_ok = Command::new("/bin/cp")
                .args(["-c"])
                .arg(&cx_bin)
                .arg(&launcher_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            cow_ok || fs::copy(&cx_bin, &launcher_path).is_ok()
        } else {
            false
        };

        if !cloned_macho {
            let script = self.generate_launcher_script(bottle, entry, boot_crossover);
            fs::write(&launcher_path, script)
                .with_context(|| format!("writing {}", launcher_path.display()))?;
        }
        fs::set_permissions(&launcher_path, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("chmod +x {}", launcher_path.display()))?;

        Ok(bundle_dir.to_path_buf())
    }

    fn generate_launcher_script(
        &self,
        bottle: &BottleInfo,
        entry: &LauncherEntry,
        boot_crossover: bool,
    ) -> String {
        let mut script = String::from("#!/bin/sh\nset -e\n");

        // Prefer delegating to our Rust CrossOver binary so the launcher always picks up
        // the bottle's LIVE cxbottle.conf settings (D3DMetal, MSync, DLSS, MTL_HUD_ENABLED, etc.)
        // and optionally boots CrossOver in the background.
        let target_key = if !entry.raw_path.is_empty() {
            entry.raw_path.as_str()
        } else if !entry.shortcut_path.is_empty() {
            entry.shortcut_path.as_str()
        } else {
            entry.command.as_str()
        };
        let cx_bin = find_crossover_rs_binary(&self.user.home);
        if let Some(bin) = cx_bin {
            let boot_flag = if boot_crossover {
                " --boot-crossover"
            } else {
                ""
            };
            script.push_str(&format!(
                "if [ -x {} ]; then\n  exec {} --run-launcher {} {}{} \"$@\"\nfi\n",
                sh_quote(&bin.to_string_lossy()),
                sh_quote(&bin.to_string_lossy()),
                sh_quote(&bottle.name),
                sh_quote(target_key),
                boot_flag
            ));
        }

        // Fallback: direct wineloader invocation if CrossOver.app was moved
        let env_map =
            self.build_wine_env(&bottle.name, &bottle.path, !bottle.is_32bit, &[], None);

        let export_keys = [
            "CX_ROOT",
            "CX_HOME",
            "CX_BOTTLE",
            "WINEPREFIX",
            "WINELOADER",
            "CX_WINELOADER",
            "WINESERVER",
            "WINEDLLPATH",
            "WINEWRAPPER",
            "CX_APPLEGPTK_LIBD3DSHARED_PATH",
            "GST_PLUGIN_SYSTEM_PATH",
            "GST_REGISTRY",
            "DOTNET_EnableWriteXorExecute",
            "ROSETTA_ADVERTISE_AVX",
            "WINEDEBUG",
            "CX_GRAPHICS_BACKEND",
            "CX_LIBVULKAN",
            "D3DM_ENABLE_METALFX",
            "DXMT_ENABLE_NVEXT",
            "MTL_HUD_ENABLED",
            "WINEMSYNC",
            "IS_PREVIEW",
        ];

        for key in export_keys {
            if let Some(val) = env_map.get(key) {
                script.push_str(&format!("export {}={}\n", key, sh_quote(val)));
            }
        }
        script.push_str(&format!(
            "export PATH={}:\"$PATH\"\n",
            sh_quote(&self.engine.bin_dir().to_string_lossy())
        ));

        let wineloader = sh_quote(&self.engine.wineloader().to_string_lossy());
        let winewrapper = sh_quote(&self.engine.winewrapper().to_string_lossy());

        let mut args_part = String::new();
        if !entry.workdir.is_empty() {
            args_part.push_str(&format!(" --workdir {}", sh_quote(&entry.workdir)));
        }

        if !entry.command.is_empty() && !entry.command.to_lowercase().ends_with(".lnk") {
            args_part.push_str(" --run -- ");
            args_part.push_str(&sh_quote(&entry.command));
            if !entry.args.is_empty() {
                for arg in crate::menu::split_windows_args(&entry.args) {
                    args_part.push(' ');
                    args_part.push_str(&sh_quote(&arg));
                }
            }
        } else {
            let target = if !entry.shortcut_path.is_empty() {
                &entry.shortcut_path
            } else if !entry.command.is_empty() {
                &entry.command
            } else {
                &entry.raw_path
            };
            args_part.push_str(" --start -- ");
            args_part.push_str(&sh_quote(target));
        }

        script.push_str(&format!("exec {} {}{} \"$@\"\n", wineloader, winewrapper, args_part));
        script
    }
}

fn find_crossover_rs_binary(home: &Path) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if exe
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n == "CrossOver")
            .unwrap_or(false)
            && exe.is_file()
        {
            return Some(exe);
        }
    }
    let user_app = home.join("Applications/CrossOver.app/Contents/MacOS/CrossOver");
    if user_app.is_file() {
        return Some(user_app);
    }
    let sys_app = PathBuf::from("/Applications/CrossOver.app/Contents/MacOS/CrossOver");
    if sys_app.is_file() {
        return Some(sys_app);
    }
    None
}

fn dock_plist_path() -> Option<PathBuf> {
    cx_core::paths::home_dir().map(|h| h.join("Library/Preferences/com.apple.dock.plist"))
}

fn restart_dock() {
    let _ = Command::new("/usr/bin/killall")
        .arg("Dock")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn normalize_dock_url(raw: &str) -> String {
    let stripped = raw.strip_prefix("file://").unwrap_or(raw);
    let decoded = percent_decode(stripped);
    decoded.trim_end_matches('/').to_string()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn dock_entry_matches(item: &plist::Value, target: &Path) -> bool {
    let target_norm = target
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string();
    let Some(url_str) = item
        .as_dictionary()
        .and_then(|d| d.get("tile-data"))
        .and_then(|v| v.as_dictionary())
        .and_then(|td| td.get("file-data"))
        .and_then(|v| v.as_dictionary())
        .and_then(|fd| fd.get("_CFURLString"))
        .and_then(|v| v.as_string())
    else {
        return false;
    };
    normalize_dock_url(url_str) == target_norm
}

fn dock_plist_contains_path(val: &plist::Value, target: &Path) -> bool {
    val.as_dictionary()
        .and_then(|d| d.get("persistent-apps"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().any(|item| dock_entry_matches(item, target)))
        .unwrap_or(false)
}

fn remove_path_from_dock_plist(val: &mut plist::Value, target: &Path) -> bool {
    let Some(arr) = val
        .as_dictionary_mut()
        .and_then(|d| d.get_mut("persistent-apps"))
        .and_then(|v| v.as_array_mut())
    else {
        return false;
    };
    let before = arr.len();
    arr.retain(|item| !dock_entry_matches(item, target));
    arr.len() != before
}

/// Compute the fraction (`0.0..=1.0`) of non-transparent pixels along the 1px outer border
/// of an RGBA image (port of `+[LauncherIconUtils percentOfNonTransparentPixelsAlongEdgeOfImageRep:]`).
pub fn percent_non_transparent_edge_pixels(rgba: &RgbaImage) -> f32 {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return 0.0;
    }

    let mut total: u64 = 0;
    let mut opaque: u64 = 0;

    // Top and bottom rows
    for x in 0..w {
        total += 1;
        if rgba.get_pixel(x, 0)[3] > 0 {
            opaque += 1;
        }
        if h > 1 {
            total += 1;
            if rgba.get_pixel(x, h - 1)[3] > 0 {
                opaque += 1;
            }
        }
    }

    // Left and right columns excluding already-counted corners
    if h > 2 {
        for y in 1..(h - 1) {
            total += 1;
            if rgba.get_pixel(0, y)[3] > 0 {
                opaque += 1;
            }
            if w > 1 {
                total += 1;
                if rgba.get_pixel(w - 1, y)[3] > 0 {
                    opaque += 1;
                }
            }
        }
    }

    if total == 0 {
        0.0
    } else {
        opaque as f32 / total as f32
    }
}

/// Mask a full-bleed square Windows icon into a macOS Big Sur+ rounded-rect squircle
/// (port of `+[LauncherIconUtils maskIconToRoundRect:destinationDimension:]`).
///
/// - Computes `percent_non_transparent_edge_pixels(rgba)`.
/// - If `edge_opacity <= 0.35`, the icon already has transparent margins/shape and is resized
///   directly without squircle clipping.
/// - If `edge_opacity > 0.35`, insets the icon by ~9.77% (`100 / 1024`), applies the bundled
///   `app-icon-roundrect-mask.png` alpha mask when provided (or a smooth macOS squircle SDF
///   fallback), and composites onto a transparent `destination_dimension x destination_dimension` canvas.
pub fn mask_icon_to_round_rect(
    rgba: &RgbaImage,
    destination_dimension: u32,
    mask_png_path: Option<&Path>,
) -> RgbaImage {
    let dim = destination_dimension.max(1);
    let edge_opacity = percent_non_transparent_edge_pixels(rgba);

    if edge_opacity <= EDGE_OPACITY_MASK_THRESHOLD {
        return image::imageops::resize(rgba, dim, dim, FilterType::Lanczos3);
    }

    let loaded_mask = mask_png_path
        .filter(|p| p.is_file())
        .and_then(|p| image::open(p).ok())
        .map(|img| img.to_rgba8());

    mask_icon_to_round_rect_with_loaded_mask(rgba, dim, loaded_mask.as_ref())
}

fn mask_icon_to_round_rect_with_loaded_mask(
    rgba: &RgbaImage,
    dim: u32,
    mask_rgba: Option<&RgbaImage>,
) -> RgbaImage {
    let inset = ((dim as f32) * ROUNDRECT_INSET_FRACTION).round() as u32;
    let inner = dim.saturating_sub(inset.saturating_mul(2)).max(1);

    let resized = image::imageops::resize(rgba, inner, inner, FilterType::Lanczos3);
    let mut canvas = RgbaImage::from_pixel(dim, dim, Rgba([0, 0, 0, 0]));
    image::imageops::overlay(&mut canvas, &resized, inset as i64, inset as i64);

    if let Some(mask) = mask_rgba {
        let scaled_mask = image::imageops::resize(mask, dim, dim, FilterType::Triangle);
        for y in 0..dim {
            for x in 0..dim {
                let mask_alpha = scaled_mask.get_pixel(x, y)[3] as u16;
                let px = canvas.get_pixel_mut(x, y);
                px[3] = ((px[3] as u16 * mask_alpha + 127) / 255) as u8;
                if px[3] == 0 {
                    *px = Rgba([0, 0, 0, 0]);
                }
            }
        }
    } else {
        // Smooth macOS squircle (superellipse n = 5.0) SDF fallback matching the inset rect
        let center = (dim as f32) * 0.5;
        let half_extent = (inner as f32) * 0.5;
        let exponent = 5.0_f32;
        let aa_width = 1.0_f32 / half_extent.max(1.0);

        for y in 0..dim {
            let dy = ((y as f32 + 0.5) - center).abs() / half_extent;
            for x in 0..dim {
                let dx = ((x as f32 + 0.5) - center).abs() / half_extent;
                // Continuous superellipse normalized radius: <= 1.0 inside, > 1.0 outside
                let norm = (dx.powf(exponent) + dy.powf(exponent)).powf(1.0 / exponent);
                let coverage = if norm <= 1.0 - aa_width {
                    1.0
                } else if norm >= 1.0 + aa_width {
                    0.0
                } else {
                    (1.0 + aa_width - norm) / (2.0 * aa_width)
                };

                let px = canvas.get_pixel_mut(x, y);
                let masked_a = ((px[3] as f32) * coverage).round().clamp(0.0, 255.0) as u8;
                if masked_a == 0 {
                    *px = Rgba([0, 0, 0, 0]);
                } else {
                    px[3] = masked_a;
                }
            }
        }
    }

    canvas
}

/// Convert a PNG, ICO, JPEG, GIF, or BMP image into a macOS `.icns` icon bundle,
/// applying macOS squircle round-rect masking when the icon is a full-bleed square.
pub fn build_icns_from_image(src: &Path, dest: &Path) -> Result<()> {
    build_icns_from_image_with_mask(src, dest, None)
}

/// Convert a source image into a multi-size macOS `.icns` icon bundle using an optional
/// `app-icon-roundrect-mask.png` alpha mask for full-bleed square icons.
pub fn build_icns_from_image_with_mask(
    src: &Path,
    dest: &Path,
    mask_png_path: Option<&Path>,
) -> Result<()> {
    let img = image::open(src)
        .with_context(|| format!("opening source image {}", src.display()))?
        .to_rgba8();

    let needs_mask = percent_non_transparent_edge_pixels(&img) > EDGE_OPACITY_MASK_THRESHOLD;
    let loaded_mask = if needs_mask {
        mask_png_path
            .filter(|p| p.is_file())
            .and_then(|p| image::open(p).ok())
            .map(|m| m.to_rgba8())
    } else {
        None
    };

    let mut family = icns::IconFamily::new();
    let targets: &[(u32, icns::IconType)] = &[
        (16, icns::IconType::RGBA32_16x16),
        (32, icns::IconType::RGBA32_32x32),
        (64, icns::IconType::RGBA32_32x32_2x),
        (128, icns::IconType::RGBA32_128x128),
        (256, icns::IconType::RGBA32_256x256),
        (512, icns::IconType::RGBA32_512x512),
    ];

    for &(size, icon_type) in targets {
        let prepared = if needs_mask {
            mask_icon_to_round_rect_with_loaded_mask(&img, size, loaded_mask.as_ref())
        } else {
            image::imageops::resize(&img, size, size, FilterType::Lanczos3)
        };
        let icns_img =
            icns::Image::from_data(icns::PixelFormat::RGBA, size, size, prepared.into_raw())
                .with_context(|| format!("creating {}x{} icns image", size, size))?;
        family
            .add_icon_with_type(&icns_img, icon_type)
            .with_context(|| format!("adding {}x{} icon to family", size, size))?;
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let out_file = File::create(dest)
        .with_context(|| format!("creating icns file {}", dest.display()))?;
    family
        .write(BufWriter::new(out_file))
        .with_context(|| format!("writing icns file {}", dest.display()))?;
    Ok(())
}

fn sanitize_bundle_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| match c {
            '/' | ':' | '\\' | '\0' => '_',
            other => other,
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "Application".into()
    } else {
        cleaned
    }
}

fn sanitize_identifier(name: &str) -> String {
    let out: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "app".into()
    } else {
        trimmed.to_lowercase()
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use std::env;
    use uuid::Uuid;

    #[test]
    fn builds_valid_icns_from_png() {
        let tmp = env::temp_dir().join(format!("cx-engine-icns-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();

        let src_png = tmp.join("icon.png");
        let dest_icns = tmp.join("AppIcon.icns");

        // Generate a simple 64x64 RGBA PNG
        let mut buf: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::new(64, 64);
        for (x, y, pixel) in buf.enumerate_pixels_mut() {
            *pixel = Rgba([(x * 4) as u8, (y * 4) as u8, 180, 255]);
        }
        buf.save(&src_png).unwrap();

        build_icns_from_image(&src_png, &dest_icns).unwrap();
        assert!(dest_icns.is_file());

        let bytes = fs::read(&dest_icns).unwrap();
        assert!(bytes.len() > 8);
        assert_eq!(&bytes[0..4], b"icns", "ICNS file must start with 'icns' magic");

        // Verify icns::IconFamily can parse it back
        let parsed = icns::IconFamily::read(File::open(&dest_icns).unwrap()).unwrap();
        assert!(parsed.available_icons().contains(&icns::IconType::RGBA32_512x512));
        assert!(parsed.available_icons().contains(&icns::IconType::RGBA32_128x128));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rebuilds_macos_launcher_bundles() {
        let tmp = env::temp_dir().join(format!("cx-engine-bundles-test-{}", Uuid::new_v4()));
        let bottles_dir = tmp.join("Bottles");
        let programs_dir = tmp.join("Applications/CrossOver");
        let bottle_dir = bottles_dir.join("Gaming");
        fs::create_dir_all(bottle_dir.join("windata/cxmenu/icons/64x64")).unwrap();
        fs::write(
            bottle_dir.join("system.reg"),
            "WINE REGISTRY Version 2\n#arch=win64\n",
        )
        .unwrap();
        fs::write(
            bottle_dir.join("cxbottle.conf"),
            "[Bottle]\n\"Template\" = \"win10_64\"\n",
        )
        .unwrap();

        let icon_png = bottle_dir.join("windata/cxmenu/icons/64x64/game.png");
        let buf: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(32, 32, Rgba([20, 140, 220, 255]));
        buf.save(&icon_png).unwrap();

        fs::write(
            bottle_dir.join("cxmenu.conf"),
            "[/Windows Applications/My Game]\n\"IsMenu\" = \"0\"\n\"Command\" = \"C:\\\\Game\\\\game.exe\"\n\"Icon\" = \"game\"\n",
        )
        .unwrap();

        let engine = WineEngine::new(
            cx_core::EnginePaths {
                cx_root: tmp.join("cx"),
                app_resources: None,
            },
            cx_core::UserPaths {
                home: tmp.join("home"),
                cx_home: tmp.join("cx_home"),
                bottles_dir,
                managed_bottles_dirs: vec![],
                programs_dir: programs_dir.clone(),
                tie_dir: tmp.join("tie"),
                installer_cache_dir: tmp.join("cache"),
                logs_dir: tmp.join("logs"),
            },
        );

        let bottle = engine.load_bottle("Gaming", &bottle_dir, false, None).unwrap();
        let count = engine.rebuild_programs_folder(&[bottle]).unwrap();
        assert_eq!(count, 1);

        let app_bundle = programs_dir.join("Gaming/My Game.app");
        assert!(app_bundle.join("Contents/Info.plist").is_file());
        assert!(app_bundle.join("Contents/Resources/AppIcon.icns").is_file());
        let launcher_bin = app_bundle.join("Contents/MacOS/launcher");
        assert!(launcher_bin.is_file());
        let mode = fs::metadata(&launcher_bin).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "launcher script must be executable");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn edge_opacity_detection_and_squircle_masking() {
        // 1. Full-bleed opaque square icon -> edge_opacity == 1.0 -> masked & inset
        let opaque_square: RgbaImage =
            ImageBuffer::from_pixel(64, 64, Rgba([220, 40, 40, 255]));
        assert!((percent_non_transparent_edge_pixels(&opaque_square) - 1.0).abs() < 1e-6);

        let masked = mask_icon_to_round_rect(&opaque_square, 128, None);
        assert_eq!(masked.dimensions(), (128, 128));
        // Outer corners and inset margin must be completely transparent
        assert_eq!(masked.get_pixel(0, 0)[3], 0);
        assert_eq!(masked.get_pixel(127, 0)[3], 0);
        assert_eq!(masked.get_pixel(0, 127)[3], 0);
        assert_eq!(masked.get_pixel(127, 127)[3], 0);
        // Corner of inset box (~13, 13) is clipped by the squircle curve
        assert_eq!(masked.get_pixel(14, 14)[3], 0);
        // Center remains fully opaque red
        let center = masked.get_pixel(64, 64);
        assert_eq!(center[3], 255);
        assert!(center[0] > 200);

        // 2. Shaped icon with transparent border -> edge_opacity == 0.0 -> NOT inset/clipped
        let mut shaped: RgbaImage = ImageBuffer::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
        for y in 10..54 {
            for x in 10..54 {
                shaped.put_pixel(x, y, Rgba([30, 180, 90, 255]));
            }
        }
        assert_eq!(percent_non_transparent_edge_pixels(&shaped), 0.0);
        let unmasked = mask_icon_to_round_rect(&shaped, 64, None);
        // Inner corners of the already-shaped icon stay opaque (not double-clipped)
        assert_eq!(unmasked.get_pixel(12, 12)[3], 255);
        assert_eq!(unmasked.get_pixel(0, 0)[3], 0);

        // 3. Verify custom PNG mask file path applies mask alpha cleanly
        let tmp = env::temp_dir().join(format!("cx-engine-mask-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let mask_file = tmp.join("mask.png");
        let mut custom_mask: RgbaImage = ImageBuffer::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
        for y in 16..48 {
            for x in 16..48 {
                custom_mask.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        custom_mask.save(&mask_file).unwrap();

        let with_file_mask = mask_icon_to_round_rect(&opaque_square, 64, Some(&mask_file));
        assert_eq!(with_file_mask.get_pixel(8, 8)[3], 0);
        assert_eq!(with_file_mask.get_pixel(32, 32)[3], 255);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dock_plist_matching_and_removal_handles_encoded_paths() {
        let mut fd = plist::Dictionary::new();
        fd.insert(
            "_CFURLString".into(),
            plist::Value::String(
                "file:///Users/kawase/Applications/CrossOver/Steam/My%20Game.app/".into(),
            ),
        );
        let mut td = plist::Dictionary::new();
        td.insert("file-data".into(), plist::Value::Dictionary(fd));
        let mut item = plist::Dictionary::new();
        item.insert("tile-data".into(), plist::Value::Dictionary(td));
        let mut root = plist::Dictionary::new();
        root.insert(
            "persistent-apps".into(),
            plist::Value::Array(vec![plist::Value::Dictionary(item)]),
        );
        let mut val = plist::Value::Dictionary(root);

        let target = PathBuf::from("/Users/kawase/Applications/CrossOver/Steam/My Game.app");
        assert!(dock_plist_contains_path(&val, &target));
        assert!(remove_path_from_dock_plist(&mut val, &target));
        assert!(!dock_plist_contains_path(&val, &target));
    }
}
