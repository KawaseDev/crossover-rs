use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

use crate::paths::UserPaths;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentItem {
    pub path: String,
    pub bottle: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPreferences {
    // Online Integration
    pub check_for_updates: bool,
    pub ask_for_ratings: bool,

    // System Integration
    pub bottle_dir: Option<PathBuf>,
    pub programs_dir: Option<PathBuf>,
    pub engine_root: Option<PathBuf>,
    pub custom_engines: Vec<crate::engine_registry::CustomEngineProfile>,
    pub optiscaler_defaults: crate::optiscaler::OptiScalerConfig,

    // Installer Assistant
    pub install_exe_files: bool,
    pub enable_32bit_bottles: bool,
    pub auto_update_crossties: bool,
    /// CrossOver's UI checkbox is "Hide entries for untested and known-not-to-work software"
    pub hide_untested_apps: bool,
    pub last_crosstie_update: Option<String>,

    // Inspector Disclosure States
    pub sidebar_actions_expanded: bool,
    pub sidebar_advanced_expanded: bool,
    pub sidebar_control_panels_expanded: bool,
    pub sidebar_details_expanded: bool,

    // Home / Recents / Logging
    pub hidden_launcher_ids: Vec<String>,
    pub recent_items: Vec<RecentItem>,
    pub recent_logging_options: Vec<String>,

    // Window geometry
    pub split_width: f64,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            check_for_updates: true,
            ask_for_ratings: true,
            bottle_dir: None,
            programs_dir: None,
            engine_root: None,
            custom_engines: Vec::new(),
            optiscaler_defaults: crate::optiscaler::OptiScalerConfig::default(),
            install_exe_files: true,
            enable_32bit_bottles: false,
            auto_update_crossties: true,
            hide_untested_apps: true,
            last_crosstie_update: None,
            sidebar_actions_expanded: true,
            sidebar_advanced_expanded: true,
            sidebar_control_panels_expanded: true,
            sidebar_details_expanded: false,
            hidden_launcher_ids: Vec::new(),
            recent_items: Vec::new(),
            recent_logging_options: Vec::new(),
            split_width: 220.0,
        }
    }
}

impl AppPreferences {
    pub fn load() -> Self {
        let path = UserPaths::prefs_file();
        if let Ok(data) = fs::read_to_string(&path) {
            if let Ok(prefs) = serde_json::from_str::<Self>(&data) {
                return prefs;
            }
        }
        // Seed initial state from existing CrossOver.plist if present (read-only)
        let mut prefs = Self::default();
        prefs.import_from_legacy_plist();
        prefs
    }

    pub fn save(&self) -> Result<()> {
        let path = UserPaths::prefs_file();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json).with_context(|| format!("writing prefs to {}", path.display()))?;
        Ok(())
    }

    fn import_from_legacy_plist(&mut self) {
        let plist_path = UserPaths::legacy_crossover_plist();
        let Ok(val) = plist::Value::from_file(&plist_path) else {
            return;
        };
        let Some(dict) = val.as_dictionary() else {
            return;
        };
        if let Some(b) = dict
            .get("BottleViewSidebarActionsExpanded")
            .and_then(|v| v.as_boolean())
        {
            self.sidebar_actions_expanded = b;
        }
        if let Some(b) = dict
            .get("BottleViewSidebarAdvancedExpanded")
            .and_then(|v| v.as_boolean())
        {
            self.sidebar_advanced_expanded = b;
        }
        if let Some(b) = dict
            .get("BottleViewSidebarControlPanelsExpanded")
            .and_then(|v| v.as_boolean())
        {
            self.sidebar_control_panels_expanded = b;
        }
        if let Some(b) = dict
            .get("BottleViewSidebarDetailsExpanded")
            .and_then(|v| v.as_boolean())
        {
            self.sidebar_details_expanded = b;
        }
        if let Some(s) = dict.get("BottleDir").and_then(|v| v.as_string()) {
            if !s.is_empty() {
                self.bottle_dir = Some(PathBuf::from(s));
            }
        }
        if let Some(s) = dict.get("ProgramsFolderPath").and_then(|v| v.as_string()) {
            if !s.is_empty() {
                self.programs_dir = Some(PathBuf::from(s));
            }
        }
        if let Some(b) = dict.get("InstallExeFiles").and_then(|v| v.as_boolean()) {
            self.install_exe_files = b;
        }
        if let Some(b) = dict.get("Enable32BitBottles").and_then(|v| v.as_boolean()) {
            self.enable_32bit_bottles = b;
        }
        if let Some(b) = dict.get("AutoUpdateCrossTies").and_then(|v| v.as_boolean()) {
            self.auto_update_crossties = b;
        }
        if let Some(b) = dict.get("ShowUntestedApps").and_then(|v| v.as_boolean()) {
            self.hide_untested_apps = !b;
        }
        if let Some(b) = dict.get("AskForRatings").and_then(|v| v.as_boolean()) {
            self.ask_for_ratings = b;
        }
        if let Some(arr) = dict.get("HiddenLauncherIDs").and_then(|v| v.as_array()) {
            self.hidden_launcher_ids = arr
                .iter()
                .filter_map(|v| v.as_string().map(ToString::to_string))
                .collect();
        }
    }

    pub fn add_recent_item(&mut self, path: String, bottle: String) {
        let item = RecentItem { path, bottle };
        self.recent_items.retain(|r| r != &item);
        self.recent_items.insert(0, item);
        self.recent_items.truncate(15);
    }

    pub fn add_recent_logging_channel(&mut self, channel: &str) {
        let trimmed = channel.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_logging_options.retain(|c| c != trimmed);
        self.recent_logging_options.insert(0, trimmed.to_string());
        self.recent_logging_options.truncate(10);
    }

    pub fn is_launcher_hidden(&self, id: &str) -> bool {
        self.hidden_launcher_ids.iter().any(|h| h == id)
    }

    pub fn toggle_launcher_hidden(&mut self, id: &str) -> bool {
        if let Some(pos) = self.hidden_launcher_ids.iter().position(|h| h == id) {
            self.hidden_launcher_ids.remove(pos);
            false
        } else {
            self.hidden_launcher_ids.push(id.to_string());
            true
        }
    }
}
