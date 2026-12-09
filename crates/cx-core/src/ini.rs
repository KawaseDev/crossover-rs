use anyhow::{Context, Result};
use std::fs;
use std::path::Path;

/// Lossless CrossOver INI parser & writer for `cxbottle.conf`, `cxmenu.conf`, `CrossOver.conf`.
/// Preserves section ordering, `;;` comments, and quoted `"Key" = "Value"` formatting.
#[derive(Debug, Clone, Default)]
pub struct CxIni {
    lines: Vec<IniLine>,
}

#[derive(Debug, Clone)]
enum IniLine {
    Raw(String),
    Section {
        name: String,
        raw: String,
    },
    KeyValue {
        section: String,
        key: String,
        value: String,
        quoted: bool,
    },
}

impl CxIni {
    pub fn load(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("reading INI file {}", path.display()))?;
        Ok(Self::parse(&content))
    }

    pub fn parse(content: &str) -> Self {
        let mut lines = Vec::new();
        let mut current_section = String::new();

        for raw_line in content.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
                lines.push(IniLine::Raw(raw_line.to_string()));
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let sec = trimmed[1..trimmed.len() - 1].to_string();
                current_section = sec.clone();
                lines.push(IniLine::Section {
                    name: sec,
                    raw: raw_line.to_string(),
                });
                continue;
            }
            if let Some((k_raw, v_raw)) = split_kv(trimmed) {
                let quoted = k_raw.starts_with('"') && k_raw.ends_with('"');
                let key = unquote(k_raw);
                let value = unquote(v_raw);
                lines.push(IniLine::KeyValue {
                    section: current_section.clone(),
                    key,
                    value,
                    quoted,
                });
            } else {
                lines.push(IniLine::Raw(raw_line.to_string()));
            }
        }

        Self { lines }
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        for line in &self.lines {
            if let IniLine::KeyValue {
                section: s,
                key: k,
                value,
                ..
            } = line
            {
                if s == section && k == key {
                    return Some(value.as_str());
                }
            }
        }
        None
    }

    pub fn section_entries(&self, section: &str) -> Vec<(String, String)> {
        self.lines
            .iter()
            .filter_map(|line| match line {
                IniLine::KeyValue {
                    section: s,
                    key,
                    value,
                    ..
                } if s == section => Some((key.clone(), value.clone())),
                _ => None,
            })
            .collect()
    }

    pub fn sections(&self) -> Vec<String> {
        self.lines
            .iter()
            .filter_map(|line| match line {
                IniLine::Section { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        // Update existing entry if present
        for line in &mut self.lines {
            if let IniLine::KeyValue {
                section: s,
                key: k,
                value: v,
                ..
            } = line
            {
                if s == section && k == key {
                    *v = value.to_string();
                    return;
                }
            }
        }

        // Find end of target section
        let mut section_start: Option<usize> = None;
        let mut insert_at: Option<usize> = None;
        for (idx, line) in self.lines.iter().enumerate() {
            if let IniLine::Section { name, .. } = line {
                if name == section {
                    section_start = Some(idx);
                    insert_at = Some(idx + 1);
                } else if section_start.is_some() {
                    break;
                }
            } else if section_start.is_some() {
                if matches!(line, IniLine::KeyValue { .. }) {
                    insert_at = Some(idx + 1);
                }
            }
        }

        let new_entry = IniLine::KeyValue {
            section: section.to_string(),
            key: key.to_string(),
            value: value.to_string(),
            quoted: true,
        };

        if let Some(pos) = insert_at {
            self.lines.insert(pos, new_entry);
        } else {
            if !self.lines.is_empty() {
                self.lines.push(IniLine::Raw(String::new()));
            }
            self.lines.push(IniLine::Section {
                name: section.to_string(),
                raw: format!("[{}]", section),
            });
            self.lines.push(new_entry);
        }
    }

    pub fn remove(&mut self, section: &str, key: &str) -> bool {
        let before = self.lines.len();
        self.lines.retain(|line| {
            !matches!(
                line,
                IniLine::KeyValue { section: s, key: k, .. }
                if s == section && k == key
            )
        });
        self.lines.len() != before
    }

    pub fn remove_section(&mut self, section: &str) {
        let mut in_target = false;
        self.lines.retain(|line| match line {
            IniLine::Section { name, .. } => {
                in_target = name == section;
                !in_target
            }
            IniLine::KeyValue { section: s, .. } => s != section,
            IniLine::Raw(_) => !in_target,
        });
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            match line {
                IniLine::Raw(r) => {
                    out.push_str(r);
                    out.push('\n');
                }
                IniLine::Section { raw, .. } => {
                    out.push_str(raw);
                    out.push('\n');
                }
                IniLine::KeyValue {
                    key, value, quoted, ..
                } => {
                    if *quoted {
                        out.push_str(&format!(
                            "\"{}\" = \"{}\"\n",
                            escape_ini(key),
                            escape_ini(value)
                        ));
                    } else {
                        out.push_str(&format!("{} = {}\n", key, value));
                    }
                }
            }
        }
        out
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, self.serialize())
            .with_context(|| format!("writing INI file {}", path.display()))
    }
}

fn split_kv(line: &str) -> Option<(&str, &str)> {
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == '=' && !in_quotes {
            return Some((line[..i].trim(), line[i + 1..].trim()));
        }
    }
    None
}

fn unquote(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(next) = chars.next() {
                    match next {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                } else {
                    out.push('\\');
                }
            } else {
                out.push(c);
            }
        }
        out
    } else {
        trimmed.to_string()
    }
}

fn escape_ini(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_cxbottle_conf() {
        let src = r#";; CrossOver bottle configuration
[Bottle]
"BottleID" = "abc-123"
"Template" = "win10_64"

[EnvironmentVariables]
"WINEMSYNC" = "1"
"#;
        let mut ini = CxIni::parse(src);
        assert_eq!(ini.get("Bottle", "Template"), Some("win10_64"));
        assert_eq!(ini.get("EnvironmentVariables", "WINEMSYNC"), Some("1"));
        ini.set("EnvironmentVariables", "CX_GRAPHICS_BACKEND", "d3dmetal");
        ini.set("EnvironmentVariables", "WINEMSYNC", "0");
        let serialized = ini.serialize();
        let reparsed = CxIni::parse(&serialized);
        assert_eq!(
            reparsed.get("EnvironmentVariables", "CX_GRAPHICS_BACKEND"),
            Some("d3dmetal")
        );
        assert_eq!(reparsed.get("EnvironmentVariables", "WINEMSYNC"), Some("0"));
        assert!(serialized.contains(";; CrossOver bottle configuration"));
    }
}
