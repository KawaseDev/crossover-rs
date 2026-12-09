use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const GITHUB_REPO: &str = "KawaseDev/crossover-rs";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub name: String,
    pub body: String,
    pub html_url: String,
    pub asset_url: Option<String>,
    pub asset_name: Option<String>,
    pub asset_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpdateAvailable(ReleaseInfo),
    UpToDate { current: String, latest: String },
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Parse a semver-like string such as `"v26.3.1"`, `"26.3.0"`, or `"26.3.0-beta.1"`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let stripped = raw.trim().trim_start_matches(['v', 'V']);
    let core = stripped.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

/// Returns `true` if `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Parse the GitHub `/releases/latest` JSON payload into a `ReleaseInfo`.
pub fn parse_github_release_json(json_str: &str) -> Result<ReleaseInfo> {
    let gh: GhRelease =
        serde_json::from_str(json_str).context("parsing GitHub release JSON")?;
    let version = gh
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();

    // Prefer macOS arm64 .zip asset, falling back to any .zip asset
    let asset = gh
        .assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(".zip") && (lower.contains("arm64") || lower.contains("macos"))
        })
        .or_else(|| {
            gh.assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
        });

    Ok(ReleaseInfo {
        tag_name: gh.tag_name.clone(),
        version,
        name: gh.name.filter(|s| !s.trim().is_empty()).unwrap_or(gh.tag_name),
        body: gh.body.unwrap_or_default(),
        html_url: gh.html_url,
        asset_url: asset.map(|a| a.browser_download_url.clone()),
        asset_name: asset.map(|a| a.name.clone()),
        asset_size: asset.map(|a| a.size).unwrap_or(0),
    })
}

/// Query GitHub Releases for the latest release of `repo` and compare against `current_version`.
pub fn check_github_release(repo: &str, current_version: &str) -> Result<UpdateCheckResult> {
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    let ua = format!("CrossOver-RS/{}", current_version);

    let output = Command::new("/usr/bin/curl")
        .args([
            "-fsSL",
            "--max-time",
            "10",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: {}", ua),
            &url,
        ])
        .stdin(Stdio::null())
        .output()
        .context("running curl for GitHub release check")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "GitHub release check failed (HTTP/curl error): {}",
            stderr.trim()
        ));
    }

    let body = String::from_utf8(output.stdout).context("GitHub response was not UTF-8")?;
    let release = parse_github_release_json(&body)?;

    if is_newer_version(current_version, &release.version) {
        Ok(UpdateCheckResult::UpdateAvailable(release))
    } else {
        Ok(UpdateCheckResult::UpToDate {
            current: current_version.to_string(),
            latest: release.version,
        })
    }
}

/// Download a release `.zip` from GitHub, extract the new `CrossOver` binary, and install it
/// in-place into the current `.app` bundle (preserving `Contents/SharedSupport/CrossOver` and
/// `Contents/Resources` untouched).
pub fn download_and_install_update(release: &ReleaseInfo) -> Result<PathBuf> {
    let asset_url = release
        .asset_url
        .as_deref()
        .ok_or_else(|| anyhow!("Release {} has no downloadable macOS .zip asset.", release.tag_name))?;

    let target_app = locate_current_app_bundle()
        .ok_or_else(|| anyhow!("Updates can only be installed automatically when running from a .app bundle."))?;

    let tmp_root = std::env::temp_dir().join(format!(
        "crossover-rs-update-{}",
        uuid::Uuid::new_v4()
    ));
    let zip_path = tmp_root.join("release.zip");
    let extract_dir = tmp_root.join("extracted");
    fs::create_dir_all(&extract_dir)?;

    let dl_status = Command::new("/usr/bin/curl")
        .args([
            "-fL",
            "--max-time",
            "180",
            "-H",
            &format!("User-Agent: CrossOver-RS/{}", CURRENT_VERSION),
            "-o",
        ])
        .arg(&zip_path)
        .arg(asset_url)
        .stdin(Stdio::null())
        .status()
        .context("downloading update zip")?;

    if !dl_status.success() {
        let _ = fs::remove_dir_all(&tmp_root);
        return Err(anyhow!("Failed to download update archive from GitHub."));
    }

    let unzip_status = Command::new("/usr/bin/ditto")
        .args(["-xk"])
        .arg(&zip_path)
        .arg(&extract_dir)
        .stdin(Stdio::null())
        .status()
        .context("extracting update zip with ditto")?;

    if !unzip_status.success() {
        let _ = fs::remove_dir_all(&tmp_root);
        return Err(anyhow!("Failed to extract downloaded update archive."));
    }

    let new_bin = find_extracted_binary(&extract_dir)
        .ok_or_else(|| anyhow!("Could not find CrossOver binary inside update archive."))?;

    let dest_bin = target_app.join("Contents/MacOS/CrossOver");
    let staging_bin = target_app.join("Contents/MacOS/CrossOver.new");
    fs::copy(&new_bin, &staging_bin).context("staging updated binary")?;
    fs::set_permissions(&staging_bin, fs::Permissions::from_mode(0o755))?;
    fs::rename(&staging_bin, &dest_bin).context("replacing CrossOver binary")?;

    // Bump CFBundleVersion / CFBundleShortVersionString in Info.plist if present
    let plist_path = target_app.join("Contents/Info.plist");
    if let Ok(mut val) = plist::Value::from_file(&plist_path) {
        if let Some(dict) = val.as_dictionary_mut() {
            dict.insert(
                "CFBundleVersion".into(),
                plist::Value::String(release.version.clone()),
            );
            let short = release
                .version
                .split('.')
                .take(2)
                .collect::<Vec<_>>()
                .join(".");
            if !short.is_empty() {
                dict.insert(
                    "CFBundleShortVersionString".into(),
                    plist::Value::String(short),
                );
            }
            let _ = val.to_file_xml(&plist_path);
        }
    }

    // Re-sign only the updated main executable so bundled SharedSupport Wine signatures stay intact
    let _ = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&dest_bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let _ = fs::remove_dir_all(&tmp_root);
    Ok(target_app)
}

/// Schedule a clean relaunch of `app_bundle` shortly after the current process exits.
pub fn schedule_relaunch(app_bundle: &Path) {
    let quoted = format!(
        "'{}'",
        app_bundle.to_string_lossy().replace('\'', "'\\''")
    );
    let _ = Command::new("/bin/sh")
        .args(["-c", &format!("sleep 0.6; /usr/bin/open -n {}", quoted)])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn locate_current_app_bundle() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(app_dir) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            if app_dir.extension().and_then(|e| e.to_str()) == Some("app") && app_dir.is_dir() {
                return Some(app_dir.to_path_buf());
            }
        }
    }
    let user_app = crate::paths::home_dir()?.join("Applications/CrossOver.app");
    if user_app.is_dir() {
        return Some(user_app);
    }
    None
}

fn find_extracted_binary(root: &Path) -> Option<PathBuf> {
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("app") {
                let candidate = p.join("Contents/MacOS/CrossOver");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            if p.is_file()
                && p.file_name().and_then(|n| n.to_str()) == Some("CrossOver")
            {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison() {
        assert!(is_newer_version("26.3.0", "26.3.1"));
        assert!(is_newer_version("26.3.0", "v26.4.0"));
        assert!(is_newer_version("26.3.0", "27.0.0"));
        assert!(!is_newer_version("26.3.0", "v26.3.0"));
        assert!(!is_newer_version("26.3.1", "26.3.0"));
    }

    #[test]
    fn parses_github_release_payload() {
        let json = r#"{
            "tag_name": "v26.3.1",
            "name": "CrossOver-RS v26.3.1",
            "body": "- Faster startup\n- Auto-updater",
            "html_url": "https://github.com/KawaseDev/crossover-rs/releases/tag/v26.3.1",
            "assets": [
                {
                    "name": "CrossOver-RS-v26.3.1-macos-arm64.zip",
                    "browser_download_url": "https://github.com/KawaseDev/crossover-rs/releases/download/v26.3.1/CrossOver-RS-v26.3.1-macos-arm64.zip",
                    "size": 2100000
                }
            ]
        }"#;
        let rel = parse_github_release_json(json).unwrap();
        assert_eq!(rel.version, "26.3.1");
        assert_eq!(
            rel.asset_name.as_deref(),
            Some("CrossOver-RS-v26.3.1-macos-arm64.zip")
        );
        assert!(is_newer_version("26.3.0", &rel.version));
    }
}
