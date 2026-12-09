use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use cx_core::BottleInfo;
use glob::{MatchOptions, Pattern};

use crate::catalog::SoftwareCatalog;
use crate::parser::{AppProfile, CdPattern};

/// Maximum file size (16 MiB) read when verifying `<cdglob><pattern>` content regexes.
const MAX_CD_PATTERN_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Detects installed Windows applications and missing dependencies inside a CrossOver bottle.
///
/// Pure-Rust port of CrossOver 26.3's `appdetector.py` and `cxglob.py`.
pub struct AppDetector;

impl AppDetector {
    /// Returns `true` if `app` is detected as installed in `bottle`.
    ///
    /// Checks in the same order as CrossOver's `appdetector.get_installed_applications`:
    /// 1. `installed_key_patterns` against Uninstall registry key names (`bottle.installed_software` + `.reg` files)
    /// 2. `steam_id` (`Steam App <id>`) against Uninstall registry key names
    /// 3. `installed_display_patterns` against Uninstall `DisplayName` entries
    /// 4. `installed_file_globs` against `<bottle>/drive_c/` (expanding Windows `%EnvVar%`s)
    /// 5. `installed_registry_globs` against `system.reg` / `user.reg` / `userdef.reg`
    pub fn is_app_installed(app: &AppProfile, bottle: &BottleInfo) -> bool {
        if !has_detection_rules(app) {
            return false;
        }

        let uninstall_entries = collect_uninstall_entries(bottle);

        // 1. Check `<installedkeypattern>` against Uninstall subkey names.
        for pattern in &app.installed_key_patterns {
            let trimmed = pattern.trim();
            if trimmed.is_empty() {
                continue;
            }
            for entry in &uninstall_entries {
                if matches_pattern_ci(trimmed, &entry.key_name)
                    || matches_pattern_ci(trimmed, &entry.full_key)
                {
                    return true;
                }
            }
        }

        // 2. Check `<steamid>` (`Steam App <id>`) against Uninstall subkey names.
        if let Some(ref steam_id) = app.steam_id {
            let trimmed = steam_id.trim();
            if !trimmed.is_empty() {
                let target = format!("Steam App {}", trimmed);
                for entry in &uninstall_entries {
                    if entry.key_name.eq_ignore_ascii_case(&target) {
                        return true;
                    }
                }
            }
        }

        // 3. Check `<installeddisplaypattern>` against Uninstall `DisplayName`s.
        for pattern in &app.installed_display_patterns {
            let trimmed = pattern.trim();
            if trimmed.is_empty() {
                continue;
            }
            for entry in &uninstall_entries {
                if !entry.display_name.is_empty()
                    && matches_pattern_ci(trimmed, &entry.display_name)
                {
                    return true;
                }
            }
        }

        // 4. Check `<installedfileglob>` against `<bottle>/drive_c/`.
        if !app.installed_file_globs.is_empty() {
            let drive_c = bottle.drive_c();
            if drive_c.is_dir() {
                let is_64bit = !bottle.is_32bit && bottle.template.is_64bit();
                let mut dir_cache = DirCache::default();
                for raw_glob in &app.installed_file_globs {
                    let expanded = expand_windows_file_glob(raw_glob, is_64bit);
                    for rel_glob in expanded {
                        if match_fs_glob_any(&drive_c, &rel_glob, &mut dir_cache) {
                            return true;
                        }
                    }
                }
            }
        }

        // 5. Check `<installedregistryglob>` against Wine registry hives.
        if !app.installed_registry_globs.is_empty() {
            let mut reg_cache = RegistryCache::default();
            for raw_glob in &app.installed_registry_globs {
                if matches_registry_glob(&bottle.path, raw_glob, &mut reg_cache) {
                    return true;
                }
            }
        }

        false
    }

    /// Expands transitive dependencies of `bottle.creator_appid` in `catalog` and returns
    /// those that have detection rules and are not currently installed in `bottle`.
    pub fn find_missing_dependencies<'a>(
        catalog: &'a SoftwareCatalog,
        bottle: &BottleInfo,
    ) -> Vec<&'a AppProfile> {
        let Some(ref creator_appid) = bottle.creator_appid else {
            return Vec::new();
        };
        if creator_appid.trim().is_empty() {
            return Vec::new();
        }
        if catalog.get_by_appid(creator_appid).is_none() {
            return Vec::new();
        }

        let deps = catalog.resolve_dependencies(creator_appid);
        if deps.is_empty() {
            return Vec::new();
        }

        let uninstall_entries = collect_uninstall_entries(bottle);
        let mut dir_cache = DirCache::default();
        let mut reg_cache = RegistryCache::default();
        let mut missing = Vec::new();

        for dep in deps {
            if dep.is_unknown_app || !has_detection_rules(dep) {
                continue;
            }
            if !is_app_installed_cached(
                dep,
                bottle,
                &uninstall_entries,
                &mut dir_cache,
                &mut reg_cache,
            ) {
                missing.push(dep);
            }
        }

        missing
    }

    /// Scans all profiles in `catalog` and returns those detected as installed in `bottle`.
    pub fn detect_installed_apps<'a>(
        catalog: &'a SoftwareCatalog,
        bottle: &BottleInfo,
    ) -> Vec<&'a AppProfile> {
        let uninstall_entries = collect_uninstall_entries(bottle);
        let mut dir_cache = DirCache::default();
        let mut reg_cache = RegistryCache::default();
        let mut detected = Vec::new();

        for app in catalog.all_apps() {
            if app.is_unknown_app || !has_detection_rules(app) {
                continue;
            }
            if is_app_installed_cached(
                app,
                bottle,
                &uninstall_entries,
                &mut dir_cache,
                &mut reg_cache,
            ) {
                detected.push(app);
            }
        }

        detected
    }
}

/// Detects CrossTie application profiles matching a mounted CD/DVD volume or installer directory.
///
/// Pure-Rust port of CrossOver 26.3's `cddetector.py` and `globtree.FileContentGlobTree`.
pub struct CdDetector;

impl CdDetector {
    /// Matches files inside `dir` against `<cdprofile>` `<cdglob>` + `<pattern>` rules across `catalog`.
    pub fn match_directory<'a>(catalog: &'a SoftwareCatalog, dir: &Path) -> Vec<&'a AppProfile> {
        if !dir.is_dir() {
            return Vec::new();
        }

        let mut dir_cache = DirCache::default();
        let mut file_cache: HashMap<PathBuf, Option<String>> = HashMap::new();
        let mut seen: HashSet<&'a str> = HashSet::new();
        let mut matched: Vec<(bool, u8, u32, &'a AppProfile)> = Vec::new();

        for app in catalog.all_apps() {
            if app.is_unknown_app {
                continue;
            }

            // Use structured `cd_patterns` when present; fall back to `cd_globs` for callers
            // that construct `AppProfile` directly with only `cd_globs` populated.
            let fallback_patterns: Vec<CdPattern>;
            let patterns_slice: &[CdPattern] = if !app.cd_patterns.is_empty() {
                &app.cd_patterns
            } else if !app.cd_globs.is_empty() {
                fallback_patterns = app
                    .cd_globs
                    .iter()
                    .map(|g| CdPattern {
                        glob: g.clone(),
                        patterns: Vec::new(),
                    })
                    .collect();
                &fallback_patterns
            } else {
                continue;
            };

            let mut app_matched = false;
            let mut matched_with_content = false;

            for cd_pat in patterns_slice {
                let rel_glob = normalize_rel_glob(&cd_pat.glob);
                if rel_glob.is_empty() {
                    continue;
                }

                let paths = match_fs_glob_all(dir, &rel_glob, &mut dir_cache);
                if paths.is_empty() {
                    continue;
                }

                let non_empty_content_pats: Vec<&str> = cd_pat
                    .patterns
                    .iter()
                    .map(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .collect();

                if non_empty_content_pats.is_empty() {
                    app_matched = true;
                    break;
                }

                // Compile all content regexes for this `<cdglob>` entry.
                let mut compiled = Vec::with_capacity(non_empty_content_pats.len());
                let mut all_valid = true;
                for pat in &non_empty_content_pats {
                    match SimpleRegex::compile(pat, true) {
                        Ok(re) => compiled.push(re),
                        Err(_) => {
                            all_valid = false;
                            break;
                        }
                    }
                }
                if !all_valid {
                    continue;
                }

                for file_path in paths {
                    let content_opt = file_cache
                        .entry(file_path.clone())
                        .or_insert_with(|| read_cd_file_normalized(&file_path));
                    let Some(content) = content_opt.as_deref() else {
                        continue;
                    };
                    if compiled.iter().all(|re| re.is_search(content)) {
                        app_matched = true;
                        matched_with_content = true;
                        break;
                    }
                }

                if app_matched {
                    break;
                }
            }

            if app_matched && seen.insert(app.appid.as_str()) {
                let rating = app.medal.as_ref().map_or(0, |m| m.rating);
                let num = app.medal.as_ref().map_or(0, |m| m.num_ratings);
                matched.push((matched_with_content, rating, num, app));
            }
        }

        matched.sort_by(|(ca, ra, na, a), (cb, rb, nb, b)| {
            cb.cmp(ca)
                .then_with(|| rb.cmp(ra))
                .then_with(|| nb.cmp(na))
                .then_with(|| a.name.cmp(&b.name))
        });

        matched.into_iter().map(|(_, _, _, app)| app).collect()
    }
}

fn has_detection_rules(app: &AppProfile) -> bool {
    !app.installed_key_patterns.is_empty()
        || !app.installed_display_patterns.is_empty()
        || !app.installed_registry_globs.is_empty()
        || !app.installed_file_globs.is_empty()
        || app
            .steam_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
}

fn is_app_installed_cached(
    app: &AppProfile,
    bottle: &BottleInfo,
    uninstall_entries: &[UninstallEntry],
    dir_cache: &mut DirCache,
    reg_cache: &mut RegistryCache,
) -> bool {
    for pattern in &app.installed_key_patterns {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            continue;
        }
        for entry in uninstall_entries {
            if matches_pattern_ci(trimmed, &entry.key_name)
                || matches_pattern_ci(trimmed, &entry.full_key)
            {
                return true;
            }
        }
    }

    if let Some(ref steam_id) = app.steam_id {
        let trimmed = steam_id.trim();
        if !trimmed.is_empty() {
            let target = format!("Steam App {}", trimmed);
            for entry in uninstall_entries {
                if entry.key_name.eq_ignore_ascii_case(&target) {
                    return true;
                }
            }
        }
    }

    for pattern in &app.installed_display_patterns {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            continue;
        }
        for entry in uninstall_entries {
            if !entry.display_name.is_empty() && matches_pattern_ci(trimmed, &entry.display_name) {
                return true;
            }
        }
    }

    if !app.installed_file_globs.is_empty() {
        let drive_c = bottle.drive_c();
        if drive_c.is_dir() {
            let is_64bit = !bottle.is_32bit && bottle.template.is_64bit();
            for raw_glob in &app.installed_file_globs {
                for rel_glob in expand_windows_file_glob(raw_glob, is_64bit) {
                    if match_fs_glob_any(&drive_c, &rel_glob, dir_cache) {
                        return true;
                    }
                }
            }
        }
    }

    if !app.installed_registry_globs.is_empty() {
        for raw_glob in &app.installed_registry_globs {
            if matches_registry_glob(&bottle.path, raw_glob, reg_cache) {
                return true;
            }
        }
    }

    false
}

#[derive(Debug, Clone)]
struct UninstallEntry {
    key_name: String,
    full_key: String,
    display_name: String,
}

fn extract_key_leaf(key: &str) -> String {
    let norm = key.replace("\\\\", "\\").replace('/', "\\");
    norm.trim_end_matches('\\')
        .rsplit('\\')
        .next()
        .unwrap_or(&norm)
        .to_string()
}

fn collect_uninstall_entries(bottle: &BottleInfo) -> Vec<UninstallEntry> {
    let mut entries = Vec::with_capacity(bottle.installed_software.len());
    let mut seen: HashSet<(String, String)> = HashSet::new();

    for sw in &bottle.installed_software {
        let leaf = extract_key_leaf(&sw.registry_key);
        let dedup = (leaf.to_lowercase(), sw.display_name.to_lowercase());
        if seen.insert(dedup) {
            entries.push(UninstallEntry {
                key_name: leaf,
                full_key: sw.registry_key.replace("\\\\", "\\"),
                display_name: sw.display_name.clone(),
            });
        }
    }

    // Also inspect raw Uninstall keys from `system.reg` and `user.reg` on disk (matching
    // `appdetector._get_uninstall_info`, which includes keys even if `SystemComponent=1`
    // or `UninstallString` is absent).
    const UNINSTALL_PREFIXES: &[(&str, &str)] = &[
        (
            "system.reg",
            "software\\microsoft\\windows\\currentversion\\uninstall\\",
        ),
        (
            "system.reg",
            "software\\wow6432node\\microsoft\\windows\\currentversion\\uninstall\\",
        ),
        (
            "user.reg",
            "software\\microsoft\\windows\\currentversion\\uninstall\\",
        ),
    ];

    for (hive_file, prefix) in UNINSTALL_PREFIXES {
        let path = bottle.path.join(hive_file);
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let sections = parse_wine_reg(&content);
        for sec in sections {
            let sec_lower = sec.path.to_lowercase();
            if let Some(rest) = sec_lower.strip_prefix(prefix) {
                if rest.is_empty() || rest.contains('\\') {
                    continue;
                }
                let leaf = extract_key_leaf(&sec.path);
                let display_name = sec
                    .values
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("DisplayName"))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                let dedup = (leaf.to_lowercase(), display_name.to_lowercase());
                if seen.insert(dedup) {
                    entries.push(UninstallEntry {
                        key_name: leaf,
                        full_key: sec.path,
                        display_name,
                    });
                }
            }
        }
    }

    entries
}

// ---------------------------------------------------------------------------
// Windows %EnvVar% expansion & case-insensitive filesystem glob walking
// ---------------------------------------------------------------------------

fn expand_windows_file_glob(raw: &str, is_64bit: bool) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut variants = vec![trimmed.replace('\\', "/")];

    // Expand up to 4 nested/sequential `%Var%` tokens.
    for _ in 0..4 {
        let mut changed = false;
        let mut next_variants = Vec::new();

        for cur in variants {
            if let Some((start, end, var_name)) = find_env_var(&cur) {
                if let Some(replacements) = resolve_windows_env_var(var_name, is_64bit) {
                    changed = true;
                    let prefix = &cur[..start];
                    let suffix = &cur[end..];
                    for repl in replacements {
                        let mut combined = String::with_capacity(
                            prefix.len() + repl.len() + suffix.len() + 1,
                        );
                        combined.push_str(prefix);
                        combined.push_str(repl);
                        if !repl.is_empty()
                            && !repl.ends_with('/')
                            && !suffix.is_empty()
                            && !suffix.starts_with('/')
                        {
                            combined.push('/');
                        }
                        combined.push_str(suffix);
                        next_variants.push(combined);
                    }
                } else {
                    next_variants.push(cur);
                }
            } else {
                next_variants.push(cur);
            }
        }

        variants = next_variants;
        if !changed {
            break;
        }
    }

    let mut out = Vec::with_capacity(variants.len());
    for v in variants {
        let norm = normalize_drive_c_rel_glob(&v);
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn find_env_var(s: &str) -> Option<(usize, usize, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(rel_end) = s[i + 1..].find('%') {
                let end = i + 1 + rel_end;
                let inner = &s[i + 1..end];
                if !inner.is_empty() && !inner.contains('/') && !inner.contains('\\') {
                    return Some((i, end + 1, inner));
                }
                i = end;
            } else {
                break;
            }
        }
        i += 1;
    }
    None
}

fn resolve_windows_env_var(var: &str, is_64bit: bool) -> Option<&'static [&'static str]> {
    match var.to_ascii_lowercase().as_str() {
        "systemdrive" => Some(&[""]),
        "programfiles" => {
            if is_64bit {
                Some(&["Program Files", "Program Files (x86)"])
            } else {
                Some(&["Program Files"])
            }
        }
        "programfiles(x86)" => {
            if is_64bit {
                Some(&["Program Files (x86)", "Program Files"])
            } else {
                Some(&["Program Files"])
            }
        }
        "programfiles64" | "programw6432" => Some(&["Program Files"]),
        "systemroot" | "windir" => Some(&["windows"]),
        "system32" | "winsysdir" => {
            if is_64bit {
                Some(&["windows/system32", "windows/syswow64"])
            } else {
                Some(&["windows/system32"])
            }
        }
        "winsysdir64" => Some(&["windows/system32"]),
        "appdata" => Some(&["users/*/AppData/Roaming", "users/*/Application Data"]),
        "localappdata" => Some(&["users/*/AppData/Local"]),
        "userprofile" => Some(&["users/*"]),
        "allusersprofile" | "programdata" => {
            Some(&["ProgramData", "users/Public", "users/All Users"])
        }
        "desktop" => Some(&["users/*/Desktop"]),
        "startmenu" => Some(&[
            "users/*/AppData/Roaming/Microsoft/Windows/Start Menu",
            "users/*/Start Menu",
        ]),
        "programs" => Some(&[
            "users/*/AppData/Roaming/Microsoft/Windows/Start Menu/Programs",
            "users/*/Start Menu/Programs",
        ]),
        "accessories" => Some(&[
            "users/*/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Accessories",
            "users/*/Start Menu/Programs/Accessories",
        ]),
        "temp" | "tmp" => Some(&["users/*/Temp", "windows/temp"]),
        "comspec" => Some(&["windows/system32/cmd.exe"]),
        _ => None,
    }
}

fn normalize_drive_c_rel_glob(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    if s.len() >= 2 && s.as_bytes()[0].eq_ignore_ascii_case(&b'c') && s.as_bytes()[1] == b':' {
        s = s[2..].to_string();
    }
    normalize_rel_glob(&s)
}

fn normalize_rel_glob(raw: &str) -> String {
    let norm = raw.trim().replace('\\', "/");
    let parts: Vec<&str> = norm
        .split('/')
        .map(|p| p.trim())
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    parts.join("/")
}

#[derive(Default)]
struct DirCache {
    entries: HashMap<PathBuf, Vec<(String, PathBuf, bool)>>,
}

impl DirCache {
    fn list(&mut self, dir: &Path) -> &[(String, PathBuf, bool)] {
        self.entries.entry(dir.to_path_buf()).or_insert_with(|| {
            let mut out = Vec::new();
            if let Ok(rd) = fs::read_dir(dir) {
                for entry in rd.flatten() {
                    let path = entry.path();
                    let is_dir = entry
                        .file_type()
                        .map(|ft| ft.is_dir())
                        .unwrap_or_else(|_| path.is_dir());
                    if let Some(name) = entry.file_name().to_str() {
                        out.push((name.to_string(), path, is_dir));
                    }
                }
            }
            out
        })
    }
}

fn match_fs_glob_any(root: &Path, rel_glob: &str, cache: &mut DirCache) -> bool {
    let segments: Vec<&str> = rel_glob.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return false;
    }
    match_fs_segments_any(root, &segments, cache)
}

fn match_fs_segments_any(dir: &Path, segments: &[&str], cache: &mut DirCache) -> bool {
    let Some((&head, tail)) = segments.split_first() else {
        return true;
    };
    let is_last = tail.is_empty();

    let children: Vec<(String, PathBuf, bool)> = cache.list(dir).to_vec();
    for (name, path, is_dir) in children {
        if !segment_matches_ci(head, &name) {
            continue;
        }
        if is_last {
            return true;
        }
        if is_dir && match_fs_segments_any(&path, tail, cache) {
            return true;
        }
    }
    false
}

fn match_fs_glob_all(root: &Path, rel_glob: &str, cache: &mut DirCache) -> Vec<PathBuf> {
    let segments: Vec<&str> = rel_glob.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Vec::new();
    }
    let mut results = Vec::new();
    match_fs_segments_all(root, &segments, cache, &mut results);
    results
}

fn match_fs_segments_all(
    dir: &Path,
    segments: &[&str],
    cache: &mut DirCache,
    out: &mut Vec<PathBuf>,
) {
    let Some((&head, tail)) = segments.split_first() else {
        return;
    };
    let is_last = tail.is_empty();

    let children: Vec<(String, PathBuf, bool)> = cache.list(dir).to_vec();
    for (name, path, is_dir) in children {
        if !segment_matches_ci(head, &name) {
            continue;
        }
        if is_last {
            out.push(path);
        } else if is_dir {
            match_fs_segments_all(&path, tail, cache, out);
        }
    }
}

fn segment_matches_ci(glob_seg: &str, candidate: &str) -> bool {
    if !glob_seg.contains('*') && !glob_seg.contains('?') && !glob_seg.contains('[') {
        return glob_seg.eq_ignore_ascii_case(candidate);
    }
    let opts = MatchOptions {
        case_sensitive: false,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    match Pattern::new(glob_seg) {
        Ok(pat) => pat.matches_with(candidate, opts),
        Err(_) => glob_seg.eq_ignore_ascii_case(candidate),
    }
}

fn read_cd_file_normalized(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CD_PATTERN_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let lossy = String::from_utf8_lossy(&bytes);
    Some(lossy.replace("\r\n", "\n"))
}

// ---------------------------------------------------------------------------
// Wine registry file parsing & `<installedregistryglob>` matching
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RegSection {
    /// Normalized single-backslash path relative to hive root (e.g. `Software\Valve\Steam`).
    path: String,
    /// `(value_name, value_data)` pairs where default `@` value has `value_name == ""`.
    values: Vec<(String, String)>,
}

#[derive(Default)]
struct RegistryCache {
    hives: HashMap<PathBuf, Vec<RegSection>>,
}

impl RegistryCache {
    fn load(&mut self, reg_path: &Path) -> &[RegSection] {
        self.hives.entry(reg_path.to_path_buf()).or_insert_with(|| {
            fs::read_to_string(reg_path)
                .map(|c| parse_wine_reg(&c))
                .unwrap_or_default()
        })
    }
}

fn parse_wine_reg(content: &str) -> Vec<RegSection> {
    let mut sections: Vec<RegSection> = Vec::new();
    let mut current: Option<RegSection> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            if let Some(prev) = current.take() {
                sections.push(prev);
            }
            if let Some(end) = trimmed.find(']') {
                let raw_sec = &trimmed[1..end];
                let norm = raw_sec.replace("\\\\", "\\");
                current = Some(RegSection {
                    path: norm,
                    values: Vec::new(),
                });
            }
            continue;
        }
        if let Some(ref mut sec) = current {
            if let Some((k, v)) = parse_reg_value_line(trimmed) {
                sec.values.push((k, v));
            }
        }
    }
    if let Some(prev) = current {
        sections.push(prev);
    }
    sections
}

fn parse_reg_value_line(line: &str) -> Option<(String, String)> {
    if let Some(rest) = line.strip_prefix('@') {
        let val_raw = rest.trim().strip_prefix('=')?.trim();
        return Some((String::new(), unquote_reg_value(val_raw)));
    }
    if !line.starts_with('"') {
        return None;
    }
    let bytes = line.as_bytes();
    let mut i = 1;
    let mut escaped = false;
    while i < bytes.len() {
        if escaped {
            escaped = false;
        } else if bytes[i] == b'\\' {
            escaped = true;
        } else if bytes[i] == b'"' {
            break;
        }
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    let key = unescape_reg_str(&line[1..i]);
    let val_raw = line[i + 1..].trim().strip_prefix('=')?.trim();
    Some((key, unquote_reg_value(val_raw)))
}

fn unquote_reg_value(raw: &str) -> String {
    if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        unescape_reg_str(&raw[1..raw.len() - 1])
    } else {
        raw.to_string()
    }
}

fn unescape_reg_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                match n {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn matches_registry_glob(bottle_dir: &Path, raw_spec: &str, cache: &mut RegistryCache) -> bool {
    let trimmed = raw_spec.trim();
    if trimmed.is_empty() {
        return false;
    }

    let (key_part, val_pat, data_pat) = match trimmed.split_once('|') {
        Some((k, rest)) => match rest.split_once('=') {
            Some((v, d)) => (k.trim(), v.trim(), d.trim()),
            None => (k.trim(), rest.trim(), ""),
        },
        None => (trimmed, "", ""),
    };

    let norm_key = key_part
        .replace("\\\\", "/")
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();

    let Some((hive_raw, subkey_glob)) = norm_key.split_once('/') else {
        return false;
    };

    let mut targets: Vec<(&str, String)> = Vec::new();
    match hive_raw.to_ascii_lowercase().as_str() {
        "hkey_local_machine" | "hklm" => {
            targets.push(("system.reg", subkey_glob.to_string()));
            if let Some(after_sw) = strip_prefix_ci(subkey_glob, "software/") {
                if !starts_with_ci(after_sw, "wow6432node/") {
                    targets.push(("system.reg", format!("Software/Wow6432Node/{}", after_sw)));
                }
            }
        }
        "hkey_current_user" | "hkcu" => {
            targets.push(("user.reg", subkey_glob.to_string()));
        }
        "hkey_classes_root" | "hkcr" => {
            let classes_path = format!("Software/Classes/{}", subkey_glob);
            targets.push(("system.reg", classes_path.clone()));
            targets.push(("user.reg", classes_path));
        }
        "hkey_users" | "hku" => {
            let stripped = strip_prefix_ci(subkey_glob, ".default/")
                .unwrap_or(subkey_glob)
                .to_string();
            targets.push(("userdef.reg", stripped.clone()));
            targets.push(("user.reg", stripped));
        }
        _ => return false,
    }

    let match_opts = MatchOptions {
        case_sensitive: false,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };

    for (hive_file, sub_glob) in targets {
        let reg_path = bottle_dir.join(hive_file);
        if !reg_path.is_file() {
            continue;
        }
        let Ok(key_pattern) = Pattern::new(&sub_glob) else {
            continue;
        };

        let sections = cache.load(&reg_path);
        for sec in sections {
            let sec_slash = sec.path.replace('\\', "/");

            if val_pat.is_empty() && data_pat.is_empty() {
                // Key existence check: exact match or any ancestor prefix matches.
                if key_pattern.matches_with(&sec_slash, match_opts)
                    || ancestor_matches(&sec_slash, &key_pattern, match_opts)
                {
                    return true;
                }
                continue;
            }

            if !key_pattern.matches_with(&sec_slash, match_opts) {
                continue;
            }

            if val_pat == "@" || val_pat.eq_ignore_ascii_case("(default)") {
                for (k, v) in &sec.values {
                    if k.is_empty() && reg_data_matches(data_pat, v) {
                        return true;
                    }
                }
            } else {
                for (k, v) in &sec.values {
                    if matches_pattern_ci(val_pat, k) && reg_data_matches(data_pat, v) {
                        return true;
                    }
                }
            }
        }
    }

    false
}

fn ancestor_matches(sec_slash: &str, pat: &Pattern, opts: MatchOptions) -> bool {
    let mut end = sec_slash.len();
    while let Some(pos) = sec_slash[..end].rfind('/') {
        let prefix = &sec_slash[..pos];
        if pat.matches_with(prefix, opts) {
            return true;
        }
        end = pos;
    }
    false
}

fn reg_data_matches(data_pat: &str, raw_val: &str) -> bool {
    if data_pat.is_empty() {
        return true;
    }
    if matches_pattern_ci(data_pat, raw_val) {
        return true;
    }
    if let Some(hex) = raw_val.strip_prefix("dword:") {
        if let Ok(num) = u32::from_str_radix(hex.trim(), 16) {
            if matches_pattern_ci(data_pat, &num.to_string()) {
                return true;
            }
        }
    }
    false
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if starts_with_ci(s, prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Lightweight pure-Rust Thompson NFA regex engine (no external regex crate)
// ---------------------------------------------------------------------------

fn matches_pattern_ci(pattern: &str, text: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    if let Ok(re) = SimpleRegex::compile(pattern, true) {
        return re.is_search(text);
    }
    // Fallback for glob-like patterns (e.g. `*Steam*`) that are invalid as regexes.
    let opts = MatchOptions {
        case_sensitive: false,
        require_literal_separator: false,
        require_literal_leading_dot: false,
    };
    if let Ok(glob) = Pattern::new(pattern) {
        if glob.matches_with(text, opts) {
            return true;
        }
    }
    text.to_lowercase().contains(&pattern.to_lowercase())
}

#[derive(Debug, Clone)]
enum NfaInst {
    Char(char),
    Any,
    Class {
        ranges: Vec<(char, char)>,
        negated: bool,
    },
    Start,
    End,
    Split(usize, usize),
    Jump(usize),
    Match,
}

#[derive(Debug, Clone)]
struct SimpleRegex {
    insts: Vec<NfaInst>,
    case_insensitive: bool,
}

#[derive(Debug, Clone)]
enum Expr {
    Empty,
    Char(char),
    Any,
    Class {
        ranges: Vec<(char, char)>,
        negated: bool,
    },
    Start,
    End,
    Seq(Vec<Expr>),
    Alt(Vec<Expr>),
    Repeat {
        inner: Box<Expr>,
        min: usize,
        max: Option<usize>,
    },
}

impl SimpleRegex {
    fn compile(pattern: &str, case_insensitive: bool) -> Result<Self, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut parser = RegexParser { chars, pos: 0 };
        let ast = parser.parse_alt()?;
        if parser.pos != parser.chars.len() {
            return Err("unexpected trailing regex token".to_string());
        }
        let mut insts = Vec::new();
        compile_expr(&ast, &mut insts);
        insts.push(NfaInst::Match);
        Ok(Self {
            insts,
            case_insensitive,
        })
    }

    fn is_search(&self, haystack: &str) -> bool {
        let chars: Vec<char> = haystack.chars().collect();
        for start in 0..=chars.len() {
            if self.run_at(&chars, start) {
                return true;
            }
        }
        false
    }

    fn run_at(&self, chars: &[char], start_pos: usize) -> bool {
        let n = self.insts.len();
        let mut cur = Vec::with_capacity(n);
        let mut next = Vec::with_capacity(n);
        let mut seen = vec![0usize; n];
        let mut epoch = 1usize;

        self.add_state(0, start_pos, chars.len(), &mut cur, &mut seen, epoch);

        for pos in start_pos..=chars.len() {
            for &pc in &cur {
                if matches!(self.insts[pc], NfaInst::Match) {
                    return true;
                }
            }
            if pos == chars.len() || cur.is_empty() {
                break;
            }
            let ch = chars[pos];
            next.clear();
            epoch += 1;

            for &pc in &cur {
                let matched = match &self.insts[pc] {
                    NfaInst::Char(expected) => self.char_eq(*expected, ch),
                    NfaInst::Any => ch != '\n',
                    NfaInst::Class { ranges, negated } => {
                        let in_set = ranges.iter().any(|&(lo, hi)| self.in_range(ch, lo, hi));
                        if *negated { !in_set } else { in_set }
                    }
                    _ => false,
                };
                if matched {
                    self.add_state(pc + 1, pos + 1, chars.len(), &mut next, &mut seen, epoch);
                }
            }
            std::mem::swap(&mut cur, &mut next);
        }

        false
    }

    fn add_state(
        &self,
        pc: usize,
        pos: usize,
        len: usize,
        list: &mut Vec<usize>,
        seen: &mut [usize],
        epoch: usize,
    ) {
        let mut stack = vec![pc];
        while let Some(cur_pc) = stack.pop() {
            if cur_pc >= self.insts.len() || seen[cur_pc] == epoch {
                continue;
            }
            seen[cur_pc] = epoch;
            match self.insts[cur_pc] {
                NfaInst::Jump(target) => stack.push(target),
                NfaInst::Split(a, b) => {
                    stack.push(b);
                    stack.push(a);
                }
                NfaInst::Start => {
                    if pos == 0 {
                        stack.push(cur_pc + 1);
                    }
                }
                NfaInst::End => {
                    if pos == len {
                        stack.push(cur_pc + 1);
                    }
                }
                _ => list.push(cur_pc),
            }
        }
    }

    fn char_eq(&self, a: char, b: char) -> bool {
        if self.case_insensitive {
            a == b || a.to_lowercase().eq(b.to_lowercase())
        } else {
            a == b
        }
    }

    fn in_range(&self, ch: char, lo: char, hi: char) -> bool {
        if ch >= lo && ch <= hi {
            return true;
        }
        if self.case_insensitive {
            let cl = ch.to_ascii_lowercase();
            let ll = lo.to_ascii_lowercase();
            let hl = hi.to_ascii_lowercase();
            if cl >= ll && cl <= hl {
                return true;
            }
            if lo == hi && ch.to_lowercase().eq(lo.to_lowercase()) {
                return true;
            }
        }
        false
    }
}

struct RegexParser {
    chars: Vec<char>,
    pos: usize,
}

impl RegexParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn parse_alt(&mut self) -> Result<Expr, String> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.next();
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Expr::Alt(branches))
        }
    }

    fn parse_seq(&mut self) -> Result<Expr, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == ')' || c == '|' {
                break;
            }
            let atom = self.parse_atom()?;
            let quantified = self.parse_quantifiers(atom)?;
            items.push(quantified);
        }
        match items.len() {
            0 => Ok(Expr::Empty),
            1 => Ok(items.pop().unwrap()),
            _ => Ok(Expr::Seq(items)),
        }
    }

    fn parse_atom(&mut self) -> Result<Expr, String> {
        let c = self.next().ok_or_else(|| "unexpected end".to_string())?;
        match c {
            '.' => Ok(Expr::Any),
            '^' => Ok(Expr::Start),
            '$' => Ok(Expr::End),
            '*' | '+' | '?' => Err(format!("nothing to repeat before '{}'", c)),
            '(' => {
                // Support `(?:...)` and inline flag prefixes like `(?i)`.
                if self.peek() == Some('?') {
                    self.next();
                    if self.peek() == Some(':') {
                        self.next();
                    } else {
                        while let Some(f) = self.peek() {
                            if f.is_ascii_alphabetic() || f == '-' {
                                self.next();
                            } else {
                                break;
                            }
                        }
                        if self.peek() == Some(':') {
                            self.next();
                        } else if self.peek() == Some(')') {
                            self.next();
                            return Ok(Expr::Empty);
                        }
                    }
                }
                let inner = self.parse_alt()?;
                if self.next() != Some(')') {
                    return Err("unclosed '('".to_string());
                }
                Ok(inner)
            }
            '[' => self.parse_class(),
            '\\' => self.parse_escape(),
            other => Ok(Expr::Char(other)),
        }
    }

    fn parse_escape(&mut self) -> Result<Expr, String> {
        let c = self.next().ok_or_else(|| "trailing backslash".to_string())?;
        match c {
            'd' => Ok(Expr::Class {
                ranges: vec![('0', '9')],
                negated: false,
            }),
            'D' => Ok(Expr::Class {
                ranges: vec![('0', '9')],
                negated: true,
            }),
            's' => Ok(Expr::Class {
                ranges: vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')],
                negated: false,
            }),
            'S' => Ok(Expr::Class {
                ranges: vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')],
                negated: true,
            }),
            'w' => Ok(Expr::Class {
                ranges: vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
                negated: false,
            }),
            'W' => Ok(Expr::Class {
                ranges: vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
                negated: true,
            }),
            'n' => Ok(Expr::Char('\n')),
            'r' => Ok(Expr::Char('\r')),
            't' => Ok(Expr::Char('\t')),
            other => Ok(Expr::Char(other)),
        }
    }

    fn parse_class(&mut self) -> Result<Expr, String> {
        let negated = if self.peek() == Some('^') {
            self.next();
            true
        } else {
            false
        };
        let mut ranges = Vec::new();
        let mut first = true;

        while let Some(c) = self.next() {
            if c == ']' && !first {
                return Ok(Expr::Class { ranges, negated });
            }
            first = false;

            if c == '\\' {
                let esc = self.next().ok_or_else(|| "trailing backslash in class".to_string())?;
                match esc {
                    'd' => ranges.push(('0', '9')),
                    's' => ranges.extend([(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')]),
                    'w' => ranges.extend([('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')]),
                    'n' => ranges.push(('\n', '\n')),
                    'r' => ranges.push(('\r', '\r')),
                    't' => ranges.push(('\t', '\t')),
                    other => ranges.push((other, other)),
                }
                continue;
            }

            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|&n| n != ']') {
                self.next(); // consume '-'
                let end = self.next().ok_or_else(|| "unclosed class".to_string())?;
                let (lo, hi) = if c <= end { (c, end) } else { (end, c) };
                ranges.push((lo, hi));
            } else {
                ranges.push((c, c));
            }
        }
        Err("unclosed '['".to_string())
    }

    fn parse_quantifiers(&mut self, mut expr: Expr) -> Result<Expr, String> {
        loop {
            match self.peek() {
                Some('*') => {
                    self.next();
                    if self.peek() == Some('?') {
                        self.next();
                    }
                    expr = Expr::Repeat {
                        inner: Box::new(expr),
                        min: 0,
                        max: None,
                    };
                }
                Some('+') => {
                    self.next();
                    if self.peek() == Some('?') {
                        self.next();
                    }
                    expr = Expr::Repeat {
                        inner: Box::new(expr),
                        min: 1,
                        max: None,
                    };
                }
                Some('?') => {
                    self.next();
                    if self.peek() == Some('?') {
                        self.next();
                    }
                    expr = Expr::Repeat {
                        inner: Box::new(expr),
                        min: 0,
                        max: Some(1),
                    };
                }
                Some('{') => {
                    if let Some((min, max)) = self.try_parse_brace_quantifier() {
                        if self.peek() == Some('?') {
                            self.next();
                        }
                        expr = Expr::Repeat {
                            inner: Box::new(expr),
                            min,
                            max,
                        };
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    /// Parses `{m}`, `{m,}`, or `{m,n}`; returns `None` without advancing if `{` is a literal
    /// (such as Windows GUID `{..17....-78E1-11D2-B60F-006097C998E7}`).
    fn try_parse_brace_quantifier(&mut self) -> Option<(usize, Option<usize>)> {
        let saved = self.pos;
        if self.next() != Some('{') {
            self.pos = saved;
            return None;
        }
        let mut min_str = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                min_str.push(c);
                self.next();
            } else {
                break;
            }
        }
        if min_str.is_empty() {
            self.pos = saved;
            return None;
        }
        let min: usize = min_str.parse().ok()?;
        match self.peek() {
            Some('}') => {
                self.next();
                Some((min.min(64), Some(min.min(64))))
            }
            Some(',') => {
                self.next();
                let mut max_str = String::new();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        max_str.push(c);
                        self.next();
                    } else {
                        break;
                    }
                }
                if self.peek() != Some('}') {
                    self.pos = saved;
                    return None;
                }
                self.next();
                if max_str.is_empty() {
                    Some((min.min(64), None))
                } else {
                    let max: usize = max_str.parse().ok()?;
                    Some((min.min(64), Some(max.max(min).min(64))))
                }
            }
            _ => {
                self.pos = saved;
                None
            }
        }
    }
}

fn compile_expr(expr: &Expr, insts: &mut Vec<NfaInst>) {
    match expr {
        Expr::Empty => {}
        Expr::Char(c) => insts.push(NfaInst::Char(*c)),
        Expr::Any => insts.push(NfaInst::Any),
        Expr::Class { ranges, negated } => insts.push(NfaInst::Class {
            ranges: ranges.clone(),
            negated: *negated,
        }),
        Expr::Start => insts.push(NfaInst::Start),
        Expr::End => insts.push(NfaInst::End),
        Expr::Seq(items) => {
            for item in items {
                compile_expr(item, insts);
            }
        }
        Expr::Alt(branches) => {
            if branches.is_empty() {
                return;
            }
            let mut end_jumps = Vec::new();
            for (i, branch) in branches.iter().enumerate() {
                let is_last = i + 1 == branches.len();
                if is_last {
                    compile_expr(branch, insts);
                } else {
                    let split_idx = insts.len();
                    insts.push(NfaInst::Split(0, 0));
                    let first_start = insts.len();
                    compile_expr(branch, insts);
                    let jump_idx = insts.len();
                    insts.push(NfaInst::Jump(0));
                    end_jumps.push(jump_idx);
                    let next_start = insts.len();
                    insts[split_idx] = NfaInst::Split(first_start, next_start);
                }
            }
            let end_idx = insts.len();
            for j in end_jumps {
                insts[j] = NfaInst::Jump(end_idx);
            }
        }
        Expr::Repeat { inner, min, max } => {
            for _ in 0..*min {
                compile_expr(inner, insts);
            }
            match max {
                None => {
                    // Zero or more repetitions of `inner`.
                    let split_idx = insts.len();
                    insts.push(NfaInst::Split(0, 0));
                    let body_start = insts.len();
                    compile_expr(inner, insts);
                    insts.push(NfaInst::Jump(split_idx));
                    let after = insts.len();
                    insts[split_idx] = NfaInst::Split(body_start, after);
                }
                Some(max_count) => {
                    let extra = max_count.saturating_sub(*min);
                    for _ in 0..extra {
                        let split_idx = insts.len();
                        insts.push(NfaInst::Split(0, 0));
                        let body_start = insts.len();
                        compile_expr(inner, insts);
                        let after = insts.len();
                        insts[split_idx] = NfaInst::Split(body_start, after);
                    }
                }
            }
        }
    }
}
