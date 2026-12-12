use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Command;

use crate::registry::InstalledSoftware;

#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BottleTemplate {
    Win11_64,
    Win10_64,
    Win8_64,
    Win7_64,
    WinVista_64,
    WinXp_64,
    Win10,
    Win8,
    Win7,
    WinVista,
    WinXp,
    Win2000,
    Win98,
}

impl BottleTemplate {
    pub const ALL_64BIT: &'static [Self] = &[
        Self::Win11_64,
        Self::Win10_64,
        Self::Win8_64,
        Self::Win7_64,
        Self::WinVista_64,
        Self::WinXp_64,
    ];

    pub const ALL_32BIT: &'static [Self] = &[
        Self::Win10,
        Self::Win8,
        Self::Win7,
        Self::WinVista,
        Self::WinXp,
        Self::Win2000,
        Self::Win98,
    ];

    pub fn available(enable_32bit: bool) -> Vec<Self> {
        let mut out = Self::ALL_64BIT.to_vec();
        if enable_32bit {
            out.extend_from_slice(Self::ALL_32BIT);
        }
        out
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Win11_64 => "win11_64",
            Self::Win10_64 => "win10_64",
            Self::Win8_64 => "win8_64",
            Self::Win7_64 => "win7_64",
            Self::WinVista_64 => "winvista_64",
            Self::WinXp_64 => "winxp_64",
            Self::Win10 => "win10",
            Self::Win8 => "win8",
            Self::Win7 => "win7",
            Self::WinVista => "winvista",
            Self::WinXp => "winxp",
            Self::Win2000 => "win2000",
            Self::Win98 => "win98",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_lowercase().as_str() {
            "win11_64" => Some(Self::Win11_64),
            "win10_64" => Some(Self::Win10_64),
            "win8_64" => Some(Self::Win8_64),
            "win7_64" => Some(Self::Win7_64),
            "winvista_64" => Some(Self::WinVista_64),
            "winxp_64" => Some(Self::WinXp_64),
            "win10" => Some(Self::Win10),
            "win8" => Some(Self::Win8),
            "win7" => Some(Self::Win7),
            "winvista" => Some(Self::WinVista),
            "winxp" => Some(Self::WinXp),
            "win2000" => Some(Self::Win2000),
            "win98" => Some(Self::Win98),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Win11_64 => "Windows 11 64-bit",
            Self::Win10_64 => "Windows 10 64-bit",
            Self::Win8_64 => "Windows 8 64-bit",
            Self::Win7_64 => "Windows 7 64-bit",
            Self::WinVista_64 => "Windows Vista 64-bit",
            Self::WinXp_64 => "Windows XP 64-bit",
            Self::Win10 => "Windows 10",
            Self::Win8 => "Windows 8",
            Self::Win7 => "Windows 7",
            Self::WinVista => "Windows Vista",
            Self::WinXp => "Windows XP",
            Self::Win2000 => "Windows 2000",
            Self::Win98 => "Windows 98",
        }
    }

    pub fn winver(self) -> &'static str {
        match self {
            Self::Win11_64 => "win11",
            Self::Win10_64 | Self::Win10 => "win10",
            Self::Win8_64 | Self::Win8 => "win8",
            Self::Win7_64 | Self::Win7 => "win7",
            Self::WinVista_64 | Self::WinVista => "vista",
            Self::WinXp_64 | Self::WinXp => "winxp",
            Self::Win2000 => "win2000",
            Self::Win98 => "win98",
        }
    }

    pub fn inf_install_section(self) -> &'static str {
        match self {
            Self::Win11_64 => "Win11Install",
            Self::Win10_64 | Self::Win10 => "Win10Install",
            Self::Win8_64 | Self::Win8 => "Win8Install",
            Self::Win7_64 | Self::Win7 => "Win7Install",
            Self::WinVista_64 | Self::WinVista => "VistaInstall",
            Self::WinXp_64 | Self::WinXp => "WinXPInstall",
            Self::Win2000 => "Win2000Install",
            Self::Win98 => "Win98Install",
        }
    }

    pub fn is_64bit(self) -> bool {
        matches!(
            self,
            Self::Win11_64
                | Self::Win10_64
                | Self::Win8_64
                | Self::Win7_64
                | Self::WinVista_64
                | Self::WinXp_64
        )
    }

    pub fn wine_arch(self) -> &'static str {
        if self.is_64bit() {
            "win64"
        } else {
            "win32"
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GraphicsBackend {
    Auto,
    D3DMetal,
    Dxmt,
    Dxvk,
    Wine,
}

impl GraphicsBackend {
    pub const ALL: &'static [Self] = &[
        Self::Auto,
        Self::D3DMetal,
        Self::Dxmt,
        Self::Dxvk,
        Self::Wine,
    ];

    pub fn env_value(self) -> &'static str {
        match self {
            Self::Auto => "",
            Self::D3DMetal => "d3dmetal",
            Self::Dxmt => "dxmt",
            Self::Dxvk => "dxvk",
            Self::Wine => "wined3d",
        }
    }

    pub fn from_env_value(val: Option<&str>) -> Self {
        match val.unwrap_or("").trim().to_lowercase().as_str() {
            "d3dmetal" => Self::D3DMetal,
            "dxmt" => Self::Dxmt,
            "dxvk" => Self::Dxvk,
            "wined3d" | "wine" => Self::Wine,
            _ => Self::Auto,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::D3DMetal => "D3DMetal",
            Self::Dxmt => "DXMT",
            Self::Dxvk => "DXVK",
            Self::Wine => "Wine",
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Auto => "Automatically use the best graphics backend",
            Self::D3DMetal => {
                "D3DMetal translation layer for D3D11 and D3D12. Part of the Game Porting Toolkit."
            }
            Self::Dxmt => "DXMT translation layer for D3D11.",
            Self::Dxvk => "DXVK graphics backend",
            Self::Wine => "Wine graphics backend",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VulkanBackend {
    MoltenVk,
    MtlVk,
}

impl VulkanBackend {
    pub const ALL: &'static [Self] = &[Self::MoltenVk, Self::MtlVk];

    pub fn env_value(self) -> &'static str {
        match self {
            Self::MoltenVk => "libMoltenVK.dylib",
            Self::MtlVk => "libvulkan.dylib",
        }
    }

    pub fn from_env_value(val: Option<&str>) -> Self {
        match val.unwrap_or("").trim() {
            "libvulkan.dylib" => Self::MtlVk,
            _ => Self::MoltenVk,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::MoltenVk => "MoltenVK",
            Self::MtlVk => "MTLVK",
        }
    }

    pub fn is_selectable_with(graphics: GraphicsBackend) -> bool {
        !matches!(graphics, GraphicsBackend::Dxvk | GraphicsBackend::D3DMetal)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BottleSettings {
    pub graphics: GraphicsBackend,
    pub vulkan: VulkanBackend,
    pub dlss: bool,
    pub fsr4_enabled: bool,
    pub metal_hud: bool,
    pub msync: bool,
    pub high_resolution: bool,
    pub preview: bool,
    pub is_default: bool,
    pub description: String,
    pub custom_engine_id: Option<String>,
    pub custom_engine_root: Option<PathBuf>,
    pub optiscaler: crate::optiscaler::OptiScalerConfig,
    pub custom_env: Vec<(String, String)>,
}

impl Default for BottleSettings {
    fn default() -> Self {
        Self {
            graphics: GraphicsBackend::Auto,
            vulkan: VulkanBackend::MoltenVk,
            dlss: false,
            fsr4_enabled: false,
            metal_hud: false,
            msync: true,
            high_resolution: false,
            preview: false,
            is_default: false,
            description: String::new(),
            custom_engine_id: None,
            custom_engine_root: None,
            optiscaler: crate::optiscaler::OptiScalerConfig::default(),
            custom_env: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherEntry {
    pub id: String,
    pub name: String,
    pub bottle_name: String,
    pub raw_path: String,
    pub shortcut_path: String,
    pub command: String,
    pub args: String,
    pub workdir: String,
    pub icon_path: Option<PathBuf>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlPanelKind {
    WineCfg,
    GameControllers,
    SimulateReboot,
    TaskManager,
    InternetSettings,
    CplApplet { cpl: String, index: u32 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPanelEntry {
    pub id: String,
    pub name: String,
    pub tooltip: String,
    pub kind: ControlPanelKind,
    pub symbol_name: String,
}

impl ControlPanelEntry {
    pub fn standard_items() -> Vec<Self> {
        vec![
            Self {
                id: "winecfg".into(),
                name: "Wine Configuration".into(),
                tooltip: "Built-in tool for configuring bottle settings".into(),
                kind: ControlPanelKind::WineCfg,
                symbol_name: "gearshape".into(),
            },
            Self {
                id: "joy.cpl".into(),
                name: "Game Controllers".into(),
                tooltip: "Configure joysticks and gamepads".into(),
                kind: ControlPanelKind::GameControllers,
                symbol_name: "gamecontroller".into(),
            },
            Self {
                id: "reboot".into(),
                name: "Simulate Reboot".into(),
                tooltip: "Simulate a system reboot in this bottle".into(),
                kind: ControlPanelKind::SimulateReboot,
                symbol_name: "restart.circle".into(),
            },
            Self {
                id: "taskmgr".into(),
                name: "Task Manager".into(),
                tooltip: "Manage the applications and processes running in this bottle".into(),
                kind: ControlPanelKind::TaskManager,
                symbol_name: "list.bullet".into(),
            },
            Self {
                id: "inetcpl.cpl".into(),
                name: "Internet Settings".into(),
                tooltip: "Configure Internet and proxy settings".into(),
                kind: ControlPanelKind::InternetSettings,
                symbol_name: "network".into(),
            },
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BottleInfo {
    pub name: String,
    pub path: PathBuf,
    pub bottle_id: String,
    pub template: BottleTemplate,
    pub wine_arch: String,
    pub version: String,
    pub timestamp: String,
    pub is_published: bool,
    pub is_32bit: bool,
    pub needs_upgrade: bool,
    pub is_running: bool,
    pub is_busy: bool,
    pub status: String,
    pub creator_appid: Option<String>,
    pub settings: BottleSettings,
    pub launchers: Vec<LauncherEntry>,
    pub control_panels: Vec<ControlPanelEntry>,
    pub installed_software: Vec<InstalledSoftware>,
}

impl BottleInfo {
    pub fn windows_version_display_name(&self) -> &'static str {
        self.template.display_name()
    }

    pub fn drive_c(&self) -> PathBuf {
        self.path.join("drive_c")
    }
}

/// Validates a bottle name matching CrossOver's `BottleNameFormatter`.
pub fn validate_bottle_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Bottle name cannot be empty.".into());
    }
    if trimmed.eq_ignore_ascii_case("default") {
        return Err("'default' is a reserved bottle name.".into());
    }
    if trimmed.starts_with('.') {
        return Err("Bottle name cannot start with a period.".into());
    }
    const FORBIDDEN: &[char] = &['\\', '/', '*', '?', ':', '|', '<', '>', '"', '\'', '{', '}'];
    if let Some(bad) = trimmed.chars().find(|c| FORBIDDEN.contains(c)) {
        return Err(format!("Bottle name cannot contain '{}'.", bad));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct HostCapabilities {
    pub is_apple_silicon: bool,
    pub macos_major: u32,
    pub rosetta_installed: bool,
}

impl HostCapabilities {
    pub fn detect() -> Self {
        let is_apple_silicon = cfg!(target_arch = "aarch64");
        let macos_major = Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().split('.').next()?.parse::<u32>().ok())
            .unwrap_or(15);
        let rosetta_installed = if is_apple_silicon {
            std::path::Path::new("/Library/Apple/usr/libexec/oah/libRosettaRuntime").exists()
                || std::path::Path::new("/usr/libexec/rosetta").exists()
        } else {
            true
        };
        Self {
            is_apple_silicon,
            macos_major,
            rosetta_installed,
        }
    }

    pub fn supports_d3dmetal(&self) -> bool {
        self.is_apple_silicon && self.macos_major >= 14
    }

    pub fn supports_dxmt(&self) -> bool {
        self.is_apple_silicon && self.macos_major >= 14
    }

    pub fn supports_vulkan_alternatives(&self) -> bool {
        self.is_apple_silicon && self.macos_major >= 15
    }

    pub fn supports_dlss_d3dmetal(&self) -> bool {
        self.is_apple_silicon && self.macos_major >= 16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bottle_name_validation() {
        assert!(validate_bottle_name("Steam").is_ok());
        assert!(validate_bottle_name("Windows 10 Gaming").is_ok());
        assert!(validate_bottle_name("").is_err());
        assert!(validate_bottle_name("default").is_err());
        assert!(validate_bottle_name("bad/name").is_err());
        assert!(validate_bottle_name("bad:name").is_err());
    }
}
