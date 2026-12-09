use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

/// CrossOver 26.3 REST endpoint returning the catalog app icon index.
pub const ICON_INDEX_URL: &str = "https://www.codeweavers.com/bin/rest/app/img_icon";

/// How long the cached icon index JSON is considered fresh before re-fetching.
const ICON_INDEX_TTL: Duration = Duration::from_secs(24 * 60 * 60);

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// An entry in CrossOver's catalog app icon index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IconEntry {
    pub appid: String,
    pub sha1: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
struct RawIconRecord {
    app_id: serde_json::Value,
    sha1: String,
    img_icon: String,
}

fn crossover_cache_dir() -> PathBuf {
    let home = cx_core::paths::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join("Library/Caches/com.codeweavers.CrossOver")
}

/// Returns CrossOver's icon cache directory:
/// `~/Library/Caches/com.codeweavers.CrossOver/icons`
pub fn icons_cache_dir() -> PathBuf {
    crossover_cache_dir().join("icons")
}

/// Returns the disk cache path for the fetched icon index JSON:
/// `~/Library/Caches/com.codeweavers.CrossOver/icon_index_rs.json`
pub fn icon_index_cache_path() -> PathBuf {
    crossover_cache_dir().join("icon_index_rs.json")
}

fn is_safe_sha1_filename(sha1: &str) -> bool {
    !sha1.is_empty()
        && sha1 != "."
        && sha1 != ".."
        && !sha1.contains('/')
        && !sha1.contains('\\')
        && !sha1.contains('\0')
}

fn is_valid_cached_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

fn next_temp_path(dir: &Path, label: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    dir.join(format!(".{}.tmp.{}.{}", label, pid, n))
}

fn parse_icon_index_json(bytes: &[u8]) -> Option<HashMap<String, IconEntry>> {
    let records: Vec<RawIconRecord> = serde_json::from_slice(bytes).ok()?;
    let mut map = HashMap::with_capacity(records.len());

    for rec in records {
        let raw_id = match rec.app_id {
            serde_json::Value::String(s) => s,
            serde_json::Value::Number(n) => n.to_string(),
            _ => continue,
        };
        let raw_id = raw_id.trim();
        let sha1 = rec.sha1.trim();
        let url = rec.img_icon.trim();

        if raw_id.is_empty() || url.is_empty() || !is_safe_sha1_filename(sha1) {
            continue;
        }

        let appid = if raw_id.starts_with("com.codeweavers.") {
            raw_id.to_string()
        } else {
            format!("com.codeweavers.c4.{}", raw_id)
        };

        map.insert(
            appid.clone(),
            IconEntry {
                appid,
                sha1: sha1.to_string(),
                url: url.to_string(),
            },
        );
    }

    Some(map)
}

fn read_cached_index(path: &Path, ttl: Duration) -> (Option<HashMap<String, IconEntry>>, bool) {
    let Ok(bytes) = fs::read(path) else {
        return (None, false);
    };
    let Some(parsed) = parse_icon_index_json(&bytes) else {
        return (None, false);
    };
    if parsed.is_empty() {
        return (None, false);
    }

    let is_fresh = fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
        .map(|age| age <= ttl)
        .unwrap_or(false);

    (Some(parsed), is_fresh)
}

fn write_bytes_atomically(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let Some(parent) = dest.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent)?;
    let label = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("icon_index");
    let tmp = next_temp_path(parent, label);
    if let Err(err) = fs::write(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn fetch_index_bytes(url: &str) -> Option<Vec<u8>> {
    let output = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--max-time", "8", "--", url])
        .output()
        .ok()?;

    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }

    Some(output.stdout)
}

/// Loads the catalog app icon index from the local disk cache if fresh, or
/// fetches `https://www.codeweavers.com/bin/rest/app/img_icon` via `/usr/bin/curl`.
///
/// Falls back gracefully to a stale cached index (or an empty map) when offline.
pub fn load_or_fetch_icon_index() -> HashMap<String, IconEntry> {
    load_or_fetch_icon_index_with(&icon_index_cache_path(), ICON_INDEX_URL, ICON_INDEX_TTL)
}

fn load_or_fetch_icon_index_with(
    cache_path: &Path,
    url: &str,
    ttl: Duration,
) -> HashMap<String, IconEntry> {
    let (cached, is_fresh) = read_cached_index(cache_path, ttl);
    if is_fresh {
        if let Some(index) = cached {
            return index;
        }
    }

    if let Some(bytes) = fetch_index_bytes(url) {
        if let Some(index) = parse_icon_index_json(&bytes) {
            if !index.is_empty() {
                let _ = write_bytes_atomically(cache_path, &bytes);
                return index;
            }
        }
    }

    cached.unwrap_or_default()
}

/// Scans `icons_cache_dir()` and returns all `appid -> path` entries whose
/// `<sha1>` icon file already exists on disk.
pub fn resolve_cached_icons(index: &HashMap<String, IconEntry>) -> HashMap<String, PathBuf> {
    resolve_cached_icons_in(index, &icons_cache_dir())
}

fn resolve_cached_icons_in(
    index: &HashMap<String, IconEntry>,
    icons_dir: &Path,
) -> HashMap<String, PathBuf> {
    let Ok(entries) = fs::read_dir(icons_dir) else {
        return HashMap::new();
    };

    let mut present_files = HashSet::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_valid_cached_file(&path) {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            present_files.insert(name.to_string());
        }
    }

    let mut resolved = HashMap::new();
    for (appid, icon) in index {
        if present_files.contains(&icon.sha1) {
            resolved.insert(appid.clone(), icons_dir.join(&icon.sha1));
        }
    }
    resolved
}

fn download_icon_atomically(url: &str, icons_dir: &Path, sha1: &str) -> Option<PathBuf> {
    if !is_safe_sha1_filename(sha1) || url.is_empty() {
        return None;
    }

    let dest = icons_dir.join(sha1);
    if is_valid_cached_file(&dest) {
        return Some(dest);
    }

    fs::create_dir_all(icons_dir).ok()?;
    let tmp = next_temp_path(icons_dir, sha1);

    let status = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--max-time", "10", "-o"])
        .arg(&tmp)
        .args(["--", url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok();

    let ok = status.map(|s| s.success()).unwrap_or(false) && is_valid_cached_file(&tmp);
    if !ok {
        let _ = fs::remove_file(&tmp);
        return None;
    }

    match fs::rename(&tmp, &dest) {
        Ok(()) => Some(dest),
        Err(_) => {
            let _ = fs::remove_file(&tmp);
            if is_valid_cached_file(&dest) {
                Some(dest)
            } else {
                None
            }
        }
    }
}

/// For each requested `appid`, returns `icons/<sha1>` immediately if already
/// cached on disk; otherwise downloads `entry.url` atomically via
/// `/usr/bin/curl -fsSL --max-time 10` into `icons/<sha1>` and returns its path.
pub fn fetch_icons_for_appids(
    index: &HashMap<String, IconEntry>,
    appids: &[String],
) -> HashMap<String, PathBuf> {
    fetch_icons_for_appids_in(index, appids, &icons_cache_dir())
}

fn fetch_icons_for_appids_in(
    index: &HashMap<String, IconEntry>,
    appids: &[String],
    icons_dir: &Path,
) -> HashMap<String, PathBuf> {
    let mut results = HashMap::new();

    for appid in appids {
        if results.contains_key(appid) {
            continue;
        }
        let Some(entry) = index.get(appid) else {
            continue;
        };

        let dest = icons_dir.join(&entry.sha1);
        if is_valid_cached_file(&dest) {
            results.insert(appid.clone(), dest);
            continue;
        }

        if let Some(path) = download_icon_atomically(&entry.url, icons_dir, &entry.sha1) {
            results.insert(appid.clone(), path);
        }
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(name: &str) -> PathBuf {
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cx-catalog-icons-test-{}-{}-{}",
            name,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn parse_sample_icon_index_json() {
        let sample = br#"[
            {"app_id":"206","img_icon":"https:\/\/media.codeweavers.com\/pub\/crossover\/website\/htmlimages\/Steam-Icon2.png","sha1":"3fd25510bc060bd8c7cd84c52c08d7790999b3c7"},
            {"app_id":16467,"img_icon":"https://media.codeweavers.com/pub/crossover/website/htmlimages/Quicken-Icon_1.png","sha1":"f1f58dd88c98a864cdda811b0f8e44e19728a526"},
            {"app_id":"999","img_icon":"https://example.com/bad.png","sha1":"../escape"}
        ]"#;

        let index = parse_icon_index_json(sample).expect("parse sample json");
        assert_eq!(index.len(), 2);

        let steam = index.get("com.codeweavers.c4.206").expect("steam entry");
        assert_eq!(steam.appid, "com.codeweavers.c4.206");
        assert_eq!(steam.sha1, "3fd25510bc060bd8c7cd84c52c08d7790999b3c7");
        assert_eq!(
            steam.url,
            "https://media.codeweavers.com/pub/crossover/website/htmlimages/Steam-Icon2.png"
        );

        let quicken = index
            .get("com.codeweavers.c4.16467")
            .expect("quicken entry");
        assert_eq!(quicken.sha1, "f1f58dd88c98a864cdda811b0f8e44e19728a526");
    }

    #[test]
    fn resolve_cached_and_offline_fallback() {
        let tmp = make_temp_dir("offline");
        let icons_dir = tmp.join("icons");
        fs::create_dir_all(&icons_dir).unwrap();
        let cache_file = tmp.join("icon_index_rs.json");

        let sample = br#"[
            {"app_id":"206","img_icon":"https://example.invalid/steam.png","sha1":"aaaa1111"},
            {"app_id":"11995","img_icon":"https://example.invalid/bnet.png","sha1":"bbbb2222"}
        ]"#;
        fs::write(&cache_file, sample).unwrap();
        fs::write(icons_dir.join("aaaa1111"), b"fake-png-bytes").unwrap();
        // Empty file should be ignored as invalid
        fs::write(icons_dir.join("bbbb2222"), b"").unwrap();

        // Fresh cache loads without touching network
        let index = load_or_fetch_icon_index_with(
            &cache_file,
            "https://127.0.0.1:1/unreachable",
            Duration::from_secs(3600),
        );
        assert_eq!(index.len(), 2);

        // Stale cache (ttl = 0) falls back gracefully when offline/unreachable
        let fallback = load_or_fetch_icon_index_with(
            &cache_file,
            "https://127.0.0.1:1/unreachable",
            Duration::ZERO,
        );
        assert_eq!(fallback.len(), 2);

        // Only non-empty cached file resolves
        let resolved = resolve_cached_icons_in(&index, &icons_dir);
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            resolved.get("com.codeweavers.c4.206"),
            Some(&icons_dir.join("aaaa1111"))
        );

        // fetch_icons_for_appids returns cached entry immediately without downloading
        let fetched = fetch_icons_for_appids_in(
            &index,
            &["com.codeweavers.c4.206".to_string()],
            &icons_dir,
        );
        assert_eq!(
            fetched.get("com.codeweavers.c4.206"),
            Some(&icons_dir.join("aaaa1111"))
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fetch_icons_downloads_atomically_and_cleans_up_failures() {
        let tmp = make_temp_dir("download");
        let icons_dir = tmp.join("icons");
        let source_icon = tmp.join("source.png");
        fs::write(&source_icon, b"\x89PNG\r\n\x1a\ntest-icon-payload").unwrap();

        let mut index = HashMap::new();
        index.insert(
            "com.codeweavers.c4.206".to_string(),
            IconEntry {
                appid: "com.codeweavers.c4.206".to_string(),
                sha1: "deadbeef01".to_string(),
                url: format!("file://{}", source_icon.display()),
            },
        );
        index.insert(
            "com.codeweavers.c4.999".to_string(),
            IconEntry {
                appid: "com.codeweavers.c4.999".to_string(),
                sha1: "deadbeef02".to_string(),
                url: format!("file://{}/missing.png", tmp.display()),
            },
        );

        let fetched = fetch_icons_for_appids_in(
            &index,
            &[
                "com.codeweavers.c4.206".to_string(),
                "com.codeweavers.c4.999".to_string(),
                "com.codeweavers.c4.404".to_string(),
            ],
            &icons_dir,
        );

        let expected = icons_dir.join("deadbeef01");
        assert_eq!(fetched.len(), 1);
        assert_eq!(fetched.get("com.codeweavers.c4.206"), Some(&expected));
        assert_eq!(
            fs::read(&expected).unwrap(),
            b"\x89PNG\r\n\x1a\ntest-icon-payload"
        );

        // Ensure failed download left no temp files behind
        let leftover: Vec<_> = fs::read_dir(&icons_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftover, vec!["deadbeef01"]);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_real_popular_cached_icons() {
        let icons_dir = icons_cache_dir();
        if !icons_dir.is_dir() {
            eprintln!("Skipping real cached icons test (cache dir not found)");
            return;
        }

        let index = load_or_fetch_icon_index();
        assert!(
            !index.is_empty(),
            "expected non-empty CrossOver icon index (from cache or REST endpoint)"
        );
        assert!(
            icon_index_cache_path().is_file(),
            "expected icon_index_rs.json to be written to disk cache"
        );

        let resolved = resolve_cached_icons(&index);

        let popular_appids = [
            "com.codeweavers.c4.206",   // Steam
            "com.codeweavers.c4.11995", // Battle.net
            "com.codeweavers.c4.13624", // GOG Galaxy
            "com.codeweavers.c4.16276", // Epic Games Launcher
            "com.codeweavers.c4.16315", // Rockstar Games Launcher
            "com.codeweavers.c4.16467", // Quicken Classic
            "com.codeweavers.c4.16991", // Ubisoft Connect
            "com.codeweavers.c4.17737", // EA App
        ];

        for appid in &popular_appids {
            let entry = index
                .get(*appid)
                .unwrap_or_else(|| panic!("expected {} in icon index", appid));
            let expected_path = icons_dir.join(&entry.sha1);
            if expected_path.is_file() {
                assert_eq!(
                    resolved.get(*appid),
                    Some(&expected_path),
                    "expected {} to resolve to {:?}",
                    appid,
                    expected_path
                );
            }
        }

        // Verify all 8 real cached Popular Applications resolved on this machine
        let matched_popular: Vec<&str> = popular_appids
            .iter()
            .copied()
            .filter(|id| resolved.contains_key(*id))
            .collect();
        eprintln!(
            "Resolved {} cached icons ({} of 8 popular apps)",
            resolved.len(),
            matched_popular.len()
        );
        assert_eq!(
            matched_popular.len(),
            8,
            "expected all 8 cached Popular Applications to resolve, got {:?}",
            matched_popular
        );

        // Verify fetch_icons_for_appids returns all 8 immediately from disk cache
        let appid_vec: Vec<String> = popular_appids.iter().map(|s| (*s).to_string()).collect();
        let fetched = fetch_icons_for_appids(&index, &appid_vec);
        assert_eq!(fetched.len(), 8);
        for appid in &appid_vec {
            let path = fetched.get(appid).expect("fetched popular icon");
            assert!(path.is_file(), "expected cached icon file at {:?}", path);
        }
    }
}
