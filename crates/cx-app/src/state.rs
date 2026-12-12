use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};

use cx_catalog::{AppProfile, SoftwareCatalog};
use cx_core::{
    AppPreferences, BottleInfo, BottleTemplate, ControlPanelEntry, EnginePaths, GraphicsBackend,
    HostCapabilities, InstalledSoftware, LauncherEntry, OptiScalerConfig, ReleaseInfo, RunOptions,
    UpdateCheckResult, UserPaths, VulkanBackend,
};
use cx_engine::WineEngine;

/// Which top-level screen is displayed in the right content pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationRoute {
    Home,
    Bottle(String),
    Install,
}

/// Source chosen for installing an application in the Install Detail view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallerSourceChoice {
    AutoDownload(String),
    Steam(String),
    LocalFile(PathBuf),
    Unselected,
}

/// Target bottle chosen for an installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallTargetBottle {
    Existing(String),
    New {
        name: String,
        template: BottleTemplate,
    },
}

/// Live state for the Install View (Browse or Detail + Active Install).
#[derive(Debug, Clone)]
pub struct InstallViewState {
    pub target_bottle_hint: Option<String>,
    pub search_query: String,
    pub selected_app: Option<AppProfile>,
    pub installer_source: InstallerSourceChoice,
    pub target_bottle: Option<InstallTargetBottle>,
    pub extra_env: String,
    pub language: String,
    pub manual_added_deps: Vec<String>,
    pub manual_removed_deps: Vec<String>,
    pub create_log_file: bool,
    pub log_channels: String,
    pub log_file_path: Option<PathBuf>,
    pub description_expanded: bool,
    pub notes_expanded: bool,
    pub is_installing: bool,
    pub progress_fraction: f64,
    pub progress_step_text: String,
    pub progress_logs: Vec<String>,
    pub install_finished_message: Option<String>,
    pub install_failed_message: Option<String>,
    pub cancel_flag: Option<Arc<AtomicBool>>,
}

impl Default for InstallViewState {
    fn default() -> Self {
        Self {
            target_bottle_hint: None,
            search_query: String::new(),
            selected_app: None,
            installer_source: InstallerSourceChoice::Unselected,
            target_bottle: None,
            extra_env: String::new(),
            language: "System Default".to_string(),
            manual_added_deps: Vec::new(),
            manual_removed_deps: Vec::new(),
            create_log_file: false,
            log_channels: String::new(),
            log_file_path: None,
            description_expanded: false,
            notes_expanded: false,
            is_installing: false,
            progress_fraction: 0.0,
            progress_step_text: String::new(),
            progress_logs: Vec::new(),
            install_finished_message: None,
            install_failed_message: None,
            cancel_flag: None,
        }
    }
}

/// Messages sent from background worker threads back to the AppKit main thread.
#[derive(Debug)]
pub enum BackgroundEvent {
    CatalogLoaded(Result<SoftwareCatalog, String>),
    AppIconsLoaded(HashMap<String, PathBuf>),
    BottlesRefreshed(Vec<BottleInfo>),
    BottleStatus {
        bottle_name: String,
        busy: bool,
        status: String,
    },
    BottleControlPanelsLoaded {
        bottle_name: String,
        panels: Vec<ControlPanelEntry>,
    },
    BottleCreated(Result<BottleInfo, String>),
    BottleOperationDone {
        title: String,
        result: Result<String, String>,
        select_bottle: Option<String>,
    },
    CommandFinished {
        command: String,
        result: Result<cx_engine::ExecOutput, String>,
    },
    InstallProgress {
        fraction: f64,
        step_text: String,
        log_line: Option<String>,
    },
    InstallFinished {
        bottle_name: String,
        result: Result<String, String>,
    },
    UpdateCheckFinished {
        silent: bool,
        result: Result<UpdateCheckResult, String>,
    },
    UpdateInstalled(Result<PathBuf, String>),
    Toast {
        title: String,
        message: String,
        is_error: bool,
    },
}

/// Commands dispatched from any UI view or menu item to the central controller.
#[derive(Debug, Clone)]
pub enum UiAction {
    Navigate(NavigationRoute),
    RefreshBottles,

    // Bottle lifecycle
    ShowNewBottleSheet,
    ShowDuplicateBottleSheet(String),
    ShowRestoreArchiveSheet(Option<PathBuf>),
    ShowPublishBottleSheet(String),
    ShowUpdatePublishedSheet,
    ShowNoBottleSheet(PathBuf),
    ShowRosettaSheet,
    CreateBottle {
        name: String,
        template: BottleTemplate,
        description: String,
    },
    CreateBottleAndRun {
        name: String,
        template: BottleTemplate,
        run_path: PathBuf,
    },
    PublishBottle {
        source: String,
        publish_name: String,
    },
    UpdatePublishedBottles(Vec<String>),
    SyncBottleAssociations(String),
    InstallMissingDependencies(String),
    DropFiles {
        paths: Vec<PathBuf>,
        target_bottle: Option<String>,
    },
    AddInstallDependency(String),
    RemoveInstallDependency(String),
    RevertInstallDependencies,
    UpdateCrossTiesOnline,
    UpdateCompatDbOnline,
    SubmitRatingOnline {
        appid: String,
        rating: u8,
        notes: String,
        email: String,
        password: String,
    },
    DuplicateBottle {
        source: String,
        new_name: String,
    },
    RestoreArchive {
        archive_path: PathBuf,
        bottle_name: String,
    },
    RenameBottle {
        old_name: String,
        new_name: String,
    },
    DeleteBottle(String),
    ExportBottleArchive(String),
    OpenCDrive(String),
    OpenShell(String),
    QuitBottle(String),
    ForceQuitBottle(String),
    SimulateReboot(String),
    RepairBottle(String),
    RepairAllBottles,
    RebuildPrograms,

    // Bottle settings
    SetDefaultBottle(String),
    SetGraphicsBackend(String, GraphicsBackend),
    SetVulkanBackend(String, VulkanBackend),
    SetDlss(String, bool),
    SetMetalHud(String, bool),
    SetBottleFsr4 {
        bottle: String,
        enabled: bool,
        config: OptiScalerConfig,
    },
    ShowOptiScalerManager(String),
    DownloadOptiScaler {
        bottle: String,
        nightly: bool,
    },
    InjectOptiScaler {
        bottle: String,
        game_dir: PathBuf,
        config: OptiScalerConfig,
    },
    RemoveOptiScaler {
        bottle: String,
        game_dir: PathBuf,
    },
    ShowCustomEnginesManager,
    AddCustomEngine(PathBuf),
    RemoveCustomEngine(String),
    SetBottleEngine {
        bottle: String,
        engine_id: Option<String>,
    },
    SetMsync(String, bool),
    SetHighResolution(String, bool),
    SetPreview(String, bool),
    SetBottleDescription(String, String),
    ToggleInspectorSection(&'static str, bool),

    // Launchers & control panels
    SelectBottleLauncher {
        bottle: String,
        launcher_id: Option<String>,
    },
    LaunchEntry {
        bottle: String,
        entry: LauncherEntry,
    },
    LaunchControlPanel {
        bottle: String,
        panel: ControlPanelEntry,
    },
    ToggleLauncherHidden(String),
    ToggleAppLauncher {
        bottle: String,
        entry: LauncherEntry,
        enabled: bool,
    },
    ToggleAppInDock {
        bottle: String,
        entry: LauncherEntry,
        enabled: bool,
    },
    RevealAppLauncher {
        bottle: String,
        entry: LauncherEntry,
    },
    UninstallSoftware {
        bottle: String,
        software: InstalledSoftware,
    },

    // Run Command
    ShowRunCommand {
        bottle: Option<String>,
        launcher: Option<LauncherEntry>,
    },
    ExecuteRunCommand(RunOptions),
    SaveCommandAsLauncher {
        bottle: String,
        name: String,
        command: String,
        args: String,
    },

    // Install & Catalog
    InstallIntoBottle(String),
    OpenExternalFile(PathBuf),
    OpenFileDialog,
    SelectCatalogApp(AppProfile),
    SelectUnlistedApp,
    BackToCatalogBrowse,
    UpdateCatalogSearch(String),
    SetInstallerSource(InstallerSourceChoice),
    SetInstallTargetBottle(InstallTargetBottle),
    ShowSelectBottleSheet,
    ShowInstallOptionsSheet,
    UpdateInstallOptions {
        extra_env: String,
        language: String,
        create_log_file: bool,
        log_channels: String,
        log_file_path: Option<PathBuf>,
    },
    ToggleInstallDescriptionExpanded,
    ToggleInstallNotesExpanded,
    StartInstallation,
    CancelInstallation,

    // Preferences & Misc
    ShowPreferences,
    SavePreferences(AppPreferences),
    ClearInstallerCache,
    OpenInstallerCacheInFinder,
    ShowSubmitRating(String),
    CheckForUpdates {
        silent: bool,
    },
    InstallUpdate(ReleaseInfo),
    ShowAbout,
    ShowLicense,
    OpenUrl(String),
    FocusSearch,
}

/// Central mutable state shared across all AppKit views on the main thread.
pub struct AppState {
    pub prefs: AppPreferences,
    pub host: HostCapabilities,
    pub engine_paths: Option<EnginePaths>,
    pub user_paths: UserPaths,
    pub route: NavigationRoute,
    pub bottles: Vec<BottleInfo>,
    pub missing_deps_by_bottle: HashMap<String, Vec<AppProfile>>,
    pub selected_launcher_id: Option<String>,
    pub catalog: Option<SoftwareCatalog>,
    pub catalog_loading: bool,
    pub app_icons: HashMap<String, PathBuf>,
    pub install_state: InstallViewState,
    pub bg_tx: mpsc::Sender<BackgroundEvent>,
    pub bg_rx: mpsc::Receiver<BackgroundEvent>,
}

impl AppState {
    pub fn new() -> Self {
        let prefs = AppPreferences::load();
        let host = HostCapabilities::detect();
        let engine_paths = EnginePaths::discover(prefs.engine_root.as_deref());
        let user_paths = UserPaths::from_prefs(&prefs);
        let (bg_tx, bg_rx) = mpsc::channel();

        Self {
            prefs,
            host,
            engine_paths,
            user_paths,
            route: NavigationRoute::Home,
            bottles: Vec::new(),
            missing_deps_by_bottle: HashMap::new(),
            selected_launcher_id: None,
            catalog: None,
            catalog_loading: true,
            app_icons: HashMap::new(),
            install_state: InstallViewState::default(),
            bg_tx,
            bg_rx,
        }
    }

    pub fn make_engine(&self) -> Option<WineEngine> {
        self.engine_paths
            .clone()
            .map(|ep| WineEngine::new(ep, self.user_paths.clone()))
    }

    pub fn selected_bottle(&self) -> Option<&BottleInfo> {
        match &self.route {
            NavigationRoute::Bottle(name) => self.bottles.iter().find(|b| &b.name == name),
            _ => None,
        }
    }

    pub fn bottle_by_name(&self, name: &str) -> Option<&BottleInfo> {
        self.bottles.iter().find(|b| b.name == name)
    }

    pub fn default_or_first_bottle(&self) -> Option<&BottleInfo> {
        self.bottles
            .iter()
            .find(|b| b.settings.is_default)
            .or_else(|| self.bottles.first())
    }

    pub fn has_32bit_bottle(&self) -> bool {
        self.bottles.iter().any(|b| b.is_32bit)
    }

    pub fn all_home_launchers(&self) -> Vec<LauncherEntry> {
        let mut out = Vec::new();
        for b in &self.bottles {
            for l in &b.launchers {
                if !self.prefs.is_launcher_hidden(&l.id) {
                    out.push(l.clone());
                }
            }
        }
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        out
    }

    pub fn app_icon_path(&self, appid: &str) -> Option<&PathBuf> {
        self.app_icons.get(appid)
    }

    pub fn running_bottles(&self) -> Vec<&BottleInfo> {
        self.bottles.iter().filter(|b| b.is_running).collect()
    }
}

pub type SharedState = Rc<RefCell<AppState>>;
pub type ActionDispatcher = Rc<dyn Fn(UiAction)>;
