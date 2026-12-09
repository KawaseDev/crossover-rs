use anyhow::{Result, anyhow};
use cx_core::{
    BottleInfo, ControlPanelEntry, ControlPanelKind, CxIni, InstalledSoftware, LauncherEntry,
    RunOptions,
};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::runtime::WineEngine;

const PREFERRED_ICON_SIZES: &[&str] = &[
    "512x512", "256x256", "128x128", "64x64", "48x48", "32x32", "16x16",
];

impl WineEngine {
    /// Load launchers for a bottle from `cxmenu.conf` (and `desktopdata/cxmenu/cxmenu_macosx.plist`),
    /// resolving icons under `windata/cxmenu/icons/`. Falls back to scanning Start Menu and Desktop
    /// `.lnk` files when `cxmenu.conf` produces no launchers.
    pub fn load_bottle_launchers(&self, bottle_name: &str, bottle_dir: &Path) -> Vec<LauncherEntry> {
        let mut launchers = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        // 1. Parse cxmenu.conf
        let cxmenu_path = bottle_dir.join("cxmenu.conf");
        if cxmenu_path.is_file() {
            if let Ok(ini) = CxIni::load(&cxmenu_path) {
                for entry in parse_cxmenu_ini(bottle_name, bottle_dir, &ini) {
                    if seen_ids.insert(entry.id.clone()) {
                        launchers.push(entry);
                    }
                }
            }
        }

        // 2. Supplement from desktopdata/cxmenu/cxmenu_macosx.plist if present
        let plist_path = bottle_dir.join("desktopdata/cxmenu/cxmenu_macosx.plist");
        if plist_path.is_file() {
            if let Ok(val) = plist::Value::from_file(&plist_path) {
                for entry in parse_cxmenu_plist(bottle_name, bottle_dir, &val) {
                    if seen_ids.insert(entry.id.clone()) {
                        launchers.push(entry);
                    }
                }
            }
        }

        // 3. Fallback: scan Start Menu & Desktop for .lnk shortcuts if empty
        if launchers.is_empty() {
            for entry in scan_fallback_lnk_files(bottle_name, bottle_dir) {
                if seen_ids.insert(entry.id.clone()) {
                    launchers.push(entry);
                }
            }
        }

        launchers.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        launchers
    }

    /// Run `winemenubuilder.exe --cx-dump-menus --cx-all-menus`, parse its INI output,
    /// update `cxmenu.conf`, and return the refreshed launcher list.
    pub fn sync_bottle_menus(&self, bottle: &BottleInfo) -> Result<Vec<LauncherEntry>> {
        let output = self.run_wl_app(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            "winemenubuilder.exe",
            &["--cx-dump-menus", "--cx-all-menus"],
            &[],
            true,
        )?;

        if output.status_code != 0 && output.stdout.trim().is_empty() {
            return Err(anyhow!(
                "winemenubuilder.exe failed (exit {}): {}",
                output.status_code,
                output.stderr.trim()
            ));
        }

        let mut dumped = CxIni::parse(&output.stdout);
        let conf_path = bottle.path.join("cxmenu.conf");

        // Preserve any user-created custom entries from the previous cxmenu.conf
        if conf_path.is_file() {
            if let Ok(existing) = CxIni::load(&conf_path) {
                for sec in existing.sections() {
                    if existing.get(&sec, "Custom") == Some("1")
                        && dumped.section_entries(&sec).is_empty()
                    {
                        for (k, v) in existing.section_entries(&sec) {
                            dumped.set(&sec, &k, &v);
                        }
                    }
                }
            }
        }

        if !dumped.sections().is_empty() {
            dumped.save(&conf_path)?;
        }

        Ok(self.load_bottle_launchers(&bottle.name, &bottle.path))
    }

    /// Return standard control panels plus any additional `.cpl` applets discovered via
    /// `cxcplinfo.exe --all <tmp_ini> <tmp_dir>` (excluding `appwiz.cpl/0` and `desk.cpl/0`).
    pub fn discover_control_panels(&self, bottle: &BottleInfo) -> Vec<ControlPanelEntry> {
        let mut items = ControlPanelEntry::standard_items();
        if !self.engine.wineloader().is_file() {
            return items;
        }

        let tmp_dir = env::temp_dir().join(format!("cx-cpl-{}", Uuid::new_v4()));
        if fs::create_dir_all(&tmp_dir).is_err() {
            return items;
        }
        let tmp_ini = tmp_dir.join("cxcplinfo.ini");

        let tmp_ini_str = tmp_ini.to_string_lossy().into_owned();
        let tmp_dir_str = tmp_dir.to_string_lossy().into_owned();

        let res = self.run_wl_app(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            "cxcplinfo.exe",
            &["--all", &tmp_ini_str, &tmp_dir_str],
            &[],
            true,
        );

        if res.is_ok() && tmp_ini.is_file() {
            if let Ok(ini) = CxIni::load(&tmp_ini) {
                let mut existing_ids: HashSet<String> = items
                    .iter()
                    .map(|c| c.id.to_lowercase())
                    .collect();

                for sec in ini.sections() {
                    let sec_lower = sec.to_lowercase();
                    if sec_lower == "appwiz.cpl/0"
                        || sec_lower == "desk.cpl/0"
                        || sec_lower == "joy.cpl/0"
                        || sec_lower == "inetcpl.cpl/0"
                    {
                        continue;
                    }

                    let (cpl, index) = parse_cpl_section_id(&sec, &ini);
                    if cpl.is_empty() {
                        continue;
                    }
                    let cpl_lower = cpl.to_lowercase();
                    if (cpl_lower == "appwiz.cpl" || cpl_lower == "desk.cpl") && index == 0 {
                        continue;
                    }
                    if existing_ids.contains(&cpl_lower)
                        || existing_ids.contains(&format!("{}/{}", cpl_lower, index))
                    {
                        continue;
                    }

                    let name = ini
                        .get(&sec, "Name")
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&cpl)
                        .to_string();
                    let tooltip = ini
                        .get(&sec, "Info")
                        .or_else(|| ini.get(&sec, "Description"))
                        .unwrap_or(&name)
                        .to_string();

                    let id = format!("{}/{}", cpl, index);
                    existing_ids.insert(id.to_lowercase());
                    items.push(ControlPanelEntry {
                        id,
                        name,
                        tooltip,
                        kind: ControlPanelKind::CplApplet { cpl, index },
                        symbol_name: "slider.horizontal.3".into(),
                    });
                }
            }
        }

        let _ = fs::remove_dir_all(&tmp_dir);
        items
    }

    /// Launch a built-in or discovered `.cpl` control panel tool inside the bottle.
    pub fn launch_control_panel(&self, bottle: &BottleInfo, cp: &ControlPanelEntry) -> Result<()> {
        match &cp.kind {
            ControlPanelKind::WineCfg => {
                self.run_wl_app(
                    &bottle.name,
                    &bottle.path,
                    !bottle.is_32bit,
                    "winecfg.exe",
                    &[],
                    &[],
                    false,
                )?;
            }
            ControlPanelKind::GameControllers => {
                self.run_wl_app(
                    &bottle.name,
                    &bottle.path,
                    !bottle.is_32bit,
                    "control.exe",
                    &["joy.cpl"],
                    &[],
                    false,
                )?;
            }
            ControlPanelKind::SimulateReboot => {
                self.simulate_reboot(bottle)?;
            }
            ControlPanelKind::TaskManager => {
                self.run_wl_app(
                    &bottle.name,
                    &bottle.path,
                    !bottle.is_32bit,
                    "taskmgr.exe",
                    &[],
                    &[],
                    false,
                )?;
            }
            ControlPanelKind::InternetSettings => {
                self.run_wl_app(
                    &bottle.name,
                    &bottle.path,
                    !bottle.is_32bit,
                    "control.exe",
                    &["inetcpl.cpl"],
                    &[],
                    false,
                )?;
            }
            ControlPanelKind::CplApplet { cpl, index } => {
                if *index == 0 {
                    self.run_wl_app(
                        &bottle.name,
                        &bottle.path,
                        !bottle.is_32bit,
                        "control.exe",
                        &[cpl.as_str()],
                        &[],
                        false,
                    )?;
                } else {
                    let arg = format!("{},@{}", cpl, index);
                    self.run_wl_app(
                        &bottle.name,
                        &bottle.path,
                        !bottle.is_32bit,
                        "rundll32.exe",
                        &["shell32.dll,Control_RunDLL", &arg],
                        &[],
                        false,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Launch a `LauncherEntry`, optionally overriding environment/logging options via `RunOptions`.
    pub fn launch_entry(
        &self,
        bottle: &BottleInfo,
        entry: &LauncherEntry,
        opts: Option<&RunOptions>,
    ) -> Result<()> {
        let mut run_opts = opts.cloned().unwrap_or_default();
        run_opts.bottle = bottle.name.clone();

        if !entry.command.is_empty() && !entry.command.to_lowercase().ends_with(".lnk") {
            run_opts.command = entry.command.clone();
            if run_opts.extra_args.is_empty() && !entry.args.is_empty() {
                run_opts.extra_args = split_windows_args(&entry.args);
            }
        } else if !entry.shortcut_path.is_empty() {
            run_opts.command = entry.shortcut_path.clone();
            run_opts.use_start = true;
        } else if !entry.command.is_empty() {
            run_opts.command = entry.command.clone();
            run_opts.use_start = true;
        } else {
            run_opts.command = entry.raw_path.clone();
            run_opts.use_start = true;
        }

        if run_opts.workdir.as_deref().map(str::trim).unwrap_or("").is_empty()
            && !entry.workdir.is_empty()
        {
            run_opts.workdir = Some(entry.workdir.clone());
        }

        self.run_command(bottle, &run_opts, false)?;
        Ok(())
    }

    /// Save a custom command as a launcher shortcut in the bottle's Start Menu (via `cxmklnk.exe`)
    /// and `cxmenu.conf`, then sync menus.
    pub fn save_command_as_launcher(
        &self,
        bottle: &BottleInfo,
        name: &str,
        command: &str,
        args: &str,
        workdir: Option<&str>,
    ) -> Result<LauncherEntry> {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(anyhow!("Launcher name cannot be empty."));
        }
        if command.trim().is_empty() {
            return Err(anyhow!("Launcher command cannot be empty."));
        }

        let safe_file: String = trimmed_name
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                other => other,
            })
            .collect();

        let programs_unix = bottle
            .drive_c()
            .join("ProgramData/Microsoft/Windows/Start Menu/Programs");
        fs::create_dir_all(&programs_unix)?;

        let win_lnk_path = format!(
            "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\{}.lnk",
            safe_file
        );

        // Try creating a real Windows .lnk via cxmklnk.exe when wineloader is available
        if self.engine.wineloader().is_file() {
            let mut mk_args: Vec<String> = vec![
                "--create".into(),
                win_lnk_path.clone(),
                "--target".into(),
                command.to_string(),
                "--description".into(),
                trimmed_name.to_string(),
            ];
            if !args.trim().is_empty() {
                mk_args.push("--args".into());
                mk_args.push(args.to_string());
            }
            if let Some(wd) = workdir.filter(|w| !w.trim().is_empty()) {
                mk_args.push("--workdir".into());
                mk_args.push(wd.to_string());
            }
            let mk_refs: Vec<&str> = mk_args.iter().map(String::as_str).collect();
            let _ = self.run_wl_app(
                &bottle.name,
                &bottle.path,
                !bottle.is_32bit,
                "cxmklnk.exe",
                &mk_refs,
                &[],
                true,
            );
        }

        // Write entry into cxmenu.conf so it's immediately available and preserved across syncs
        let section = format!("/Windows Applications/{}", trimmed_name);
        let conf_path = bottle.path.join("cxmenu.conf");
        let mut ini = if conf_path.is_file() {
            CxIni::load(&conf_path).unwrap_or_default()
        } else {
            CxIni::default()
        };
        ini.set(&section, "IsMenu", "0");
        ini.set(&section, "Name", trimmed_name);
        ini.set(&section, "Command", command);
        ini.set(&section, "Args", args);
        ini.set(&section, "WorkDir", workdir.unwrap_or(""));
        ini.set(&section, "Shortcut", &win_lnk_path);
        ini.set(&section, "Description", trimmed_name);
        ini.set(&section, "Custom", "1");
        ini.save(&conf_path)?;

        // Sync menus best-effort if engine binaries exist
        if self.engine.wineloader().is_file() {
            let _ = self.sync_bottle_menus(bottle);
        }

        let launchers = self.load_bottle_launchers(&bottle.name, &bottle.path);
        if let Some(found) = launchers
            .into_iter()
            .find(|l| l.raw_path == section || l.name == trimmed_name)
        {
            return Ok(found);
        }

        Ok(LauncherEntry {
            id: format!("{}::{}", bottle.name, section),
            name: trimmed_name.to_string(),
            bottle_name: bottle.name.clone(),
            raw_path: section,
            shortcut_path: win_lnk_path,
            command: command.to_string(),
            args: args.to_string(),
            workdir: workdir.unwrap_or("").to_string(),
            icon_path: None,
            description: trimmed_name.to_string(),
        })
    }

    /// Run a program's Windows uninstaller (or Wine's `uninstaller.exe` if no command is recorded).
    pub fn uninstall_software(&self, bottle: &BottleInfo, sw: &InstalledSoftware) -> Result<()> {
        if let Some(ref uninstall_cmd) = sw.uninstall_string {
            if !uninstall_cmd.trim().is_empty() {
                self.run_wl_app(
                    &bottle.name,
                    &bottle.path,
                    !bottle.is_32bit,
                    "cmd.exe",
                    &["/C", uninstall_cmd],
                    &[],
                    false,
                )?;
                return Ok(());
            }
        }

        self.run_wl_app(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            "uninstaller.exe",
            &[],
            &[],
            false,
        )?;
        Ok(())
    }
}

/// Parse launchers from a `CxIni` representing `cxmenu.conf`.
pub(crate) fn parse_cxmenu_ini(
    bottle_name: &str,
    bottle_dir: &Path,
    ini: &CxIni,
) -> Vec<LauncherEntry> {
    let mut out = Vec::new();
    for sec in ini.sections() {
        // Skip metadata/header sections
        if sec.eq_ignore_ascii_case("Menu")
            || sec.eq_ignore_ascii_case("Version")
            || sec.eq_ignore_ascii_case("CrossOver")
        {
            continue;
        }
        let command = ini
            .get(&sec, "Command")
            .or_else(|| ini.get(&sec, "Exec"))
            .or_else(|| ini.get(&sec, "Path"))
            .unwrap_or("")
            .trim()
            .to_string();
        let shortcut_path = ini
            .get(&sec, "Shortcut")
            .or_else(|| ini.get(&sec, "Link"))
            .or_else(|| ini.get(&sec, "RawPath"))
            .unwrap_or_else(|| {
                if sec.to_lowercase().ends_with(".lnk") {
                    sec.as_str()
                } else {
                    ""
                }
            })
            .trim()
            .to_string();

        // Must have either a command or a shortcut to be launchable
        if command.is_empty() && shortcut_path.is_empty() {
            continue;
        }
        // Skip pure submenu folders (winemenubuilder sets IsMenu=1 on Start Menu entries,
        // so only skip when there's no Path/Command/Shortcut, which we already checked above)
        // Skip Desktop duplicate shortcuts when a Start Menu entry exists for the same target
        let is_desktop = ini.get(&sec, "IsMenu").map(str::trim) == Some("0")
            && sec.to_lowercase().contains("\\desktop\\");
        if is_desktop
            && ini.sections().iter().any(|other| {
                other != &sec
                    && ini.get(other, "IsMenu").map(str::trim) == Some("1")
                    && !command.is_empty()
                    && ini
                        .get(other, "Path")
                        .map(|p| p.trim().eq_ignore_ascii_case(&command))
                        .unwrap_or(false)
            })
        {
            continue;
        }

        let name = ini
            .get(&sec, "Name")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                let raw = derive_name_from_section(&sec);
                raw.strip_suffix(".lnk")
                    .or_else(|| raw.strip_suffix(".LNK"))
                    .unwrap_or(&raw)
                    .to_string()
            });

        let args = ini.get(&sec, "Args").unwrap_or("").trim().to_string();
        let workdir = ini.get(&sec, "WorkDir").unwrap_or("").trim().to_string();
        let description = ini
            .get(&sec, "Description")
            .unwrap_or(&name)
            .trim()
            .to_string();
        let icon_name = ini.get(&sec, "Icon").map(str::trim).filter(|s| !s.is_empty());
        let icon_path = icon_name.and_then(|icon| resolve_icon_path(bottle_dir, icon));

        out.push(LauncherEntry {
            id: format!("{}::{}", bottle_name, sec),
            name,
            bottle_name: bottle_name.to_string(),
            raw_path: sec,
            shortcut_path,
            command,
            args,
            workdir,
            icon_path,
            description,
        });
    }
    out
}

fn parse_cxmenu_plist(
    bottle_name: &str,
    bottle_dir: &Path,
    val: &plist::Value,
) -> Vec<LauncherEntry> {
    let mut out = Vec::new();
    let Some(root) = val.as_dictionary() else {
        return out;
    };

    for (key, item) in root {
        let Some(dict) = item.as_dictionary() else {
            continue;
        };
        if dict.get("IsMenu").and_then(|v| v.as_boolean()) == Some(true) {
            continue;
        }
        let command = dict
            .get("Command")
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .trim()
            .to_string();
        let shortcut_path = dict
            .get("Shortcut")
            .or_else(|| dict.get("RawPath"))
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .trim()
            .to_string();
        if command.is_empty() && shortcut_path.is_empty() {
            continue;
        }

        let name = dict
            .get("Name")
            .and_then(|v| v.as_string())
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| derive_name_from_section(key));

        let args = dict
            .get("Args")
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .to_string();
        let workdir = dict
            .get("WorkDir")
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .to_string();
        let description = dict
            .get("Description")
            .and_then(|v| v.as_string())
            .unwrap_or(&name)
            .to_string();
        let icon_path = dict
            .get("Icon")
            .and_then(|v| v.as_string())
            .and_then(|icon| resolve_icon_path(bottle_dir, icon));

        out.push(LauncherEntry {
            id: format!("{}::{}", bottle_name, key),
            name,
            bottle_name: bottle_name.to_string(),
            raw_path: key.clone(),
            shortcut_path,
            command,
            args,
            workdir,
            icon_path,
            description,
        });
    }
    out
}

fn scan_fallback_lnk_files(bottle_name: &str, bottle_dir: &Path) -> Vec<LauncherEntry> {
    let drive_c = bottle_dir.join("drive_c");
    let search_dirs = [
        drive_c.join("ProgramData/Microsoft/Windows/Start Menu"),
        drive_c.join("users/crossover/AppData/Roaming/Microsoft/Windows/Start Menu"),
        drive_c.join("users/crossover/Start Menu"),
        drive_c.join("users/crossover/Desktop"),
        drive_c.join("users/Public/Desktop"),
    ];

    let mut out = Vec::new();
    for dir in &search_dirs {
        if !dir.is_dir() {
            continue;
        }
        for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path();
            let is_lnk = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("lnk"))
                .unwrap_or(false);
            if !is_lnk {
                continue;
            }
            let name = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Shortcut")
                .to_string();
            let Ok(rel_c) = p.strip_prefix(&drive_c) else {
                continue;
            };
            let win_path = format!(
                "C:\\{}",
                rel_c.to_string_lossy().replace('/', "\\")
            );
            out.push(LauncherEntry {
                id: format!("{}::{}", bottle_name, win_path),
                name: name.clone(),
                bottle_name: bottle_name.to_string(),
                raw_path: win_path.clone(),
                shortcut_path: win_path.clone(),
                command: win_path,
                args: String::new(),
                workdir: String::new(),
                icon_path: None,
                description: name,
            });
        }
    }
    out
}

/// Resolve an icon name against `<bottle>/windata/cxmenu/icons/` (preferring larger resolutions
/// from 512x512 down to 32x32) and fallback directories.
pub(crate) fn resolve_icon_path(bottle_dir: &Path, icon_name: &str) -> Option<PathBuf> {
    let direct = Path::new(icon_name);
    if direct.is_absolute() && direct.is_file() {
        return Some(direct.to_path_buf());
    }

    let icon_roots = [
        bottle_dir.join("windata/cxmenu/icons"),
        bottle_dir.join("desktopdata/cxmenu/icons"),
    ];

    let extensions = ["png", "icns", "ico", "bmp", "xpm"];

    for root in &icon_roots {
        if !root.is_dir() {
            continue;
        }

        // Check resolution subdirectories in descending order (both `<size>/` and `hicolor/<size>/apps/`)
        for size in PREFERRED_ICON_SIZES {
            for size_dir in [root.join(size), root.join("hicolor").join(size).join("apps")] {
                if !size_dir.is_dir() {
                    continue;
                }
                let exact = size_dir.join(icon_name);
                if exact.is_file() {
                    return Some(exact);
                }
                for ext in &extensions {
                    let candidate = size_dir.join(format!("{}.{}", icon_name, ext));
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }

        // Check directly inside icons root
        let exact = root.join(icon_name);
        if exact.is_file() {
            return Some(exact);
        }
        for ext in &extensions {
            let candidate = root.join(format!("{}.{}", icon_name, ext));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

fn derive_name_from_section(section: &str) -> String {
    let trimmed = section.trim().trim_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("Application")
        .to_string()
}

fn parse_cpl_section_id(sec: &str, ini: &CxIni) -> (String, u32) {
    if let Some(cpl) = ini.get(sec, "Cpl") {
        let index = ini
            .get(sec, "Index")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        return (cpl.trim().to_string(), index);
    }
    if let Some((cpl, idx_str)) = sec.rsplit_once('/') {
        let index = idx_str.trim().parse::<u32>().unwrap_or(0);
        return (cpl.trim().to_string(), index);
    }
    (sec.trim().to_string(), 0)
}

/// Split a Windows/shell-style argument string respecting double and single quotes.
pub(crate) fn split_windows_args(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if let Some(q) = in_quote {
            if c == q {
                in_quote = None;
            } else if c == '\\' && q == '"' && chars.peek() == Some(&'"') {
                current.push('"');
                chars.next();
            } else {
                current.push(c);
            }
        } else if c == '"' || c == '\'' {
            in_quote = Some(c);
        } else if c.is_whitespace() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cx_core::{EnginePaths, UserPaths};

    #[test]
    fn parses_cxmenu_conf_and_prefers_highest_res_icon() {
        let tmp = env::temp_dir().join(format!("cx-engine-menu-test-{}", Uuid::new_v4()));
        let bottle_dir = tmp.join("SteamBottle");
        fs::create_dir_all(bottle_dir.join("windata/cxmenu/icons/32x32")).unwrap();
        fs::create_dir_all(bottle_dir.join("windata/cxmenu/icons/256x256")).unwrap();
        fs::create_dir_all(bottle_dir.join("windata/cxmenu/icons/512x512")).unwrap();

        fs::write(bottle_dir.join("windata/cxmenu/icons/32x32/steam.png"), b"32").unwrap();
        fs::write(bottle_dir.join("windata/cxmenu/icons/256x256/steam.png"), b"256").unwrap();
        fs::write(bottle_dir.join("windata/cxmenu/icons/512x512/steam.png"), b"512").unwrap();
        fs::write(bottle_dir.join("windata/cxmenu/icons/32x32/notepad.png"), b"32").unwrap();

        let cxmenu = r#"[Menu]
"Version" = "1.0"

[/Windows Applications/Steam]
"IsMenu" = "1"

[/Windows Applications/Steam/Steam]
"IsMenu" = "0"
"Command" = "C:\\Program Files (x86)\\Steam\\steam.exe"
"Args" = "-nofriendsui -silent"
"WorkDir" = "C:\\Program Files (x86)\\Steam"
"Description" = "Valve Steam Client"
"Icon" = "steam"
"Shortcut" = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Steam\\Steam.lnk"

[/Windows Applications/Notepad]
"IsMenu" = "0"
"Command" = "C:\\windows\\notepad.exe"
"Icon" = "notepad"
"#;
        fs::write(bottle_dir.join("cxmenu.conf"), cxmenu).unwrap();

        let engine = WineEngine::new(
            EnginePaths {
                cx_root: tmp.join("cx"),
                app_resources: None,
            },
            UserPaths {
                home: tmp.clone(),
                cx_home: tmp.clone(),
                bottles_dir: tmp.clone(),
                managed_bottles_dirs: vec![],
                programs_dir: tmp.join("Apps"),
                tie_dir: tmp.join("tie"),
                installer_cache_dir: tmp.join("cache"),
                logs_dir: tmp.join("logs"),
            },
        );

        let launchers = engine.load_bottle_launchers("SteamBottle", &bottle_dir);
        assert_eq!(launchers.len(), 2);

        // Sorted alphabetically: Notepad then Steam
        assert_eq!(launchers[0].name, "Notepad");
        assert_eq!(
            launchers[0].icon_path,
            Some(bottle_dir.join("windata/cxmenu/icons/32x32/notepad.png"))
        );

        assert_eq!(launchers[1].name, "Steam");
        assert_eq!(launchers[1].command, "C:\\Program Files (x86)\\Steam\\steam.exe");
        assert_eq!(launchers[1].args, "-nofriendsui -silent");
        assert_eq!(launchers[1].description, "Valve Steam Client");
        assert_eq!(
            launchers[1].icon_path,
            Some(bottle_dir.join("windata/cxmenu/icons/512x512/steam.png"))
        );

        // Test fallback .lnk scanning when cxmenu.conf is absent
        let bottle2 = tmp.join("FallbackBottle");
        let lnk_dir = bottle2.join("drive_c/ProgramData/Microsoft/Windows/Start Menu/Programs/Tools");
        fs::create_dir_all(&lnk_dir).unwrap();
        fs::write(lnk_dir.join("MyTool.lnk"), b"dummy-lnk").unwrap();

        let fallback = engine.load_bottle_launchers("FallbackBottle", &bottle2);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].name, "MyTool");
        assert!(fallback[0].shortcut_path.ends_with("Tools\\MyTool.lnk"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
