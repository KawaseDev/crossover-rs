use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Exact 11 diagnostic Wine logging presets from CrossOver's `LoggingOptionsView`.
#[derive(Debug, Clone, Copy)]
pub struct LoggingPreset {
    pub name: &'static str,
    pub channels: &'static str,
    pub extra_env: &'static [(&'static str, &'static str)],
}

pub const LOGGING_PRESETS: &[LoggingPreset] = &[
    LoggingPreset {
        name: "Install (very verbose)",
        channels: "+relay,+msi,+setupapi",
        extra_env: &[],
    },
    LoggingPreset {
        name: "Relay (very verbose)",
        channels: "+relay",
        extra_env: &[],
    },
    LoggingPreset {
        name: "File Access",
        channels: "+file,+ntdll",
        extra_env: &[],
    },
    LoggingPreset {
        name: "Fonts",
        channels: "+font",
        extra_env: &[],
    },
    LoggingPreset {
        name: "Game Controllers",
        channels: "+dinput,+joystick,+winmm,+xinput",
        extra_env: &[],
    },
    LoggingPreset {
        name: "Game Graphics",
        channels: "+d3d",
        extra_env: &[
            ("VKD3D_DEBUG", "trace"),
            ("VKD3D_SHADER_DEBUG", "trace"),
            ("MVK_CONFIG_LOG_LEVEL", "4"),
        ],
    },
    LoggingPreset {
        name: "Keyboard Input",
        channels: "+key,+keyboard",
        extra_env: &[],
    },
    LoggingPreset {
        name: "Mouse Input",
        channels: "+cursor",
        extra_env: &[],
    },
    LoggingPreset {
        name: "Network Connections",
        channels: "+iphlpapi,+winhttp,+wininet,+winsock",
        extra_env: &[],
    },
    LoggingPreset {
        name: "Printing",
        channels: "+print,+psdrv,+winspool,+localspl",
        extra_env: &[],
    },
    LoggingPreset {
        name: "Sound (verbose)",
        channels: "+mmdevapi,+driver,+msacm,+midi,+dsound,+dsound3d,+xaudio2,+xapofx,+dmusic,+mci,+pulse,+oss,+alsa,+coreaudio",
        extra_env: &[],
    },
    LoggingPreset {
        name: "Window Behavior",
        channels: "+event,+win,+x11drv,+macdrv",
        extra_env: &[],
    },
];

pub const ENV_PRESETS: &[(&str, &str)] = &[
    ("Metal Performance HUD", "MTL_HUD_ENABLED=1"),
    ("Don't advertise AVX capabilities", "ROSETTA_ADVERTISE_AVX=0"),
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunOptions {
    pub bottle: String,
    pub command: String,
    pub extra_args: Vec<String>,
    pub workdir: Option<String>,
    pub env_vars: Vec<(String, String)>,
    pub create_log_file: bool,
    pub log_channels: String,
    pub log_file_path: Option<PathBuf>,
    pub use_start: bool,
    pub new_console: bool,
}

/// Parse space-separated `KEY=VALUE` pairs (supporting quoted values like `FOO="a b"`).
pub fn parse_env_string(input: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut token = String::new();
        let mut in_quote: Option<char> = None;
        while let Some(ch) = chars.next() {
            if let Some(q) = in_quote {
                if ch == q {
                    in_quote = None;
                } else {
                    token.push(ch);
                }
            } else if ch == '"' || ch == '\'' {
                in_quote = Some(ch);
            } else if ch.is_whitespace() {
                break;
            } else {
                token.push(ch);
            }
        }
        if let Some((k, v)) = token.split_once('=') {
            let k = k.trim();
            if !k.is_empty() {
                out.push((k.to_string(), v.to_string()));
            }
        }
    }
    out
}

/// Format a default `.cxlog` filename under `~/Library/Logs/`.
pub fn default_log_path(logs_dir: &std::path::Path, bottle: &str) -> PathBuf {
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let safe: String = bottle
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    logs_dir.join(format!("CrossOver-{}-{}.cxlog", safe, ts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_env_pairs() {
        let pairs = parse_env_string(r#"MTL_HUD_ENABLED=1 ROSETTA_ADVERTISE_AVX=0 FOO="bar baz""#);
        assert_eq!(
            pairs,
            vec![
                ("MTL_HUD_ENABLED".into(), "1".into()),
                ("ROSETTA_ADVERTISE_AVX".into(), "0".into()),
                ("FOO".into(), "bar baz".into()),
            ]
        );
    }
}
