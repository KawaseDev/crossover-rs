use anyhow::{Context, Result, anyhow};
use cx_core::{BottleInfo, CxIni};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::launchers::build_icns_from_image;
use crate::runtime::WineEngine;

pub const DEFAULT_EXT_IGNORE_LIST: &str = "exe:htm:html:lnk:txt:url";
pub const DEFAULT_MIME_IGNORE_LIST: &str = "application/x-crossover-doc:application/x-gettext:text/html:text/plain:text/x-gettext-translation-template";
const LSREGISTER_PATH: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

/// A file-type association discovered inside a bottle (1-to-1 with `cxassoc` / `CXAssocMacOSX`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAssociation {
    pub id: String,
    pub extension: String,
    pub mime_type: String,
    pub class_name: String,
    pub verb: String,
    pub verb_name: String,
    pub app_name: String,
    pub description: String,
    pub command: String,
    pub icon_path: Option<PathBuf>,
    pub mode: String,
}

/// Filtering and MIME aliasing configuration loaded from `etc/CrossOver.conf`.
#[derive(Debug, Clone)]
pub struct AssocFilterConfig {
    pub ext_ignore: Vec<String>,
    pub mime_ignore: HashSet<String>,
    pub mime_aliases: HashMap<String, Vec<String>>,
}

impl Default for AssocFilterConfig {
    fn default() -> Self {
        Self::from_ini(&CxIni::default())
    }
}

impl AssocFilterConfig {
    /// Load `ExtIgnoreList`, `MIMEIgnoreList`, and `[MIMEAliases]` from `CrossOver.conf`,
    /// falling back to CrossOver 26.3's built-in defaults when keys are absent.
    pub fn load(conf_path: &Path) -> Self {
        let ini = if conf_path.is_file() {
            CxIni::load(conf_path).unwrap_or_default()
        } else {
            CxIni::default()
        };
        Self::from_ini(&ini)
    }

    pub fn from_ini(ini: &CxIni) -> Self {
        let ext_raw = ini
            .get("CrossOver", "ExtIgnoreList")
            .unwrap_or(DEFAULT_EXT_IGNORE_LIST);
        let ext_ignore: Vec<String> = ext_raw
            .split(':')
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let mime_raw = ini
            .get("CrossOver", "MIMEIgnoreList")
            .unwrap_or(DEFAULT_MIME_IGNORE_LIST);
        let mime_ignore: HashSet<String> = mime_raw
            .split(':')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        // Build bidirectional sorted alias groups matching `cxassoc` lines 1319-1344.
        let mut groups: Vec<BTreeSet<String>> = Vec::new();
        for (name, value) in ini.section_entries("MIMEAliases") {
            let mut members = Vec::new();
            let primary = name.trim().to_ascii_lowercase();
            if valid_mime_type(&primary) {
                members.push(primary);
            }
            for alias in value.split(';') {
                let a = alias.trim().to_ascii_lowercase();
                if valid_mime_type(&a) {
                    members.push(a);
                }
            }
            if members.is_empty() {
                continue;
            }
            // Merge into any existing group sharing a member
            let mut merged_idx: Option<usize> = None;
            let mut i = 0;
            while i < groups.len() {
                if members.iter().any(|m| groups[i].contains(m)) {
                    if let Some(target) = merged_idx {
                        let moved = std::mem::take(&mut groups[i]);
                        groups[target].extend(moved);
                        groups.remove(i);
                        continue;
                    } else {
                        merged_idx = Some(i);
                    }
                }
                i += 1;
            }
            match merged_idx {
                Some(idx) => groups[idx].extend(members),
                None => groups.push(members.into_iter().collect()),
            }
        }

        let mut mime_aliases: HashMap<String, Vec<String>> = HashMap::new();
        for group in groups {
            let sorted: Vec<String> = group.into_iter().collect();
            for mt in &sorted {
                mime_aliases.insert(mt.clone(), sorted.clone());
            }
        }

        Self {
            ext_ignore,
            mime_ignore,
            mime_aliases,
        }
    }

    pub fn is_ext_ignored(&self, ext: &str) -> bool {
        let norm = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        self.ext_ignore.iter().any(|pat| pat == &norm)
    }

    pub fn is_mime_ignored(&self, mime: &str) -> bool {
        self.mime_ignore.contains(&mime.trim().to_ascii_lowercase())
    }

    /// Return all known MIME types for `mime` including itself and all non-ignored aliases.
    pub fn expand_mime_aliases(&self, mime: &str) -> Vec<String> {
        let lower = mime.trim().to_ascii_lowercase();
        if !valid_mime_type(&lower) || self.is_mime_ignored(&lower) {
            return Vec::new();
        }
        let mut out = BTreeSet::new();
        out.insert(lower.clone());
        if let Some(group) = self.mime_aliases.get(&lower) {
            for alias in group {
                if !self.is_mime_ignored(alias) {
                    out.insert(alias.clone());
                }
            }
        }
        out.into_iter().collect()
    }
}

impl WineEngine {
    /// Scan a bottle's Windows file associations via `assocscan.exe`, update `cxassoc.conf`
    /// and `desktopdata/cxassoc/cxassoc_macosx.plist`, regenerate the per-bottle macOS
    /// `CrossOver Helper (<Bottle>).app`, and register it with LaunchServices (`lsregister -f`).
    pub fn sync_bottle_associations(&self, bottle: &BottleInfo) -> Result<Vec<FileAssociation>> {
        let icon_dir = bottle.path.join("windata/Associations");
        fs::create_dir_all(&icon_dir)
            .with_context(|| format!("creating {}", icon_dir.display()))?;

        let icon_dir_str = icon_dir.to_string_lossy().into_owned();
        let output = self
            .run_wl_app(
                &bottle.name,
                &bottle.path,
                !bottle.is_32bit,
                "assocscan.exe",
                &["--scan", "--icon-dir", &icon_dir_str],
                &[],
                true,
            )
            .context("running assocscan.exe")?;

        if output.status_code != 0 {
            return Err(anyhow!(
                "assocscan.exe failed for bottle '{}' (exit {}): {}",
                bottle.name,
                output.status_code,
                output.stderr.trim()
            ));
        }

        let filters = AssocFilterConfig::load(&self.engine.crossover_conf());
        let conf_path = bottle.path.join("cxassoc.conf");
        let existing_ini = if conf_path.is_file() {
            CxIni::load(&conf_path).unwrap_or_default()
        } else {
            CxIni::default()
        };

        let (updated_ini, associations, active_icons) = parse_and_merge_assocscan(
            &output.stdout,
            &existing_ini,
            &filters,
            &icon_dir,
            "alternative",
        );

        updated_ini.save(&conf_path)?;

        // Delete obsolete .png / .xpm icons no longer referenced by assocscan (matching cxassoc)
        if let Ok(entries) = fs::read_dir(&icon_dir) {
            for entry in entries.flatten() {
                if let Some(fname) = entry.file_name().to_str() {
                    let lower = fname.to_ascii_lowercase();
                    if (lower.ends_with(".png") || lower.ends_with(".xpm"))
                        && !active_icons.contains(fname)
                    {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }

        // Write <bottle>/desktopdata/cxassoc/cxassoc_macosx.plist
        let tag = bottle_tag(bottle);
        let plist_path = bottle.path.join("desktopdata/cxassoc/cxassoc_macosx.plist");
        let plist_val = build_cxassoc_macosx_plist(
            &tag,
            &bottle.name,
            &bottle.path,
            &self.engine.cx_root,
            &associations,
            &filters,
        );
        if let Some(val) = plist_val {
            if let Some(parent) = plist_path.parent() {
                fs::create_dir_all(parent)?;
            }
            val.to_file_xml(&plist_path)
                .with_context(|| format!("writing {}", plist_path.display()))?;
        } else if plist_path.is_file() {
            let _ = fs::remove_file(&plist_path);
        }

        // Generate/update per-bottle macOS association helper and register with lsregister
        self.sync_bottle_helper_app(bottle, &tag, &associations, &filters)?;

        Ok(associations)
    }

    /// Load a bottle's file associations from `cxassoc.conf` (or fallback to
    /// `desktopdata/cxassoc/cxassoc_macosx.plist`).
    pub fn load_bottle_associations(&self, bottle: &BottleInfo) -> Vec<FileAssociation> {
        let icon_dir = bottle.path.join("windata/Associations");
        let conf_path = bottle.path.join("cxassoc.conf");
        if conf_path.is_file() {
            if let Ok(ini) = CxIni::load(&conf_path) {
                let assocs = parse_cxassoc_conf(&ini, &icon_dir);
                if !assocs.is_empty() {
                    return assocs;
                }
            }
        }

        let plist_path = bottle.path.join("desktopdata/cxassoc/cxassoc_macosx.plist");
        if plist_path.is_file() {
            if let Ok(val) = plist::Value::from_file(&plist_path) {
                return parse_cxassoc_macosx_plist(&val, &bottle.path, &self.engine.cx_root);
            }
        }

        Vec::new()
    }

    /// Register a Windows file extension inside a bottle to launch a native macOS command
    /// via `cxnative.exe`, faithfully porting `bin/cxwinassoc`.
    pub fn register_windows_native_assoc(
        &self,
        bottle: &BottleInfo,
        ext: &str,
        native_command: &str,
    ) -> Result<()> {
        let reg_script = build_cxwinassoc_reg_script(ext, native_command, None)?;
        let out = self.run_regedit_stdin(bottle, &reg_script)?;
        if out.status_code != 0 {
            return Err(anyhow!(
                "regedit.exe failed registering '{}' (exit {}): {}",
                ext,
                out.status_code,
                out.stderr.trim()
            ));
        }
        Ok(())
    }

    /// Generate or update `~/Library/Application Support/CrossOver/Helpers/CrossOver Helper (<Bottle>).app`
    /// and register it with LaunchServices (`lsregister -f`).
    pub fn sync_bottle_helper_app(
        &self,
        bottle: &BottleInfo,
        tag: &str,
        associations: &[FileAssociation],
        filters: &AssocFilterConfig,
    ) -> Result<PathBuf> {
        let helpers_dir = self.user.cx_home.join("Helpers");
        fs::create_dir_all(&helpers_dir)
            .with_context(|| format!("creating {}", helpers_dir.display()))?;

        let helper_name = format!("CrossOver Helper ({})", sanitize_helper_name(&bottle.name));
        let app_dir = helpers_dir.join(format!("{}.app", helper_name));

        let active: Vec<&FileAssociation> = associations
            .iter()
            .filter(|a| a.mode != "ignore" && a.mode != "mime")
            .collect();

        if active.is_empty() {
            if app_dir.exists() {
                let _ = fs::remove_dir_all(&app_dir);
            }
            return Ok(app_dir);
        }

        let contents_dir = app_dir.join("Contents");
        let macos_dir = contents_dir.join("MacOS");
        let resources_dir = contents_dir.join("Resources");
        fs::create_dir_all(&macos_dir)?;
        fs::create_dir_all(&resources_dir)?;

        // Build per-type .icns icons and CFBundleDocumentTypes entries
        let mut doc_types: Vec<plist::Value> = Vec::new();
        let mut icon_cache: HashMap<PathBuf, String> = HashMap::new();

        for assoc in &active {
            let mut doc = plist::Dictionary::new();
            let type_name = if !assoc.description.is_empty() {
                assoc.description.clone()
            } else {
                format!("{} Document", assoc.extension.to_ascii_uppercase())
            };
            doc.insert("CFBundleTypeName".into(), plist::Value::String(type_name));
            doc.insert(
                "CFBundleTypeExtensions".into(),
                plist::Value::Array(vec![plist::Value::String(assoc.extension.clone())]),
            );
            doc.insert(
                "CFBundleTypeRole".into(),
                plist::Value::String("Editor".into()),
            );

            let mimes = filters.expand_mime_aliases(&assoc.mime_type);
            if !mimes.is_empty() {
                doc.insert(
                    "CFBundleTypeMIMETypes".into(),
                    plist::Value::Array(mimes.into_iter().map(plist::Value::String).collect()),
                );
            }

            if !assoc.class_name.is_empty() {
                doc.insert(
                    "CXAssocationAppID".into(),
                    plist::Value::String(assoc.class_name.clone()),
                );
            }
            if !assoc.app_name.is_empty() {
                doc.insert(
                    "CXAssocationAppName".into(),
                    plist::Value::String(assoc.app_name.clone()),
                );
            }
            if !assoc.command.is_empty() {
                doc.insert(
                    "CXAssocationCommand".into(),
                    plist::Value::String(assoc.command.clone()),
                );
            }
            if !assoc.verb.is_empty() {
                doc.insert(
                    "CXAssocationVerb".into(),
                    plist::Value::String(assoc.verb.clone()),
                );
            }
            if !assoc.verb_name.is_empty() {
                doc.insert(
                    "CXAssocationVerbName".into(),
                    plist::Value::String(assoc.verb_name.clone()),
                );
            }

            if let Some(ref icon_src) = assoc.icon_path {
                if icon_src.is_file() {
                    let icon_stem = if let Some(existing) = icon_cache.get(icon_src) {
                        Some(existing.clone())
                    } else {
                        let stem = format!("type_{}", sanitize_ident(&assoc.extension));
                        let icns_dest = resources_dir.join(format!("{}.icns", stem));
                        let ok = if icon_src
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("icns"))
                        {
                            fs::copy(icon_src, &icns_dest).is_ok()
                        } else {
                            build_icns_from_image(icon_src, &icns_dest).is_ok()
                        };
                        if ok {
                            icon_cache.insert(icon_src.clone(), stem.clone());
                            Some(stem)
                        } else {
                            None
                        }
                    };
                    if let Some(stem) = icon_stem {
                        doc.insert("CFBundleTypeIconFile".into(), plist::Value::String(stem));
                    }
                }
            }

            doc_types.push(plist::Value::Dictionary(doc));
        }

        let bundle_id = format!("com.codeweavers.CrossOverHelper.{}", sanitize_ident(tag));
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleName".into(), plist::Value::String(helper_name.clone()));
        info.insert(
            "CFBundleDisplayName".into(),
            plist::Value::String(helper_name),
        );
        info.insert("CFBundleIdentifier".into(), plist::Value::String(bundle_id));
        info.insert("CFBundleVersion".into(), plist::Value::String("1.0".into()));
        info.insert(
            "CFBundleShortVersionString".into(),
            plist::Value::String("1.0".into()),
        );
        info.insert(
            "CFBundlePackageType".into(),
            plist::Value::String("APPL".into()),
        );
        info.insert(
            "CFBundleExecutable".into(),
            plist::Value::String("Bottle Helper".into()),
        );
        info.insert("LSBackgroundOnly".into(), plist::Value::Boolean(true));
        info.insert(
            "CXHelperAppBottleName".into(),
            plist::Value::String(bottle.name.clone()),
        );
        info.insert(
            "CXHelperAppBottleTag".into(),
            plist::Value::String(tag.to_string()),
        );
        info.insert(
            "CFBundleDocumentTypes".into(),
            plist::Value::Array(doc_types),
        );

        let plist_path = contents_dir.join("Info.plist");
        plist::Value::Dictionary(info)
            .to_file_xml(&plist_path)
            .with_context(|| format!("writing {}", plist_path.display()))?;

        // Write executable forwarder script at Contents/MacOS/Bottle Helper
        let forwarder_path = macos_dir.join("Bottle Helper");
        let script = self.generate_helper_forwarder_script(bottle);
        fs::write(&forwarder_path, script)
            .with_context(|| format!("writing {}", forwarder_path.display()))?;
        fs::set_permissions(&forwarder_path, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("chmod +x {}", forwarder_path.display()))?;

        // Register with LaunchServices if lsregister is present on this macOS host
        if Path::new(LSREGISTER_PATH).is_file() {
            let _ = Command::new(LSREGISTER_PATH)
                .arg("-f")
                .arg(&app_dir)
                .status();
        }

        Ok(app_dir)
    }

    fn generate_helper_forwarder_script(&self, bottle: &BottleInfo) -> String {
        let env_map =
            self.build_wine_env(&bottle.name, &bottle.path, !bottle.is_32bit, &[], None);
        let mut script = String::from("#!/bin/sh\nset -e\n");
        let keys = [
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
        ];
        for key in keys {
            if let Some(val) = env_map.get(key) {
                script.push_str(&format!("export {}={}\n", key, sh_quote(val)));
            }
        }
        script.push_str(&format!(
            "export PATH={}:\"$PATH\"\n",
            sh_quote(&self.engine.bin_dir().to_string_lossy())
        ));
        script.push_str(&format!(
            "exec {} {} --start -- \"$@\"\n",
            sh_quote(&self.engine.wineloader().to_string_lossy()),
            sh_quote(&self.engine.winewrapper().to_string_lossy())
        ));
        script
    }
}

/// Parse `assocscan.exe --scan` INI output, apply `ExtIgnoreList` / `MimeOnly` filtering,
/// merge into `cxassoc.conf`, and return `(updated_ini, associations, referenced_icon_files)`.
pub fn parse_and_merge_assocscan(
    scan_ini_text: &str,
    existing_conf: &CxIni,
    filters: &AssocFilterConfig,
    icon_dir: &Path,
    default_mode: &str,
) -> (CxIni, Vec<FileAssociation>, HashSet<String>) {
    let scan_ini = CxIni::parse(scan_ini_text);

    // Normalize existing cxassoc.conf section names first (matching cxassoc lines 983-1008)
    let mut updated = CxIni::default();
    let mut obsolete_windows: HashSet<String> = HashSet::new();
    for sec in existing_conf.sections() {
        let norm = normalize_eassoc_id(&sec);
        for (k, v) in existing_conf.section_entries(&sec) {
            updated.set(&norm, &k, &v);
        }
        if sec != norm {
            let raw_verb = sec.split('/').nth(2).unwrap_or("");
            if raw_verb.chars().any(|c| c.is_ascii_uppercase())
                && updated.get(&norm, "VerbName").unwrap_or("").is_empty()
            {
                let verb_name = demangle_string(raw_verb);
                let norm_verb = demangle_string(norm.split('/').nth(2).unwrap_or(""));
                if verb_name != maybe_capitalize(&norm_verb) {
                    updated.set(&norm, "VerbName", &verb_name);
                }
            }
        }
        let ty = existing_conf.get(&sec, "Type").unwrap_or("raw");
        if ty.eq_ignore_ascii_case("windows") {
            obsolete_windows.insert(norm);
        }
    }

    let mut active_icons: HashSet<String> = HashSet::new();
    let mut section_names = scan_ini.sections();
    section_names.sort();

    for raw_id in section_names {
        let icon_raw = scan_ini.get(&raw_id, "Icon").unwrap_or("").trim();
        if !icon_raw.is_empty() {
            active_icons.insert(icon_raw.to_string());
            let base = icon_raw.strip_suffix(".xpm").unwrap_or(icon_raw);
            active_icons.insert(format!("{}.png", base));
        }

        // Skip MIME-only entries (still retaining their icon above, matching cxassoc lines 1088-1096)
        if scan_ini
            .get(&raw_id, "MimeOnly")
            .is_some_and(|v| !v.trim().is_empty() && v.trim() != "0")
        {
            continue;
        }

        let norm_id = normalize_eassoc_id(&raw_id);
        let Some((ext, _class_name, verb)) = split_eassoc_id(&norm_id) else {
            continue;
        };

        if filters.is_ext_ignored(&ext) {
            continue;
        }

        let mut mime = scan_ini
            .get(&raw_id, "MimeType")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !mime.is_empty() && !valid_mime_type(&mime) {
            mime.clear();
        }

        obsolete_windows.remove(&norm_id);

        let had_section = updated.sections().iter().any(|s| s == &norm_id);
        if !had_section {
            updated.set(&norm_id, "Mode", default_mode);
        }
        set_or_remove(&mut updated, &norm_id, "MimeType", &mime);
        set_or_remove(
            &mut updated,
            &norm_id,
            "Description",
            scan_ini.get(&raw_id, "Description").unwrap_or(""),
        );
        set_or_remove(
            &mut updated,
            &norm_id,
            "InfoTip",
            scan_ini.get(&raw_id, "InfoTip").unwrap_or(""),
        );
        set_or_remove(
            &mut updated,
            &norm_id,
            "AppName",
            scan_ini.get(&raw_id, "AppName").unwrap_or(""),
        );

        let scanned_verb_name = scan_ini.get(&raw_id, "VerbName").unwrap_or("");
        let stored_verb_name = if !scanned_verb_name.is_empty() {
            if std_verb_name(&verb).is_some_and(|std| std == scanned_verb_name) {
                String::new()
            } else {
                scanned_verb_name.to_string()
            }
        } else {
            // Preserve non-trivial casing from raw verb if present (cxassoc lines 1160-1165)
            let raw_verb = raw_id.split('/').nth(2).unwrap_or("");
            let demangled_raw = demangle_string(raw_verb);
            let demangled_norm = demangle_string(&verb);
            if !demangled_norm.is_empty()
                && demangled_raw != demangled_norm
                && demangled_raw != maybe_capitalize(&demangled_norm)
            {
                demangled_raw
            } else {
                String::new()
            }
        };
        set_or_remove(&mut updated, &norm_id, "VerbName", &stored_verb_name);
        updated.set(&norm_id, "Type", "Windows");
        updated.remove(&norm_id, "Command");
        set_or_remove(&mut updated, &norm_id, "Icon", icon_raw);
    }

    for stale in obsolete_windows {
        updated.remove_section(&stale);
    }

    let associations = parse_cxassoc_conf(&updated, icon_dir);
    (updated, associations, active_icons)
}

/// Parse all association entries from a `cxassoc.conf` `CxIni` into `Vec<FileAssociation>`.
pub fn parse_cxassoc_conf(ini: &CxIni, icon_dir: &Path) -> Vec<FileAssociation> {
    let mut out = Vec::new();
    let mut ext_mimes: HashMap<String, String> = HashMap::new();

    for sec in ini.sections() {
        let norm_id = normalize_eassoc_id(&sec);
        let Some((ext, class_name, verb)) = split_eassoc_id(&norm_id) else {
            continue;
        };

        let raw_mime = ini
            .get(&sec, "MimeType")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mime_type = if !raw_mime.is_empty() && valid_mime_type(&raw_mime) {
            ext_mimes
                .entry(ext.clone())
                .or_insert_with(|| raw_mime.clone())
                .clone()
        } else {
            ext_mimes.get(&ext).cloned().unwrap_or_default()
        };

        let raw_mode = ini.get(&sec, "Mode").unwrap_or("ignore").trim().to_ascii_lowercase();
        let mode = match raw_mode.as_str() {
            "default" => "default",
            "alternative" | "alternate" => "alternative",
            "mime" => "mime",
            _ => "ignore",
        }
        .to_string();

        let verb_name = ini
            .get(&sec, "VerbName")
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| std_verb_name(&verb).map(ToString::to_string))
            .unwrap_or_else(|| maybe_capitalize(&demangle_string(&verb)));

        let icon_path = ini
            .get(&sec, "Icon")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|icon| resolve_assoc_icon(icon, icon_dir));

        out.push(FileAssociation {
            id: norm_id,
            extension: ext,
            mime_type,
            class_name: demangle_string(&class_name),
            verb: demangle_string(&verb),
            verb_name,
            app_name: ini.get(&sec, "AppName").unwrap_or("").to_string(),
            description: ini.get(&sec, "Description").unwrap_or("").to_string(),
            command: ini.get(&sec, "Command").unwrap_or("").to_string(),
            icon_path,
            mode,
        });
    }

    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Build the exact XML plist structure produced by `CXAssocMacOSX.pm`:
/// `<dict><key><tag>/</key><dict><key>Description</key>...<key>Extension Associations/</key><dict>...</dict><key>MIME Associations/</key><dict>...</dict></dict></dict>`.
pub fn build_cxassoc_macosx_plist(
    tag: &str,
    bottle_name: &str,
    wineprefix: &Path,
    cx_root: &Path,
    associations: &[FileAssociation],
    filters: &AssocFilterConfig,
) -> Option<plist::Value> {
    let active: Vec<&FileAssociation> = associations
        .iter()
        .filter(|a| a.mode != "ignore")
        .collect();
    if active.is_empty() {
        return None;
    }

    let mut ext_dict = plist::Dictionary::new();
    let mut mime_groups: BTreeMap<String, Vec<&FileAssociation>> = BTreeMap::new();

    for assoc in &active {
        let emime = format!("application/x-crossover-{}", assoc.extension);
        let entry = assoc_to_plist_dict(assoc, &emime, wineprefix, cx_root);
        ext_dict.insert(assoc.id.clone(), plist::Value::Dictionary(entry));

        // Build MAssoc ID matching `cxassoc` lines 299-301
        let primary_mime = if !assoc.mime_type.is_empty()
            && !filters.is_mime_ignored(&assoc.mime_type)
        {
            assoc.mime_type.as_str()
        } else {
            emime.as_str()
        };
        let mut massoc_id = mangle_string(primary_mime);
        let mangled_app = mangle_string(&assoc.class_name);
        let mangled_verb = mangle_string(&assoc.verb);
        if !mangled_app.is_empty() || !mangled_verb.is_empty() {
            massoc_id.push(':');
            massoc_id.push_str(&mangled_app);
        }
        if !mangled_verb.is_empty() {
            massoc_id.push(':');
            massoc_id.push_str(&mangled_verb);
        }
        mime_groups.entry(massoc_id).or_default().push(*assoc);

        // Also register non-ignored MIME aliases when present
        for alias in filters.expand_mime_aliases(&assoc.mime_type) {
            if alias == primary_mime {
                continue;
            }
            let mut alias_id = mangle_string(&alias);
            if !mangled_app.is_empty() || !mangled_verb.is_empty() {
                alias_id.push(':');
                alias_id.push_str(&mangled_app);
            }
            if !mangled_verb.is_empty() {
                alias_id.push(':');
                alias_id.push_str(&mangled_verb);
            }
            mime_groups.entry(alias_id).or_default().push(*assoc);
        }
    }

    let mut mime_dict = plist::Dictionary::new();
    for (massoc_id, group) in mime_groups {
        // Select best EAssoc by mode score (default < alternative < mime) then id, matching CXAssoc::setup_from_best_eassoc
        if let Some(best) = group.iter().min_by_key(|a| (mode_score(&a.mode), &a.id)) {
            let mt = if !best.mime_type.is_empty() {
                best.mime_type.clone()
            } else {
                format!("application/x-crossover-{}", best.extension)
            };
            let entry = assoc_to_plist_dict(best, &mt, wineprefix, cx_root);
            mime_dict.insert(massoc_id, plist::Value::Dictionary(entry));
        }
    }

    let mut tag_dict = plist::Dictionary::new();
    tag_dict.insert(
        "Description".into(),
        plist::Value::String(bottle_name.to_string()),
    );
    tag_dict.insert(
        "Extension Associations/".into(),
        plist::Value::Dictionary(ext_dict),
    );
    tag_dict.insert(
        "MIME Associations/".into(),
        plist::Value::Dictionary(mime_dict),
    );

    let mut root = plist::Dictionary::new();
    root.insert(format!("{}/", tag), plist::Value::Dictionary(tag_dict));
    Some(plist::Value::Dictionary(root))
}

fn assoc_to_plist_dict(
    assoc: &FileAssociation,
    mime_type: &str,
    wineprefix: &Path,
    cx_root: &Path,
) -> plist::Dictionary {
    let mut dict = plist::Dictionary::new();
    if !assoc.class_name.is_empty() {
        dict.insert(
            "Application ID".into(),
            plist::Value::String(assoc.class_name.clone()),
        );
    }
    if !assoc.app_name.is_empty() {
        dict.insert(
            "Application Name".into(),
            plist::Value::String(assoc.app_name.clone()),
        );
    }
    if !assoc.command.is_empty() {
        dict.insert(
            "Command".into(),
            plist::Value::String(assoc.command.clone()),
        );
    }
    if !assoc.description.is_empty() {
        dict.insert(
            "Description".into(),
            plist::Value::String(assoc.description.clone()),
        );
    }
    if !assoc.extension.is_empty() {
        dict.insert(
            "Extension".into(),
            plist::Value::String(assoc.extension.clone()),
        );
    }
    if !assoc.mode.is_empty() {
        dict.insert("Mode".into(), plist::Value::String(assoc.mode.clone()));
    }
    if !assoc.verb.is_empty() {
        dict.insert("Verb".into(), plist::Value::String(assoc.verb.clone()));
    }
    if !assoc.verb_name.is_empty() {
        dict.insert(
            "Verb Name".into(),
            plist::Value::String(assoc.verb_name.clone()),
        );
    }
    if let Some(ref icon_path) = assoc.icon_path {
        let icon_str = icon_path.to_string_lossy().into_owned();
        let robust = make_robust_icon(&icon_str, wineprefix, cx_root);
        dict.insert("Icon".into(), plist::Value::String(icon_str));
        dict.insert("RobustIcon".into(), plist::Value::String(robust));
    }
    if !mime_type.is_empty() {
        dict.insert(
            "MIME Type".into(),
            plist::Value::String(mime_type.to_string()),
        );
    }
    dict
}

/// Parse `cxassoc_macosx.plist` back into `Vec<FileAssociation>`.
pub fn parse_cxassoc_macosx_plist(
    val: &plist::Value,
    wineprefix: &Path,
    cx_root: &Path,
) -> Vec<FileAssociation> {
    let mut out = Vec::new();
    let Some(root) = val.as_dictionary() else {
        return out;
    };

    for (_tag_key, tag_val) in root {
        let Some(tag_dict) = tag_val.as_dictionary() else {
            continue;
        };
        let Some(ext_dict) = tag_dict
            .get("Extension Associations/")
            .and_then(|v| v.as_dictionary())
        else {
            continue;
        };

        for (id, entry_val) in ext_dict {
            let Some(d) = entry_val.as_dictionary() else {
                continue;
            };
            let get_str = |k: &str| {
                d.get(k)
                    .and_then(|v| v.as_string())
                    .unwrap_or("")
                    .to_string()
            };
            let icon_path = d
                .get("Icon")
                .or_else(|| d.get("RobustIcon"))
                .and_then(|v| v.as_string())
                .filter(|s| !s.is_empty())
                .map(|s| expand_robust_icon(s, wineprefix, cx_root));

            out.push(FileAssociation {
                id: id.clone(),
                extension: get_str("Extension"),
                mime_type: get_str("MIME Type"),
                class_name: get_str("Application ID"),
                verb: get_str("Verb"),
                verb_name: get_str("Verb Name"),
                app_name: get_str("Application Name"),
                description: get_str("Description"),
                command: get_str("Command"),
                icon_path,
                mode: {
                    let m = get_str("Mode");
                    if m.is_empty() {
                        "alternative".into()
                    } else {
                        m
                    }
                },
            });
        }
    }

    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Generate the exact `.reg` script produced by `bin/cxwinassoc` to bind a Windows extension
/// (`HKLM\Software\Classes\.<ext>`) to `crossover.<ext>\shell\Open\command` -> `cxnative.exe`.
pub fn build_cxwinassoc_reg_script(
    ext: &str,
    native_command: &str,
    mime_type: Option<&str>,
) -> Result<String> {
    let trimmed_ext = ext.trim().trim_start_matches('.');
    if trimmed_ext.is_empty()
        || trimmed_ext.contains('/')
        || trimmed_ext.contains('\\')
        || trimmed_ext.contains('\n')
    {
        return Err(anyhow!("invalid Windows file extension '{}'", ext));
    }
    let trimmed_cmd = native_command.trim();
    if trimmed_cmd.is_empty() {
        return Err(anyhow!("native command cannot be empty"));
    }

    let dot_ext = format!(".{}", trimmed_ext);
    let class = format!("crossover{}", dot_ext);

    let mut win_cmd = format!("cxnative.exe -- {}", trimmed_cmd);
    if !win_cmd.contains("%1") {
        win_cmd.push_str(" \"%1\"");
    }

    let mut script = String::from("REGEDIT4\n\n");
    script.push_str(&format!(
        "[HKEY_LOCAL_MACHINE\\Software\\Classes\\{}]\n",
        dot_ext
    ));
    script.push_str(&format!("@=\"{}\"\n", escape_reg_str(&class)));
    if let Some(mime) = mime_type {
        if mime.is_empty() {
            script.push_str("\"Content Type\"=-\n");
        } else {
            script.push_str(&format!("\"Content Type\"=\"{}\"\n", escape_reg_str(mime)));
        }
    }
    script.push('\n');
    script.push_str(&format!(
        "[-HKEY_LOCAL_MACHINE\\Software\\Classes\\{}]\n\n",
        class
    ));
    script.push_str(&format!(
        "[HKEY_LOCAL_MACHINE\\Software\\Classes\\{}]\n",
        class
    ));
    script.push_str(&format!(
        "[HKEY_LOCAL_MACHINE\\Software\\Classes\\{}\\shell]\n",
        class
    ));
    script.push_str(&format!(
        "[HKEY_LOCAL_MACHINE\\Software\\Classes\\{}\\shell\\Open]\n",
        class
    ));
    script.push_str(&format!(
        "[HKEY_LOCAL_MACHINE\\Software\\Classes\\{}\\shell\\Open\\command]\n",
        class
    ));
    script.push_str(&format!("@=\"{}\"\n", escape_reg_str(&win_cmd)));

    Ok(script)
}

/// Exact port of `CXUtils::mangle_string`.
pub fn mangle_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'/' => out.push('_'),
            b'\\' => out.push('~'),
            b' ' => out.push('+'),
            0x01..=0x1f
            | 0x80..=0xff
            | b'$'
            | b'"'
            | b'\''
            | b'`'
            | b'<'
            | b'>'
            | b'#'
            | b'&'
            | b':'
            | b';'
            | b'%'
            | b'^'
            | b'_'
            | b'~'
            | b'+' => {
                out.push_str(&format!("^{:02X}", byte));
            }
            _ => out.push(byte as char),
        }
    }
    out
}

/// Exact port of `CXUtils::demangle_string`.
pub fn demangle_string(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'_' => {
                out.push(b'/');
                i += 1;
            }
            b'~' => {
                out.push(b'\\');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'^' if i + 2 < bytes.len() => {
                if let (Some(h1), Some(h2)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h1 << 4) | h2);
                    i += 3;
                } else {
                    out.push(b'^');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Exact port of `cxassoc`'s `normalize_eassocid`.
pub fn normalize_eassoc_id(id: &str) -> String {
    id.to_ascii_lowercase()
        .split('/')
        .map(|part| mangle_string(&demangle_string(part)))
        .collect::<Vec<_>>()
        .join("/")
}

fn split_eassoc_id(norm_id: &str) -> Option<(String, String, String)> {
    let parts: Vec<&str> = norm_id.split('/').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let raw_ext = demangle_string(parts[0]);
    let ext = raw_ext.strip_prefix('.')?;
    if ext.is_empty() || ext.contains('/') || ext.contains('\\') {
        return None;
    }
    let class_name = parts.get(1).copied().unwrap_or("").to_string();
    let verb = parts.get(2).copied().unwrap_or("").to_string();
    Some((ext.to_string(), class_name, verb))
}

fn std_verb_name(verb: &str) -> Option<&'static str> {
    match verb {
        "" | "open" | "opennew" => Some("&Open"),
        "edit" => Some("&Edit"),
        "install" => Some("&Install"),
        "play" => Some("&Play"),
        "preview" => Some("Pre&view"),
        "print" => Some("&Print"),
        "restore" => Some("&Restore"),
        "run" => Some("&Run"),
        _ => None,
    }
}

fn maybe_capitalize(s: &str) -> String {
    if s.chars().any(|c| c.is_ascii_uppercase()) {
        return s.to_string();
    }
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn mode_score(mode: &str) -> u8 {
    match mode {
        "default" => 0,
        "alternative" => 1,
        "mime" => 2,
        _ => 3,
    }
}

fn valid_mime_type(mime: &str) -> bool {
    let mut parts = mime.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), None) => !a.is_empty() && !b.is_empty(),
        _ => false,
    }
}

fn set_or_remove(ini: &mut CxIni, section: &str, key: &str, val: &str) {
    if val.is_empty() {
        ini.remove(section, key);
    } else {
        ini.set(section, key, val);
    }
}

fn resolve_assoc_icon(icon: &str, icon_dir: &Path) -> PathBuf {
    let p = Path::new(icon);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    // Prefer .png twin if assocscan reported .xpm and the .png exists
    if let Some(stem) = icon.strip_suffix(".xpm") {
        let png = icon_dir.join(format!("{}.png", stem));
        if png.is_file() {
            return png;
        }
    }
    icon_dir.join(icon)
}

fn make_robust_icon(icon_path: &str, wineprefix: &Path, cx_root: &Path) -> String {
    let wp = format!("{}/", wineprefix.to_string_lossy().trim_end_matches('/'));
    if let Some(rest) = icon_path.strip_prefix(&wp) {
        return format!("%WINEPREFIX%/{}", rest);
    }
    let cx = format!("{}/", cx_root.to_string_lossy().trim_end_matches('/'));
    if let Some(rest) = icon_path.strip_prefix(&cx) {
        return format!("%CX_ROOT%/{}", rest);
    }
    icon_path.to_string()
}

fn expand_robust_icon(icon_path: &str, wineprefix: &Path, cx_root: &Path) -> PathBuf {
    if let Some(rest) = icon_path.strip_prefix("%WINEPREFIX%/") {
        return wineprefix.join(rest);
    }
    if let Some(rest) = icon_path.strip_prefix("%CX_ROOT%/") {
        return cx_root.join(rest);
    }
    PathBuf::from(icon_path)
}

fn bottle_tag(bottle: &BottleInfo) -> String {
    if !bottle.bottle_id.trim().is_empty() {
        format!("cxoffice-{}", bottle.bottle_id.trim())
    } else {
        format!("cxoffice-{}", sanitize_ident(&bottle.name))
    }
}

fn sanitize_helper_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| match c {
            '/' | ':' | '\\' | '\0' => '_',
            other => other,
        })
        .collect();
    if cleaned.is_empty() {
        "Default".into()
    } else {
        cleaned
    }
}

fn sanitize_ident(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "bottle".into()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn escape_reg_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use uuid::Uuid;

    #[test]
    fn mangle_and_demangle_roundtrip() {
        assert_eq!(mangle_string("application/msword"), "application_msword");
        assert_eq!(demangle_string("application_msword"), "application/msword");
        assert_eq!(normalize_eassoc_id("^2Edoc/Word.Document/Open"), ".doc/word.document/open");
    }

    #[test]
    fn assocscan_ini_parsing_filtering_and_plist_generation() {
        let tmp = env::temp_dir().join(format!("cx-engine-assoc-test-{}", Uuid::new_v4()));
        let bottle_dir = tmp.join("Bottles/Office");
        let cx_root = tmp.join("CrossOver");
        let icon_dir = bottle_dir.join("windata/Associations");
        fs::create_dir_all(&icon_dir).unwrap();
        fs::write(icon_dir.join("word_doc.png"), b"fake").unwrap();

        let crossover_conf = CxIni::parse(
            r#"[CrossOver]
"ExtIgnoreList" = "exe:htm:html:lnk:txt:url"
"MIMEIgnoreList" = "text/plain:text/html"

[MIMEAliases]
"application/msword" = "application/vnd.ms-word"
"application/pdf" = "application/x-pdf"
"#,
        );
        let filters = AssocFilterConfig::from_ini(&crossover_conf);
        assert!(filters.is_ext_ignored("exe"));
        assert!(filters.is_ext_ignored(".TXT"));
        assert!(!filters.is_ext_ignored("docx"));
        assert_eq!(
            filters.expand_mime_aliases("application/msword"),
            vec![
                "application/msword".to_string(),
                "application/vnd.ms-word".to_string()
            ]
        );

        let assocscan_output = r#"[.exe/exefile/open]
"Description" = "Application"
"Icon" = "exe.xpm"

[.txt/txtfile/open]
"MimeType" = "text/plain"
"Description" = "Text Document"

[.doc/Word.Document/open]
"MimeType" = "application/msword"
"Description" = "Microsoft Word Document"
"AppName" = "Microsoft Word"
"VerbName" = "&Open"
"Icon" = "word_doc.xpm"

[.foo]
"MimeOnly" = "1"
"Icon" = "mimeonly.xpm"
"#;

        let existing = CxIni::parse(
            r#"[.stale/OldApp/open]
"Mode" = "alternative"
"Type" = "Windows"
"Description" = "Stale Entry"

[.custom/ManualApp/open]
"Mode" = "default"
"Type" = "raw"
"Command" = "/usr/bin/true"
"#,
        );

        let (merged, assocs, icons) =
            parse_and_merge_assocscan(assocscan_output, &existing, &filters, &icon_dir, "alternative");

        // .exe, .txt (ExtIgnoreList), .foo (MimeOnly), and .stale (obsolete Windows) excluded
        assert!(merged.sections().iter().any(|s| s == ".doc/word.document/open"));
        assert!(merged.sections().iter().any(|s| s == ".custom/manualapp/open"));
        assert!(!merged.sections().iter().any(|s| s.starts_with(".exe")));
        assert!(!merged.sections().iter().any(|s| s.starts_with(".txt")));
        assert!(!merged.sections().iter().any(|s| s.starts_with(".foo")));
        assert!(!merged.sections().iter().any(|s| s.starts_with(".stale")));
        // MimeOnly icon is still retained so assocscan won't recreate it
        assert!(icons.contains("mimeonly.xpm"));
        assert!(icons.contains("word_doc.png"));

        let doc = assocs.iter().find(|a| a.extension == "doc").unwrap();
        assert_eq!(doc.mime_type, "application/msword");
        assert_eq!(doc.app_name, "Microsoft Word");
        assert_eq!(doc.verb_name, "&Open");
        assert_eq!(doc.icon_path.as_deref(), Some(icon_dir.join("word_doc.png").as_path()));

        // Generate cxassoc_macosx.plist and verify structure + round-trip
        let plist_val = build_cxassoc_macosx_plist(
            "cxoffice-test-tag",
            "Office",
            &bottle_dir,
            &cx_root,
            &assocs,
            &filters,
        )
        .expect("plist must be produced");

        let root = plist_val.as_dictionary().unwrap();
        let tag_dict = root.get("cxoffice-test-tag/").unwrap().as_dictionary().unwrap();
        assert_eq!(
            tag_dict.get("Description").and_then(|v| v.as_string()),
            Some("Office")
        );
        let ext_dict = tag_dict
            .get("Extension Associations/")
            .unwrap()
            .as_dictionary()
            .unwrap();
        let doc_plist = ext_dict
            .get(".doc/word.document/open")
            .unwrap()
            .as_dictionary()
            .unwrap();
        assert_eq!(
            doc_plist.get("RobustIcon").and_then(|v| v.as_string()),
            Some("%WINEPREFIX%/windata/Associations/word_doc.png")
        );

        let mime_dict = tag_dict
            .get("MIME Associations/")
            .unwrap()
            .as_dictionary()
            .unwrap();
        assert!(mime_dict.contains_key("application_msword:word.document:open"));
        assert!(mime_dict.contains_key("application_vnd.ms-word:word.document:open"));

        // Verify XML serialization & round-trip load
        let plist_file = tmp.join("cxassoc_macosx.plist");
        plist_val.to_file_xml(&plist_file).unwrap();
        let reloaded_val = plist::Value::from_file(&plist_file).unwrap();
        let reloaded = parse_cxassoc_macosx_plist(&reloaded_val, &bottle_dir, &cx_root);
        assert_eq!(reloaded.len(), 2);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cxwinassoc_reg_script_generation() {
        let script = build_cxwinassoc_reg_script("pdf", "/usr/bin/open", Some("application/pdf"))
            .unwrap();
        assert!(script.contains("[HKEY_LOCAL_MACHINE\\Software\\Classes\\.pdf]"));
        assert!(script.contains("@=\"crossover.pdf\""));
        assert!(script.contains("\"Content Type\"=\"application/pdf\""));
        assert!(script.contains("[-HKEY_LOCAL_MACHINE\\Software\\Classes\\crossover.pdf]"));
        assert!(script.contains("[HKEY_LOCAL_MACHINE\\Software\\Classes\\crossover.pdf\\shell\\Open\\command]"));
        assert!(script.contains("@=\"cxnative.exe -- /usr/bin/open \\\"%1\\\"\""));

        // When %1 is already present, do not append a duplicate "%1"
        let custom = build_cxwinassoc_reg_script(".docx", "open -a Pages \"%1\"", None).unwrap();
        assert!(custom.contains("@=\"cxnative.exe -- open -a Pages \\\"%1\\\"\""));
        assert!(!custom.contains("%1\\\" \\\"%1"));

        // Invalid extension rejected
        assert!(build_cxwinassoc_reg_script("", "/usr/bin/open", None).is_err());
        assert!(build_cxwinassoc_reg_script("a/b", "/usr/bin/open", None).is_err());
    }
}
