use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledSoftware {
    pub display_name: String,
    pub display_version: Option<String>,
    pub publisher: Option<String>,
    pub uninstall_string: Option<String>,
    pub quiet_uninstall_string: Option<String>,
    pub registry_key: String,
}

/// Read whether High Resolution Mode (RetinaMode) is enabled in `user.reg`.
pub fn read_retina_mode(bottle_dir: &Path) -> bool {
    let user_reg = bottle_dir.join("user.reg");
    let Ok(content) = fs::read_to_string(&user_reg) else {
        return false;
    };
    let entries = parse_reg_section(&content, "Software\\\\Wine\\\\Mac Driver");
    if let Some(val) = entries.get("RetinaMode") {
        let trimmed = val.trim();
        return matches!(
            trimmed.chars().next(),
            Some('y' | 'Y' | 't' | 'T' | '1')
        );
    }
    false
}

/// Read DPI `LogPixels` from `user.reg` (falling back to `system.reg` or 96).
pub fn read_log_pixels(bottle_dir: &Path) -> u32 {
    if let Ok(content) = fs::read_to_string(bottle_dir.join("user.reg")) {
        let entries = parse_reg_section(&content, "Control Panel\\\\Desktop");
        if let Some(raw) = entries.get("LogPixels") {
            if let Some(v) = parse_dword(raw) {
                return v;
            }
        }
    }
    if let Ok(content) = fs::read_to_string(bottle_dir.join("system.reg")) {
        let entries = parse_reg_section(
            &content,
            "System\\\\CurrentControlSet\\\\Hardware Profiles\\\\Current\\\\Software\\\\Fonts",
        );
        if let Some(raw) = entries.get("LogPixels") {
            if let Some(v) = parse_dword(raw) {
                return v;
            }
        }
    }
    96
}

/// Read `#arch=win64` or `#arch=win32` from `system.reg`.
pub fn read_wine_arch(bottle_dir: &Path) -> Option<String> {
    let content = fs::read_to_string(bottle_dir.join("system.reg")).ok()?;
    for line in content.lines().take(10) {
        if let Some(rest) = line.strip_prefix("#arch=") {
            return Some(rest.trim().to_string());
        }
    }
    None
}

/// Scan Uninstall keys in `system.reg` and `user.reg` for installed Windows software.
pub fn list_installed_software(bottle_dir: &Path) -> Vec<InstalledSoftware> {
    let mut results = Vec::new();
    let prefixes = [
        ("system.reg", "Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\"),
        (
            "system.reg",
            "Software\\\\Wow6432Node\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\",
        ),
        ("user.reg", "Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\"),
    ];

    let mut seen_names = std::collections::HashSet::new();

    for (file_name, prefix) in prefixes {
        let path = bottle_dir.join(file_name);
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        for (sec_name, map) in parse_reg_sections_with_prefix(&content, prefix) {
            // Skip direct child subkeys deeper than 1 level
            let suffix = &sec_name[prefix.len()..];
            if suffix.is_empty() || suffix.contains("\\\\") {
                continue;
            }
            if map
                .get("SystemComponent")
                .and_then(|v| parse_dword(v))
                .unwrap_or(0)
                == 1
            {
                continue;
            }
            let Some(display_name) = map.get("DisplayName").filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let uninstall_string = map.get("UninstallString").cloned().filter(|s| !s.is_empty());
            let quiet_uninstall_string = map
                .get("QuietUninstallString")
                .cloned()
                .filter(|s| !s.is_empty());
            if uninstall_string.is_none() && quiet_uninstall_string.is_none() {
                continue;
            }
            if !seen_names.insert(display_name.clone()) {
                continue;
            }
            results.push(InstalledSoftware {
                display_name: display_name.clone(),
                display_version: map.get("DisplayVersion").cloned().filter(|s| !s.is_empty()),
                publisher: map.get("Publisher").cloned().filter(|s| !s.is_empty()),
                uninstall_string,
                quiet_uninstall_string,
                registry_key: sec_name,
            });
        }
    }

    results.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
    });
    results
}

fn parse_reg_section(content: &str, target_section: &str) -> HashMap<String, String> {
    let target_lower = target_section.to_lowercase();
    let mut in_section = false;
    let mut map = HashMap::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if let Some(end) = trimmed.find(']') {
                let sec = &trimmed[1..end];
                in_section = sec.to_lowercase() == target_lower;
            } else {
                in_section = false;
            }
            continue;
        }
        if in_section {
            if let Some((k, v)) = parse_reg_kv(trimmed) {
                map.insert(k, v);
            }
        }
    }
    map
}

fn parse_reg_sections_with_prefix(
    content: &str,
    prefix: &str,
) -> Vec<(String, HashMap<String, String>)> {
    let prefix_lower = prefix.to_lowercase();
    let mut out: Vec<(String, HashMap<String, String>)> = Vec::new();
    let mut current: Option<(String, HashMap<String, String>)> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if let Some(prev) = current.take() {
                out.push(prev);
            }
            if let Some(end) = trimmed.find(']') {
                let sec = &trimmed[1..end];
                if sec.to_lowercase().starts_with(&prefix_lower) {
                    current = Some((sec.to_string(), HashMap::new()));
                }
            }
            continue;
        }
        if let Some((_, ref mut map)) = current {
            if let Some((k, v)) = parse_reg_kv(trimmed) {
                map.insert(k, v);
            }
        }
    }
    if let Some(prev) = current {
        out.push(prev);
    }
    out
}

fn parse_reg_kv(line: &str) -> Option<(String, String)> {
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
    let key = unescape_reg(&line[1..i]);
    let rest = line[i + 1..].trim();
    let val_raw = rest.strip_prefix('=')?.trim();
    let val = if val_raw.starts_with('"') && val_raw.ends_with('"') && val_raw.len() >= 2 {
        unescape_reg(&val_raw[1..val_raw.len() - 1])
    } else {
        val_raw.to_string()
    };
    Some((key, val))
}

fn unescape_reg(s: &str) -> String {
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

fn parse_dword(raw: &str) -> Option<u32> {
    let hex = raw.strip_prefix("dword:")?;
    u32::from_str_radix(hex.trim(), 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_retina_and_uninstall() {
        let reg = r#"WINE REGISTRY Version 2
#arch=win64

[Software\\Wine\\Mac Driver] 1700000000
"RetinaMode"="y"

[Control Panel\\Desktop] 1700000000
"LogPixels"=dword:000000c0
"#;
        let mac = parse_reg_section(reg, "Software\\\\Wine\\\\Mac Driver");
        assert_eq!(mac.get("RetinaMode").map(String::as_str), Some("y"));
        let desk = parse_reg_section(reg, "Control Panel\\\\Desktop");
        assert_eq!(parse_dword(desk.get("LogPixels").unwrap()), Some(192));
    }
}
