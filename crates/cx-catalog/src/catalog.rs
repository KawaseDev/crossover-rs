use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;
use cx_core::{BottleInfo, BottleTemplate, EnginePaths, UserPaths};
use glob::{MatchOptions, Pattern};

use crate::parser::{
    parse_tie_file_for_version, parse_version_tuple, upgrade_to_64bit, AppProfile, MedalRating,
    TieDatabase, DEFAULT_CX_VERSION,
};

/// Well-known fallback popular app IDs if a catalog lacks `<highlightedapps>`.
const FALLBACK_POPULAR_APPIDS: &[&str] = &[
    "com.codeweavers.c4.206",   // Steam
    "com.codeweavers.c4.11995", // Battle.net Desktop App
    "com.codeweavers.c4.13624", // GOG Galaxy
    "com.codeweavers.c4.16276", // Epic Games Store
    "com.codeweavers.c4.17737", // EA App
    "com.codeweavers.c4.16467", // Quicken Classic
    "com.codeweavers.c4.16991", // Ubisoft Connect
    "com.codeweavers.c4.16315", // Rockstar Games Launcher
    "com.codeweavers.c4.7437",  // Microsoft Office 2010
];

/// Existing bottles grouped by compatibility with an `AppProfile`.
#[derive(Debug, Clone)]
pub struct BottleCompatibility<'a> {
    pub recommended: Vec<&'a BottleInfo>,
    pub compatible: Vec<&'a BottleInfo>,
    pub incompatible: Vec<&'a BottleInfo>,
}

/// Bottle templates grouped by compatibility with an `AppProfile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateCompatibility {
    pub recommended: Vec<BottleTemplate>,
    pub compatible: Vec<BottleTemplate>,
    pub incompatible: Vec<BottleTemplate>,
}

/// Indexed, searchable catalog of CrossTie applications, dependencies, and compatibility rules.
#[derive(Debug, Clone)]
pub struct SoftwareCatalog {
    apps: Vec<AppProfile>,
    appid_index: HashMap<String, usize>,
    highlighted_mac_appids: Vec<String>,
    unknown_app: AppProfile,
    cx_version: (u32, u32, u32),
}

impl SoftwareCatalog {
    /// Loads the CrossTie catalog from CrossOver engine and user directories:
    /// - `crossover.tie` (preferring newer `user.tie_dir/crossover.tie` over `engine.crossover_tie()`)
    /// - `engine.unknown_tie()`
    /// - Any extra `*.tie`, `*.tie.gz`, `*.c4p`, `*.c4p.gz` in `user.tie_dir`
    pub fn load(engine: &EnginePaths, user: &UserPaths) -> Result<Self> {
        let cx_version = parse_version_tuple(&engine.product_version());

        let engine_tie = engine.crossover_tie();
        let user_tie = user.tie_dir.join("crossover.tie");
        let primary_tie = choose_newer_tie(&user_tie, &engine_tie);

        let db = if let Some(path) = primary_tie {
            parse_tie_file_for_version(&path, cx_version)?
        } else {
            TieDatabase::default()
        };

        let unknown = load_unknown_profile(&engine.unknown_tie(), cx_version);
        let mut catalog = Self::from_database_with_version(db, unknown, cx_version);

        // Merge any extra `.tie` / `.c4p` files placed in `user.tie_dir`.
        if user.tie_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&user.tie_dir) {
                let mut extra_paths: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file() && is_extra_tie_file(p))
                    .collect();
                extra_paths.sort();

                for path in extra_paths {
                    if let Ok(extra_db) = parse_tie_file_for_version(&path, cx_version) {
                        catalog.merge_database(extra_db);
                    }
                }
            }
        }

        Ok(catalog)
    }

    /// Constructs a `SoftwareCatalog` directly from a parsed `TieDatabase`.
    pub fn from_database(db: TieDatabase, unknown: Option<AppProfile>) -> Self {
        Self::from_database_with_version(db, unknown, DEFAULT_CX_VERSION)
    }

    fn from_database_with_version(
        db: TieDatabase,
        unknown: Option<AppProfile>,
        cx_version: (u32, u32, u32),
    ) -> Self {
        let mut catalog = Self {
            apps: Vec::with_capacity(db.apps.len()),
            appid_index: HashMap::with_capacity(db.apps.len()),
            highlighted_mac_appids: Vec::new(),
            unknown_app: unknown.unwrap_or_else(default_unknown_app),
            cx_version,
        };
        catalog.unknown_app.is_unknown_app = true;
        catalog.merge_database(db);
        catalog
    }

    /// Loads and merges an additional `.tie` or `.c4p` file into this catalog,
    /// returning its `<autorun>` appid if specified.
    pub fn load_tie_file(&mut self, path: &Path) -> Result<Option<String>> {
        let db = parse_tie_file_for_version(path, self.cx_version)?;
        let autorun = db.autorun_appid.clone();
        self.merge_database(db);
        Ok(autorun)
    }

    /// Merges a parsed `TieDatabase` into this catalog, overriding existing `appid`s.
    pub fn merge_database(&mut self, db: TieDatabase) {
        for appid in db.highlighted_mac_appids {
            if !self.highlighted_mac_appids.contains(&appid) {
                self.highlighted_mac_appids.push(appid);
            }
        }

        for mut app in db.apps {
            if app.appid == "com.codeweavers.unknown" {
                app.is_unknown_app = true;
                self.unknown_app = app;
                continue;
            }
            if let Some(&idx) = self.appid_index.get(&app.appid) {
                self.apps[idx] = app;
            } else {
                let idx = self.apps.len();
                let key = app.appid.clone();
                self.apps.push(app);
                self.appid_index.insert(key, idx);
            }
        }
    }

    /// Total number of indexed apps (excluding the separate `unknown_app` fallback).
    pub fn app_count(&self) -> usize {
        self.apps.len()
    }

    /// All indexed application and component profiles.
    pub fn all_apps(&self) -> &[AppProfile] {
        &self.apps
    }

    /// Resolves Mac highlighted applications in order, falling back to top-rated popular apps if empty.
    pub fn popular_apps(&self, hide_untested: bool) -> Vec<&AppProfile> {
        let mut results: Vec<&AppProfile> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();

        for appid in &self.highlighted_mac_appids {
            if let Some(app) = self.get_by_appid(appid) {
                if app.is_application()
                    && (!hide_untested || app.is_tested_and_working())
                    && seen.insert(app.appid.as_str())
                {
                    results.push(app);
                }
            }
        }

        if !results.is_empty() {
            return results;
        }

        // Fallback 1: well-known popular app IDs if present in the catalog.
        for &appid in FALLBACK_POPULAR_APPIDS {
            if let Some(app) = self.get_by_appid(appid) {
                if app.is_application()
                    && (!hide_untested || app.is_tested_and_working())
                    && seen.insert(app.appid.as_str())
                {
                    results.push(app);
                }
            }
        }
        if !results.is_empty() {
            return results;
        }

        // Fallback 2: top-rated applications sorted by (rating, num_ratings, name).
        let mut candidates: Vec<&AppProfile> = self
            .apps
            .iter()
            .filter(|a| a.is_application() && (!hide_untested || a.is_tested_and_working()))
            .collect();
        candidates.sort_by(|a, b| {
            let ra = a.medal.as_ref().map_or(0, |m| m.rating);
            let rb = b.medal.as_ref().map_or(0, |m| m.rating);
            let na = a.medal.as_ref().map_or(0, |m| m.num_ratings);
            let nb = b.medal.as_ref().map_or(0, |m| m.num_ratings);
            rb.cmp(&ra)
                .then_with(|| nb.cmp(&na))
                .then_with(|| a.name.cmp(&b.name))
        });
        candidates.truncate(12);
        candidates
    }

    /// Searches applications by case-insensitive substring & token match, prioritizing exact/prefix
    /// name matches, then rating, then category/description matches.
    pub fn search(&self, query: &str, hide_untested: bool, limit: usize) -> Vec<&AppProfile> {
        if limit == 0 {
            return Vec::new();
        }

        let trimmed = query.trim();
        if trimmed.is_empty() {
            let mut pop = self.popular_apps(hide_untested);
            pop.truncate(limit);
            return pop;
        }

        let q_lower = trimmed.to_lowercase();
        let tokens: Vec<&str> = q_lower.split_whitespace().collect();

        let mut scored: Vec<(i64, &AppProfile)> = Vec::new();

        for app in &self.apps {
            if app.is_unknown_app {
                continue;
            }
            let exact_id = app.appid.eq_ignore_ascii_case(trimmed)
                || app
                    .steam_id
                    .as_deref()
                    .is_some_and(|sid| sid == trimmed);

            if !exact_id && !app.is_application() {
                continue;
            }
            if !exact_id && hide_untested && !app.is_tested_and_working() {
                continue;
            }

            if let Some(score) = score_app(app, &q_lower, &tokens, exact_id) {
                scored.push((score, app));
            }
        }

        scored.sort_by(|(sa, a), (sb, b)| {
            sb.cmp(sa)
                .then_with(|| a.name.len().cmp(&b.name.len()))
                .then_with(|| a.name.cmp(&b.name))
        });
        scored.truncate(limit);
        scored.into_iter().map(|(_, app)| app).collect()
    }

    /// O(1) lookup of an application or component profile by `appid`.
    pub fn get_by_appid(&self, appid: &str) -> Option<&AppProfile> {
        if appid == "com.codeweavers.unknown" {
            return Some(&self.unknown_app);
        }
        self.appid_index.get(appid).map(|&idx| &self.apps[idx])
    }

    /// Returns the `com.codeweavers.unknown` ("Unlisted Application") profile.
    pub fn unknown_app(&self) -> AppProfile {
        self.unknown_app.clone()
    }

    /// Matches a local installer file path against `<downloadglob>` patterns across the catalog.
    pub fn match_installer_file(&self, path: &Path) -> Vec<&AppProfile> {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return Vec::new();
        };
        if file_name.is_empty() {
            return Vec::new();
        }

        let full_path_norm = path.to_string_lossy().replace('\\', "/");
        let match_opts = MatchOptions {
            case_sensitive: false,
            require_literal_separator: false,
            require_literal_leading_dot: false,
        };

        let mut matches: Vec<(u8, u8, u32, &AppProfile)> = Vec::new();

        for app in &self.apps {
            if app.download_globs.is_empty() {
                continue;
            }

            let mut best_match_kind: u8 = 0; // 2 = exact filename, 1 = wildcard glob
            for raw_glob in &app.download_globs {
                let g = raw_glob.trim();
                if g.is_empty() {
                    continue;
                }
                if !g.contains('*') && !g.contains('?') && !g.contains('[') {
                    if g.eq_ignore_ascii_case(file_name) {
                        best_match_kind = 2;
                        break;
                    }
                    continue;
                }

                let normalized_glob = g.replace('\\', "/");
                let target = if normalized_glob.contains('/') {
                    full_path_norm.as_str()
                } else {
                    file_name
                };
                if let Ok(pat) = Pattern::new(&normalized_glob) {
                    if pat.matches_with(target, match_opts) {
                        best_match_kind = best_match_kind.max(1);
                    }
                }
            }

            if best_match_kind > 0 {
                let rating = app.medal.as_ref().map_or(0, |m| m.rating);
                let num = app.medal.as_ref().map_or(0, |m| m.num_ratings);
                matches.push((best_match_kind, rating, num, app));
            }
        }

        matches.sort_by(|(ka, ra, na, a), (kb, rb, nb, b)| {
            kb.cmp(ka)
                .then_with(|| rb.cmp(ra))
                .then_with(|| nb.cmp(na))
                .then_with(|| a.name.cmp(&b.name))
        });

        matches.into_iter().map(|(_, _, _, app)| app).collect()
    }

    /// Transitive `<predependency>` / `<postdependency>` resolution in install order with cycle breaking.
    /// Does not include `appid` itself.
    pub fn resolve_dependencies(&self, appid: &str) -> Vec<&AppProfile> {
        let Some(root) = self.get_by_appid(appid) else {
            return Vec::new();
        };

        let mut visited: HashSet<&str> = HashSet::new();
        let mut ordered: Vec<&AppProfile> = Vec::new();
        visited.insert(root.appid.as_str());

        for dep_id in &root.install_profile.pre_dependencies {
            self.visit_dependency(dep_id, &mut visited, &mut ordered);
        }
        for dep_id in &root.install_profile.post_dependencies {
            self.visit_dependency(dep_id, &mut visited, &mut ordered);
        }

        ordered
    }

    fn visit_dependency<'a>(
        &'a self,
        appid: &str,
        visited: &mut HashSet<&'a str>,
        ordered: &mut Vec<&'a AppProfile>,
    ) {
        let Some(dep) = self.get_by_appid(appid) else {
            return;
        };
        if !visited.insert(dep.appid.as_str()) {
            return;
        }
        for pre in &dep.install_profile.pre_dependencies {
            self.visit_dependency(pre, visited, ordered);
        }
        ordered.push(dep);
        for post in &dep.install_profile.post_dependencies {
            self.visit_dependency(post, visited, ordered);
        }
    }

    /// Groups existing bottles into `recommended`, `compatible`, and `incompatible` for `app`.
    pub fn classify_bottles<'a>(
        &self,
        app: &AppProfile,
        bottles: &'a [BottleInfo],
    ) -> BottleCompatibility<'a> {
        let parsed_templates: Vec<BottleTemplate> = app
            .bottle_templates
            .iter()
            .filter_map(|id| BottleTemplate::from_id(id))
            .collect();

        let has_64 = parsed_templates.iter().any(|t| t.is_64bit());
        let has_32 = parsed_templates.iter().any(|t| !t.is_64bit());
        let requires_64bit_only = has_64 && !has_32;

        let mut recommended: Vec<(usize, &'a BottleInfo)> = Vec::new();
        let mut compatible: Vec<&'a BottleInfo> = Vec::new();
        let mut incompatible: Vec<&'a BottleInfo> = Vec::new();

        for bottle in bottles {
            let bottle_is_32bit = bottle.is_32bit || !bottle.template.is_64bit();

            if parsed_templates.is_empty() {
                if !bottle_is_32bit {
                    recommended.push((0, bottle));
                } else {
                    compatible.push(bottle);
                }
                continue;
            }

            if let Some(pos) = parsed_templates.iter().position(|&t| t == bottle.template) {
                // Exact template match in app's preference list (must also agree on bitness).
                if bottle_is_32bit == !bottle.template.is_64bit() {
                    recommended.push((pos, bottle));
                } else if requires_64bit_only && bottle_is_32bit {
                    incompatible.push(bottle);
                } else {
                    compatible.push(bottle);
                }
            } else if requires_64bit_only && bottle_is_32bit {
                // A 64-bit-only application cannot run in a 32-bit bottle.
                incompatible.push(bottle);
            } else {
                // Either another 64-bit Windows version, or a 64-bit WoW64 bottle for a 32-bit app,
                // or another 32-bit Windows version for a 32-bit-capable app.
                compatible.push(bottle);
            }
        }

        // Order recommended bottles by the app's template preference order, preserving relative order.
        recommended.sort_by_key(|&(pos, _)| pos);

        BottleCompatibility {
            recommended: recommended.into_iter().map(|(_, b)| b).collect(),
            compatible,
            incompatible,
        }
    }

    /// Groups available `BottleTemplate`s into `recommended`, `compatible`, and `incompatible` for `app`.
    pub fn classify_templates(
        &self,
        app: &AppProfile,
        enable_32bit: bool,
    ) -> TemplateCompatibility {
        let available = BottleTemplate::available(enable_32bit);
        let parsed_templates: Vec<BottleTemplate> = app
            .bottle_templates
            .iter()
            .filter_map(|id| BottleTemplate::from_id(id))
            .collect();

        let has_64 = parsed_templates.iter().any(|t| t.is_64bit());
        let has_32 = parsed_templates.iter().any(|t| !t.is_64bit());
        let requires_64bit_only = has_64 && !has_32;

        let mut recommended: Vec<BottleTemplate> = Vec::new();
        let mut compatible: Vec<BottleTemplate> = Vec::new();
        let mut incompatible: Vec<BottleTemplate> = Vec::new();

        if parsed_templates.is_empty() {
            for tmpl in available {
                if tmpl == BottleTemplate::Win10_64 || tmpl == BottleTemplate::Win11_64 {
                    recommended.push(tmpl);
                } else {
                    compatible.push(tmpl);
                }
            }
            return TemplateCompatibility {
                recommended,
                compatible,
                incompatible,
            };
        }

        // First collect exact matches in the app's stated preference order.
        for &pref in &parsed_templates {
            if available.contains(&pref) && !recommended.contains(&pref) {
                recommended.push(pref);
            }
        }

        // If 32-bit is disabled and the app only listed 32-bit templates, promote the 64-bit
        // counterpart of its preferred templates so the user still has a clear recommendation.
        if recommended.is_empty() && !enable_32bit {
            for &pref in &parsed_templates {
                let upgraded = upgrade_to_64bit(pref);
                if available.contains(&upgraded) && !recommended.contains(&upgraded) {
                    recommended.push(upgraded);
                }
            }
        }

        for tmpl in available {
            if recommended.contains(&tmpl) {
                continue;
            }
            if requires_64bit_only && !tmpl.is_64bit() {
                incompatible.push(tmpl);
            } else {
                compatible.push(tmpl);
            }
        }

        TemplateCompatibility {
            recommended,
            compatible,
            incompatible,
        }
    }

    /// Parses a `com-codeweavers-crossover-crosstie://...` URL and returns the target `appid`.
    pub fn parse_crosstie_url(url: &str) -> Option<String> {
        parse_crosstie_url(url)
    }
}

/// Parses a `com-codeweavers-crossover-crosstie://...` URL and extracts the target `appid`.
pub fn parse_crosstie_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let scheme = "com-codeweavers-crossover-crosstie://";
    let prefix = trimmed.get(..scheme.len())?;
    if !prefix.eq_ignore_ascii_case(scheme) {
        return None;
    }

    let rest = &trimmed[scheme.len()..];
    let (path_part, query_part) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };

    // 1. Check query string for `appid=...`
    if let Some(query) = query_part {
        let query = query.split('#').next().unwrap_or(query);
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k.eq_ignore_ascii_case("appid") {
                    let decoded = percent_decode(v);
                    if let Some(normalized) = normalize_crosstie_id(&decoded) {
                        return Some(normalized);
                    }
                }
            }
        }
    }

    // 2. Inspect path segments (e.g. `com.codeweavers.c4.206`, `install/com.codeweavers.c4.206`, `206`).
    let clean_path = path_part.split('#').next().unwrap_or(path_part);
    let segments: Vec<String> = clean_path
        .split('/')
        .map(|s| percent_decode(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();

    if segments.is_empty() {
        return None;
    }

    // Prefer any segment that looks like a full CrossTie appid (`com.codeweavers.*`).
    for seg in &segments {
        let stripped = strip_tie_extension(seg);
        if stripped.starts_with("com.codeweavers.") {
            return Some(stripped.to_string());
        }
    }

    // Otherwise check the last meaningful segment (skipping leading action verbs like `install`/`app`/`open`).
    let candidate = segments.last()?;
    normalize_crosstie_id(candidate)
}

fn strip_tie_extension(s: &str) -> &str {
    s.strip_suffix(".tie.gz")
        .or_else(|| s.strip_suffix(".c4p.gz"))
        .or_else(|| s.strip_suffix(".tie"))
        .or_else(|| s.strip_suffix(".c4p"))
        .unwrap_or(s)
}

fn normalize_crosstie_id(raw: &str) -> Option<String> {
    let trimmed = strip_tie_extension(raw.trim());
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Some(format!("com.codeweavers.c4.{}", trimmed));
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "install" | "open" | "app" | "crosstie"
    ) {
        return None;
    }
    Some(trimmed.to_string())
}

fn percent_decode(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn score_app(app: &AppProfile, q_lower: &str, tokens: &[&str], exact_id: bool) -> Option<i64> {
    let rating_bonus = app
        .medal
        .as_ref()
        .map_or(0i64, |m| (m.rating as i64) * 100 + (m.num_ratings.min(500) as i64));

    if exact_id {
        return Some(9_500 + rating_bonus);
    }

    let name_lower = app.name.to_lowercase();

    // Tier 1: Exact name match
    if name_lower == q_lower {
        return Some(10_000 + rating_bonus);
    }

    // Tier 2: Name prefix match
    if name_lower.starts_with(q_lower) {
        return Some(8_000 + rating_bonus);
    }

    // Tier 3: Localized name exact match
    if app
        .localized_names
        .iter()
        .any(|ln| ln.to_lowercase() == q_lower)
    {
        return Some(7_500 + rating_bonus);
    }

    // Tier 4: Word-boundary match in name (e.g. "Office" in "Microsoft Office 2010")
    if has_word_prefix(&name_lower, q_lower) {
        return Some(6_000 + rating_bonus);
    }

    // Tier 5: Substring match in name
    if name_lower.contains(q_lower) {
        return Some(5_000 + rating_bonus);
    }

    // Tier 6: All tokens present in name (or any localized name)
    if tokens.len() > 1 && tokens.iter().all(|t| name_lower.contains(t)) {
        return Some(4_200 + rating_bonus);
    }

    if app.localized_names.iter().any(|ln| {
        let l = ln.to_lowercase();
        l.contains(q_lower) || (tokens.len() > 1 && tokens.iter().all(|t| l.contains(t)))
    }) {
        return Some(3_800 + rating_bonus);
    }

    // Tier 7: Category match (alone or combined with name)
    let cats_lower: Vec<String> = app.categories.iter().map(|c| c.to_lowercase()).collect();
    if cats_lower.iter().any(|c| c.contains(q_lower))
        || tokens
            .iter()
            .all(|t| name_lower.contains(t) || cats_lower.iter().any(|c| c.contains(t)))
    {
        return Some(2_500 + rating_bonus);
    }

    // Tier 8: Description match (substring or all tokens across name + categories + description)
    let desc_lower = app.description.to_lowercase();
    if desc_lower.contains(q_lower)
        || tokens.iter().all(|t| {
            name_lower.contains(t)
                || cats_lower.iter().any(|c| c.contains(t))
                || desc_lower.contains(t)
        })
    {
        return Some(1_500 + rating_bonus);
    }

    None
}

fn has_word_prefix(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        if abs == 0 {
            return true;
        }
        let prev = haystack[..abs].chars().next_back().unwrap_or(' ');
        if !prev.is_alphanumeric() {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

fn choose_newer_tie(user_tie: &Path, engine_tie: &Path) -> Option<PathBuf> {
    let user_exists = user_tie.is_file();
    let engine_exists = engine_tie.is_file();
    match (user_exists, engine_exists) {
        (true, true) => {
            let user_mtime = file_mtime(user_tie);
            let engine_mtime = file_mtime(engine_tie);
            if user_mtime >= engine_mtime {
                Some(user_tie.to_path_buf())
            } else {
                Some(engine_tie.to_path_buf())
            }
        }
        (true, false) => Some(user_tie.to_path_buf()),
        (false, true) => Some(engine_tie.to_path_buf()),
        (false, false) => None,
    }
}

fn file_mtime(path: &Path) -> SystemTime {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn is_extra_tie_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if lower == "crossover.tie" || lower == "unknown.tie" {
        return false;
    }
    lower.ends_with(".tie")
        || lower.ends_with(".tie.gz")
        || lower.ends_with(".c4p")
        || lower.ends_with(".c4p.gz")
}

fn load_unknown_profile(path: &Path, cx_version: (u32, u32, u32)) -> Option<AppProfile> {
    if !path.is_file() {
        return None;
    }
    let db = parse_tie_file_for_version(path, cx_version).ok()?;
    db.apps.into_iter().find(|a| a.appid == "com.codeweavers.unknown")
}

fn default_unknown_app() -> AppProfile {
    AppProfile {
        appid: "com.codeweavers.unknown".to_string(),
        name: "Unlisted Application".to_string(),
        description: "When installing an unknown application, CrossOver can't determine the correct bottle for installation, and is unable to download the installer file or necessary dependencies. Functionality of an unlisted application is unknown.".to_string(),
        categories: vec!["Unknown".to_string()],
        flags: vec!["application".to_string()],
        medal: Some(MedalRating {
            platform: "Mac".to_string(),
            rating: 0,
            version: String::new(),
            num_ratings: 0,
            last_tested: String::new(),
        }),
        bottle_templates: vec![
            "win10_64".to_string(),
            "win11_64".to_string(),
            "win7_64".to_string(),
            "win7".to_string(),
            "winxp".to_string(),
        ],
        is_unknown_app: true,
        ..AppProfile::default()
    }
}
