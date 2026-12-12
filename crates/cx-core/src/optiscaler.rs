use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub const OPTISCALER_REPO: &str = "optiscaler/OptiScaler";

/// MacBook-friendly and PC Virtual-Key presets for OptiScaler's `[Menu] ShortcutKey`.
pub const MENU_HOTKEY_PRESETS: &[(i32, &str)] = &[
    (0xDD, "]  (Right Bracket — Recommended on MacBook)"),
    (0xDC, "\\  (Backslash — Single Tap)"),
    (0x24, "Home  (Fn + ← on MacBook)"),
    (0x79, "F10  (Fn + F10 on MacBook)"),
    (0x7A, "F11  (Fn + F11 on MacBook)"),
    (0x2D, "Insert  (External PC Keyboard)"),
];

pub fn menu_hotkey_name(vk: i32) -> &'static str {
    match vk {
        0xDD => "]",
        0xDC => "\\",
        0x24 => "Home (Fn + ←)",
        0x79 => "F10",
        0x7A => "F11",
        0x2D => "Insert",
        _ => "Custom Key",
    }
}

/// Proxy DLL name used to load OptiScaler into a Windows game directory.
/// On macOS CrossOver with D3DMetal, `version.dll` or `winmm.dll` avoids colliding
/// with D3DMetal's own `dxgi.dll`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyDllName {
    Version,
    Dxgi,
    Winmm,
    Dbghelp,
    D3d12,
    Nvngx,
}

impl ProxyDllName {
    pub const ALL: &'static [Self] = &[
        Self::Version,
        Self::Dxgi,
        Self::Winmm,
        Self::Dbghelp,
        Self::D3d12,
        Self::Nvngx,
    ];

    pub fn filename(self) -> &'static str {
        match self {
            Self::Version => "version.dll",
            Self::Dxgi => "dxgi.dll",
            Self::Winmm => "winmm.dll",
            Self::Dbghelp => "dbghelp.dll",
            Self::D3d12 => "d3d12.dll",
            Self::Nvngx => "nvngx.dll",
        }
    }

    pub fn override_stem(self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::Dxgi => "dxgi",
            Self::Winmm => "winmm",
            Self::Dbghelp => "dbghelp",
            Self::D3d12 => "d3d12",
            Self::Nvngx => "nvngx",
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Self::Version => "version.dll (Recommended for D3DMetal)",
            Self::Dxgi => "dxgi.dll (Standard Windows / DXVK / DXMT)",
            Self::Winmm => "winmm.dll (Alternative proxy)",
            Self::Dbghelp => "dbghelp.dll (Alternative proxy)",
            Self::D3d12 => "d3d12.dll (Direct DX12 hook)",
            Self::Nvngx => "nvngx.dll (DLSS-only hook)",
        }
    }

    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dxgi" | "dxgi.dll" => Self::Dxgi,
            "winmm" | "winmm.dll" => Self::Winmm,
            "dbghelp" | "dbghelp.dll" => Self::Dbghelp,
            "d3d12" | "d3d12.dll" => Self::D3d12,
            "nvngx" | "nvngx.dll" => Self::Nvngx,
            _ => Self::Version,
        }
    }
}

/// Target upscaler backend inside OptiScaler (`OptiScaler.ini` `[Upscalers]` + `[FSR]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fsr4Mode {
    Fsr41Int8,
    Fsr41Native,
    Fsr31,
    XeSS,
    Dlss,
    Auto,
}

impl Fsr4Mode {
    pub const ALL: &'static [Self] = &[
        Self::Fsr41Int8,
        Self::Fsr41Native,
        Self::Fsr31,
        Self::XeSS,
        Self::Dlss,
        Self::Auto,
    ];

    pub fn display_label(self) -> &'static str {
        match self {
            Self::Fsr41Int8 => "FSR 4.1 (INT8 — Any GPU)",
            Self::Fsr41Native => "FSR 4.1 (Native FP8)",
            Self::Fsr31 => "FSR 3.1 (Standard)",
            Self::XeSS => "Intel XeSS",
            Self::Dlss => "DLSS / MetalFX Bridge",
            Self::Auto => "Auto",
        }
    }

    pub fn dx12_upscaler_code(self) -> &'static str {
        match self {
            Self::Fsr41Int8 | Self::Fsr41Native | Self::Fsr31 => "fsr31",
            Self::XeSS => "xess",
            Self::Dlss => "dlss",
            Self::Auto => "auto",
        }
    }

    pub fn dx11_upscaler_code(self) -> &'static str {
        match self {
            Self::Fsr41Int8 | Self::Fsr41Native | Self::Fsr31 => "fsr31_12",
            Self::XeSS => "xess_12",
            Self::Dlss => "dlss",
            Self::Auto => "auto",
        }
    }

    pub fn force_int8(self) -> bool {
        matches!(self, Self::Fsr41Int8)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Fsr41Int8 => "fsr41_int8",
            Self::Fsr41Native => "fsr41_native",
            Self::Fsr31 => "fsr31",
            Self::XeSS => "xess",
            Self::Dlss => "dlss",
            Self::Auto => "auto",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "fsr41_native" => Self::Fsr41Native,
            "fsr31" => Self::Fsr31,
            "xess" => Self::XeSS,
            "dlss" => Self::Dlss,
            "auto" => Self::Auto,
            _ => Self::Fsr41Int8,
        }
    }
}

/// Frame generation mode in OptiScaler (`[FrameGen] FGType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameGenMode {
    Disabled,
    OptiFg,
    Nukems,
}

impl FrameGenMode {
    pub const ALL: &'static [Self] = &[Self::Disabled, Self::OptiFg, Self::Nukems];

    pub fn display_label(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::OptiFg => "OptiFG (FSR Frame Gen)",
            Self::Nukems => "Nukem9 (DLSSG-to-FSR3)",
        }
    }

    pub fn ini_value(self) -> &'static str {
        match self {
            Self::Disabled => "nofg",
            Self::OptiFg => "optifg",
            Self::Nukems => "nukems",
        }
    }

    pub fn from_ini(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "optifg" => Self::OptiFg,
            "nukems" => Self::Nukems,
            _ => Self::Disabled,
        }
    }
}

/// Complete OptiScaler + FSR 4.1 configuration written to `OptiScaler.ini` and bottle env.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct OptiScalerConfig {
    pub enabled: bool,
    pub proxy_dll: ProxyDllName,
    pub fsr4_mode: Fsr4Mode,
    /// FSR 4 model preset (`0..=5`).
    pub fsr4_preset: u8,
    /// Show the in-game ImGui configuration overlay (`Insert` key by default).
    pub enable_overlay: bool,
    /// Virtual-Key code for the overlay toggle (`0x2D` = Insert, `0x24` = Home, `0x7A` = F11).
    pub shortcut_vk: i32,
    pub frame_gen: FrameGenMode,
    /// Spoof DXGI/Streamline GPU checks so games unlock DLSS/FSR menus on any GPU.
    pub spoof_dxgi: bool,
    /// Export `PROTON_FSR4_UPGRADE=1`, `FSR4_UPGRADE=1`, `PROTON_FSR4_RDNA3_UPGRADE=1`.
    pub enable_fsr4_upgrade_env: bool,
    pub fsr4_watermark: bool,
    /// Optional path to a user-supplied `amdxcffx64.dll` or `amd_fidelityfx_upscaler_dx12.dll`.
    pub custom_fsr4_dll: Option<PathBuf>,
}

impl Default for OptiScalerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            proxy_dll: ProxyDllName::Version,
            fsr4_mode: Fsr4Mode::Fsr41Int8,
            fsr4_preset: 0,
            enable_overlay: true,
            shortcut_vk: 0xDD, // VK_OEM_6 (`]` — single tap on MacBook keyboards)
            frame_gen: FrameGenMode::Disabled,
            spoof_dxgi: true,
            enable_fsr4_upgrade_env: true,
            fsr4_watermark: false,
            custom_fsr4_dll: None,
        }
    }
}

impl OptiScalerConfig {
    /// Generate a valid `OptiScaler.ini` matching `optiscaler/OptiScaler` v0.9.5+ (`OptiScaler.ini`).
    pub fn render_ini(&self) -> String {
        let preset = self.fsr4_preset.min(5);
        let fsr4_update = match self.fsr4_mode {
            Fsr4Mode::Fsr41Int8 | Fsr4Mode::Fsr41Native => "true",
            _ => "false",
        };
        let force_int8 = if self.fsr4_mode.force_int8() { "1" } else { "0" };
        let (fg_enabled, fg_input, fg_output) = match self.frame_gen {
            FrameGenMode::Disabled => ("false", "nofg", "nofg"),
            FrameGenMode::OptiFg => ("true", "upscaler", "fsrfg"),
            FrameGenMode::Nukems => ("true", "nukems", "nukems"),
        };
        let overlay = if self.enable_overlay { "true" } else { "false" };
        let spoof = if self.spoof_dxgi { "true" } else { "false" };
        let watermark = if self.fsr4_watermark { "true" } else { "false" };

        format!(
            "; Generated by CrossOver-RS (OptiScaler v0.9.5 + FSR 4.1)\n\
[Upscalers]\n\
Dx12Upscaler={}\n\
Dx11Upscaler={}\n\
VulkanUpscaler={}\n\
\n\
[FSR]\n\
UpscalerIndex=0\n\
Fsr4Update={}\n\
Fsr4ForceEnableInt8={}\n\
Fsr4Preset={}\n\
Fsr4EnableWatermark={}\n\
\n\
[FrameGen]\n\
Enabled={}\n\
FGInput={}\n\
FGOutput={}\n\
\n\
[Menu]\n\
OverlayMenu={}\n\
ShortcutKey=0x{:02X}\n\
\n\
[Spoofing]\n\
Dxgi={}\n\
StreamlineSpoofing={}\n\
\n\
[Inputs]\n\
EnableDlssInputs=true\n\
EnableXeSSInputs=true\n\
EnableFsr2Inputs=true\n\
EnableFsr3Inputs=true\n\
EnableFfxInputs=true\n\
UseFfxInputs=true\n\
\n\
[Log]\n\
LogToFile=true\n\
LogLevel=2\n",
            self.fsr4_mode.dx12_upscaler_code(),
            self.fsr4_mode.dx11_upscaler_code(),
            self.fsr4_mode.dx12_upscaler_code(),
            fsr4_update,
            force_int8,
            preset,
            watermark,
            fg_enabled,
            fg_input,
            fg_output,
            overlay,
            self.shortcut_vk,
            spoof,
            spoof,
        )
    }

    /// Returns the Wine DLL override clause for the chosen proxy DLL (e.g. `"version=n,b"`).
    pub fn dll_override_clause(&self) -> String {
        format!("{}=n,b", self.proxy_dll.override_stem())
    }
}

/// Release metadata fetched from `optiscaler/OptiScaler` on GitHub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptiScalerRelease {
    pub tag_name: String,
    pub name: String,
    pub html_url: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
}

#[derive(Deserialize)]
struct GhOptiRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<GhOptiAsset>,
}

#[derive(Deserialize)]
struct GhOptiAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Query GitHub for the latest official `optiscaler/OptiScaler` stable or nightly release.
pub fn fetch_latest_optiscaler_release(nightly: bool) -> Result<OptiScalerRelease> {
    let url = if nightly {
        format!(
            "https://api.github.com/repos/{}/releases/tags/nightly",
            OPTISCALER_REPO
        )
    } else {
        format!(
            "https://api.github.com/repos/{}/releases/latest",
            OPTISCALER_REPO
        )
    };

    let output = Command::new("/usr/bin/curl")
        .args([
            "-fsSL",
            "--max-time",
            "15",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: CrossOver-RS/{}", crate::CURRENT_VERSION),
            &url,
        ])
        .stdin(Stdio::null())
        .output()
        .context("fetching OptiScaler release metadata from GitHub")?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "Failed to query OptiScaler releases ({}): {}",
            url,
            err.trim()
        ));
    }

    let body = String::from_utf8(output.stdout).context("OptiScaler GitHub response not UTF-8")?;
    parse_optiscaler_release_json(&body)
}

pub fn parse_optiscaler_release_json(json_str: &str) -> Result<OptiScalerRelease> {
    let gh: GhOptiRelease =
        serde_json::from_str(json_str).context("parsing OptiScaler release JSON")?;
    let asset = gh
        .assets
        .iter()
        .find(|a| {
            let l = a.name.to_ascii_lowercase();
            (l.ends_with(".7z") || l.ends_with(".zip")) && l.contains("opti")
        })
        .or_else(|| {
            gh.assets.iter().find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(".7z") || l.ends_with(".zip")
            })
        })
        .ok_or_else(|| {
            if gh.tag_name.eq_ignore_ascii_case("nightly") {
                anyhow!(
                    "The optiscaler/OptiScaler 'nightly' release currently has no downloadable archive attached on GitHub — use Download Stable instead."
                )
            } else {
                anyhow!(
                    "No .7z/.zip archive found in OptiScaler release {}",
                    gh.tag_name
                )
            }
        })?;

    Ok(OptiScalerRelease {
        tag_name: gh.tag_name.clone(),
        name: gh.name.filter(|s| !s.trim().is_empty()).unwrap_or(gh.tag_name),
        html_url: gh.html_url,
        asset_name: asset.name.clone(),
        asset_url: asset.browser_download_url.clone(),
        asset_size: asset.size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_fsr41_int8_optiscaler_ini() {
        let cfg = OptiScalerConfig {
            enabled: true,
            proxy_dll: ProxyDllName::Version,
            fsr4_mode: Fsr4Mode::Fsr41Int8,
            fsr4_preset: 2,
            enable_overlay: true,
            shortcut_vk: 0x2D,
            frame_gen: FrameGenMode::OptiFg,
            spoof_dxgi: true,
            enable_fsr4_upgrade_env: true,
            fsr4_watermark: false,
            custom_fsr4_dll: None,
        };
        let ini = cfg.render_ini();
        assert!(ini.contains("Dx12Upscaler=fsr31"));
        assert!(ini.contains("Fsr4Update=true"));
        assert!(ini.contains("Fsr4ForceEnableInt8=1"));
        assert!(ini.contains("Fsr4Preset=2"));
        assert!(ini.contains("Enabled=true"));
        assert!(ini.contains("FGOutput=fsrfg"));
        assert!(ini.contains("OverlayMenu=true"));
        assert!(ini.contains("ShortcutKey=0x2D"));
        assert!(ini.contains("Dxgi=true"));
        assert_eq!(cfg.dll_override_clause(), "version=n,b");
    }

    #[test]
    fn parses_optiscaler_github_release() {
        let json = r#"{
            "tag_name": "v0.9.5",
            "name": "OptiScaler v0.9.5",
            "html_url": "https://github.com/optiscaler/OptiScaler/releases/tag/v0.9.5",
            "assets": [
                {
                    "name": "Optiscaler_0.9.5-final.20261116.7z",
                    "browser_download_url": "https://github.com/optiscaler/OptiScaler/releases/download/v0.9.5/Optiscaler_0.9.5-final.20261116.7z",
                    "size": 70418897
                }
            ]
        }"#;
        let rel = parse_optiscaler_release_json(json).unwrap();
        assert_eq!(rel.tag_name, "v0.9.5");
        assert!(rel.asset_name.ends_with(".7z"));
    }
}
