#![allow(dead_code)]

mod bottle_view;
mod home_view;
mod install_view;
mod menu_bar;
mod sheets;
mod sheets_extra;
mod sidebar;
mod state;
mod theme;
mod window;
mod widgets;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationTerminateReply,
    NSBitmapImageFileType, NSMenu, NSMenuItem,
};
use objc2_foundation::{
    NSArray, NSDictionary, NSNotification, NSObject, NSObjectProtocol, NSString, NSTimer,
};

use cx_catalog::{
    clear_installer_cache, execute_install, fetch_icons_for_appids, load_or_fetch_icon_index,
    resolve_cached_icons, submit_rating, taste_c4p, update_compatdb, update_crossties, AppDetector,
    CdDetector, CrossTieTrust, IconEntry, InstallRequest, InstallerSource, SoftwareCatalog,
    TargetBottleChoice,
};
use cx_core::{parse_env_string, RunOptions, UserPaths};

use crate::menu_bar::{MenuAction, MenuBar};
use crate::sheets::{
    pick_open_file, pick_save_file, show_alert, show_confirm_alert, show_shutdown_dialog,
    BottleDialogMode, SheetManager, ShutdownChoice,
};
use crate::sheets_extra::show_untrusted_crosstie_alert;
use crate::state::{
    ActionDispatcher, AppState, BackgroundEvent, InstallTargetBottle, InstallerSourceChoice,
    NavigationRoute, SharedState, UiAction,
};
use crate::theme::{load_crossover_icon, ns_str};
use crate::widgets::{CxActionTarget, RetainBag};
use crate::window::MainWindow;

struct AppController {
    mtm: MainThreadMarker,
    state: SharedState,
    main_window: MainWindow,
    menu_bar: RefCell<Option<MenuBar>>,
    sheets: SheetManager,
    dispatch: RefCell<Option<ActionDispatcher>>,
    pending_actions: RefCell<VecDeque<UiAction>>,
    draining: Cell<bool>,
    timer_target: RefCell<Option<Retained<CxActionTarget>>>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    dock_bag: RetainBag,
    screenshot_out_dir: RefCell<Option<PathBuf>>,
    screenshot_ticks: Cell<u32>,
}

impl AppController {
    fn new(mtm: MainThreadMarker) -> Rc<Self> {
        let app_state = AppState::new();
        let split_w = app_state.prefs.split_width;
        let engine_paths = app_state.engine_paths.clone();
        let state: SharedState = Rc::new(RefCell::new(app_state));
        let main_window = MainWindow::new(mtm, engine_paths.as_ref(), split_w);

        let controller = Rc::new(Self {
            mtm,
            state,
            main_window,
            menu_bar: RefCell::new(None),
            sheets: SheetManager::new(),
            dispatch: RefCell::new(None),
            pending_actions: RefCell::new(VecDeque::new()),
            draining: Cell::new(false),
            timer_target: RefCell::new(None),
            timer: RefCell::new(None),
            dock_bag: RetainBag::new(),
            screenshot_out_dir: RefCell::new(None),
            screenshot_ticks: Cell::new(0),
        });

        // Build self-referencing action dispatcher
        let weak_ctrl = Rc::downgrade(&controller);
        let dispatcher: ActionDispatcher = Rc::new(move |action: UiAction| {
            if let Some(ctrl) = weak_ctrl.upgrade() {
                ctrl.enqueue_action(action);
            }
        });
        *controller.dispatch.borrow_mut() = Some(dispatcher);

        // Install 7-menu CrossOver menu bar
        let weak_menu = Rc::downgrade(&controller);
        let menu_bar = MenuBar::install(
            mtm,
            Rc::new(move |ma: MenuAction| {
                if let Some(ctrl) = weak_menu.upgrade() {
                    ctrl.handle_menu_action(ma);
                }
            }),
        );
        *controller.menu_bar.borrow_mut() = Some(menu_bar);

        controller
    }

    fn dispatcher(&self) -> ActionDispatcher {
        self.dispatch
            .borrow()
            .as_ref()
            .expect("dispatcher initialized")
            .clone()
    }

    fn start(&self, cli_files: Vec<PathBuf>) {
        // Only override applicationIconImage when running unbundled (e.g. `cargo run`);
        // inside a `.app` bundle, letting macOS use CFBundleIconName/Assets.car preserves
        // macOS Liquid Glass / Tinted Dock icon appearance.
        let is_bundled = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent()?.parent()?.parent()?.extension().map(|e| e == "app"))
            .unwrap_or(false);
        if !is_bundled {
            let app = NSApplication::sharedApplication(self.mtm);
            if let Some(icon) = load_crossover_icon(self.state.borrow().engine_paths.as_ref()) {
                unsafe { app.setApplicationIconImage(Some(&icon)) };
            }
        }

        // Initial synchronous bottle scan so sidebar is populated immediately
        self.refresh_bottles_sync();
        // Match real CrossOver: start on Install when no bottles exist yet
        {
            let mut st = self.state.borrow_mut();
            if st.bottles.is_empty() {
                st.route = NavigationRoute::Install;
            }
        }
        self.sync_all_ui(false);
        self.main_window.show();

        // Spawn background catalog loader (parses 23.7 MB crossover.tie off main thread)
        self.spawn_catalog_load();
        self.spawn_icon_load();

        // Apple Silicon Rosetta 2 preflight check (matches RosettaInstallation.nib)
        if !self.state.borrow().host.rosetta_installed {
            self.enqueue_action(UiAction::ShowRosettaSheet);
        }

        // Silent GitHub Releases update check if enabled in Preferences
        if self.state.borrow().prefs.check_for_updates {
            self.enqueue_action(UiAction::CheckForUpdates { silent: true });
        }

        // Start 50ms timer to drain background worker events cleanly on MainThread
        let weak_tx = self.dispatcher();
        let state_ref = self.state.clone();
        // Use a dedicated polling callback holding Weak<AppController>
        drop((weak_tx, state_ref));

        for file in cli_files {
            self.enqueue_action(UiAction::OpenExternalFile(file));
        }
    }

    fn start_event_timer(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let target = CxActionTarget::new(self.mtm, move || {
            if let Some(ctrl) = weak.upgrade() {
                ctrl.drain_background_events();
            }
        });
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.05,
                &target,
                sel!(invoke:),
                None,
                true,
            )
        };
        *self.timer_target.borrow_mut() = Some(target);
        *self.timer.borrow_mut() = Some(timer);
    }

    fn spawn_catalog_load(&self) {
        let st = self.state.borrow();
        let tx = st.bg_tx.clone();
        let Some(engine_paths) = st.engine_paths.clone() else {
            drop(st);
            self.state.borrow_mut().catalog_loading = false;
            return;
        };
        let user_paths = st.user_paths.clone();
        drop(st);

        std::thread::spawn(move || {
            let res = SoftwareCatalog::load(&engine_paths, &user_paths)
                .map_err(|e| format!("{:#}", e));
            let _ = tx.send(BackgroundEvent::CatalogLoaded(res));
        });
    }

    fn spawn_icon_load(&self) {
        let tx = self.state.borrow().bg_tx.clone();
        std::thread::spawn(move || {
            let index: std::collections::HashMap<String, IconEntry> = load_or_fetch_icon_index();
            let cached = resolve_cached_icons(&index);
            if !cached.is_empty() {
                let _ = tx.send(BackgroundEvent::AppIconsLoaded(cached));
            }
            // Ensure highlighted popular app icons are downloaded if any were missing
            let popular_defaults: Vec<String> = [
                "com.codeweavers.c4.11995",
                "com.codeweavers.c4.17737",
                "com.codeweavers.c4.16276",
                "com.codeweavers.c4.16315",
                "com.codeweavers.c4.13624",
                "com.codeweavers.c4.16467",
                "com.codeweavers.c4.206",
                "com.codeweavers.c4.16991",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            let fetched = fetch_icons_for_appids(&index, &popular_defaults);
            if !fetched.is_empty() {
                let _ = tx.send(BackgroundEvent::AppIconsLoaded(fetched));
            }
        });
    }

    fn refresh_bottles_sync(&self) {
        let mut st = self.state.borrow_mut();
        if let Some(engine) = st.make_engine() {
            st.bottles = engine.list_bottles(&st.prefs);
        }
    }

    fn spawn_refresh_bottles(&self) {
        let st = self.state.borrow();
        let Some(engine) = st.make_engine() else {
            return;
        };
        let prefs = st.prefs.clone();
        let tx = st.bg_tx.clone();
        drop(st);

        std::thread::spawn(move || {
            let bottles = engine.list_bottles(&prefs);
            let _ = tx.send(BackgroundEvent::BottlesRefreshed(bottles));
        });
    }

    fn sync_all_ui(&self, search_only: bool) {
        let dispatch = self.dispatcher();
        let st = self.state.borrow();
        self.main_window.sync_ui(self.mtm, &st, &dispatch, search_only);
        if let Some(mb) = self.menu_bar.borrow().as_ref() {
            mb.update_bottle_menu_state(st.selected_bottle());
            mb.update_recent_menu(self.mtm, &st.prefs.recent_items);
        }
    }

    fn drain_background_events(&self) {
        let mut events = Vec::new();
        {
            let st = self.state.borrow();
            while let Ok(ev) = st.bg_rx.try_recv() {
                events.push(ev);
            }
        }
        if events.is_empty() {
            self.maybe_step_screenshot_capture();
            return;
        }

        let mut needs_ui_sync = false;
        let mut alerts: Vec<(String, String, bool)> = Vec::new();

        for ev in events {
            match ev {
                BackgroundEvent::CatalogLoaded(res) => {
                    {
                        let mut st = self.state.borrow_mut();
                        st.catalog_loading = false;
                        match res {
                            Ok(cat) => st.catalog = Some(cat),
                            Err(e) => alerts.push((
                                "Application Database Error".into(),
                                format!("Failed to load CrossTie catalog: {}", e),
                                true,
                            )),
                        }
                    }
                    self.recompute_missing_dependencies();
                    needs_ui_sync = true;
                }
                BackgroundEvent::AppIconsLoaded(icons) => {
                    let mut st = self.state.borrow_mut();
                    st.app_icons.extend(icons);
                    needs_ui_sync = true;
                }
                BackgroundEvent::BottlesRefreshed(bottles) => {
                    {
                        let mut st = self.state.borrow_mut();
                        st.bottles = bottles;
                        if let NavigationRoute::Bottle(ref name) = st.route {
                            if !st.bottles.iter().any(|b| &b.name == name) {
                                st.route = NavigationRoute::Home;
                            }
                        }
                    }
                    self.recompute_missing_dependencies();
                    needs_ui_sync = true;
                }
                BackgroundEvent::BottleStatus {
                    bottle_name,
                    busy,
                    status,
                } => {
                    let mut st = self.state.borrow_mut();
                    if let Some(b) = st.bottles.iter_mut().find(|b| b.name == bottle_name) {
                        b.is_busy = busy;
                        b.status = status;
                    }
                    needs_ui_sync = true;
                }
                BackgroundEvent::BottleControlPanelsLoaded {
                    bottle_name,
                    panels,
                } => {
                    let mut st = self.state.borrow_mut();
                    if let Some(b) = st.bottles.iter_mut().find(|b| b.name == bottle_name) {
                        b.control_panels = panels;
                    }
                    needs_ui_sync = true;
                }
                BackgroundEvent::BottleCreated(res) => match res {
                    Ok(bottle) => {
                        let name = bottle.name.clone();
                        {
                            let mut st = self.state.borrow_mut();
                            st.route = NavigationRoute::Bottle(name);
                        }
                        self.refresh_bottles_sync();
                        needs_ui_sync = true;
                    }
                    Err(e) => {
                        self.refresh_bottles_sync();
                        needs_ui_sync = true;
                        alerts.push(("Could Not Create Bottle".into(), e, true));
                    }
                },
                BackgroundEvent::BottleOperationDone {
                    title,
                    result,
                    select_bottle,
                } => {
                    self.refresh_bottles_sync();
                    if let Some(name) = select_bottle {
                        let mut st = self.state.borrow_mut();
                        if st.bottles.iter().any(|b| b.name == name) {
                            st.route = NavigationRoute::Bottle(name);
                        }
                    }
                    needs_ui_sync = true;
                    match result {
                        Ok(msg) if !msg.is_empty() => alerts.push((title, msg, false)),
                        Err(e) => alerts.push((title, e, true)),
                        _ => {}
                    }
                }
                BackgroundEvent::CommandFinished { command, result } => {
                    self.spawn_refresh_bottles();
                    match result {
                        Ok(out) if out.status_code != 0 => {
                            let details = if !out.stderr.trim().is_empty() {
                                out.stderr.trim().to_string()
                            } else if !out.stdout.trim().is_empty() {
                                out.stdout.trim().to_string()
                            } else {
                                format!("Command exited with status {}.", out.status_code)
                            };
                            alerts.push((
                                format!("Command '{}' Failed", command),
                                details,
                                true,
                            ));
                        }
                        Err(e) => alerts.push((
                            format!("Could Not Run '{}'", command),
                            e,
                            true,
                        )),
                        _ => {}
                    }
                }
                BackgroundEvent::InstallProgress {
                    fraction,
                    step_text,
                    log_line,
                } => {
                    let mut st = self.state.borrow_mut();
                    st.install_state.progress_fraction = fraction;
                    st.install_state.progress_step_text = step_text;
                    if let Some(line) = log_line {
                        st.install_state.progress_logs.push(line);
                        if st.install_state.progress_logs.len() > 200 {
                            let excess = st.install_state.progress_logs.len() - 200;
                            st.install_state.progress_logs.drain(..excess);
                        }
                    }
                    needs_ui_sync = true;
                }
                BackgroundEvent::InstallFinished {
                    bottle_name,
                    result,
                } => {
                    {
                        let mut st = self.state.borrow_mut();
                        st.install_state.is_installing = false;
                        st.install_state.cancel_flag = None;
                        match result {
                            Ok(msg) => {
                                st.install_state.progress_fraction = 1.0;
                                st.install_state.progress_step_text = "Installation complete.".into();
                                st.install_state.install_finished_message = Some(msg);
                                st.install_state.install_failed_message = None;
                            }
                            Err(e) => {
                                st.install_state.progress_step_text = "Installation failed.".into();
                                st.install_state.install_failed_message = Some(e);
                            }
                        }
                    }
                    self.refresh_bottles_sync();
                    let _ = bottle_name;
                    needs_ui_sync = true;
                }
                BackgroundEvent::UpdateCheckFinished { silent, result } => match result {
                    Ok(cx_core::UpdateCheckResult::UpdateAvailable(rel)) => {
                        let ep = self.state.borrow().engine_paths.clone();
                        let d = self.dispatcher();
                        self.sheets
                            .extra
                            .show_update_available_window(self.mtm, &rel, ep.as_ref(), &d);
                    }
                    Ok(cx_core::UpdateCheckResult::UpToDate { current, latest }) => {
                        if !silent {
                            alerts.push((
                                "CrossOver-RS is Up to Date".into(),
                                format!(
                                    "You are running v{} (latest GitHub release: v{}).",
                                    current, latest
                                ),
                                false,
                            ));
                        }
                    }
                    Err(e) => {
                        if !silent {
                            alerts.push(("Update Check Failed".into(), e, true));
                        }
                    }
                },
                BackgroundEvent::UpdateInstalled(res) => match res {
                    Ok(app_bundle) => {
                        if show_confirm_alert(
                            self.mtm,
                            "Update Installed",
                            "CrossOver-RS has been updated. Restart now to launch the new version?",
                            "Restart Now",
                            false,
                        ) {
                            cx_core::schedule_relaunch(&app_bundle);
                            let app = NSApplication::sharedApplication(self.mtm);
                            app.terminate(None);
                        }
                    }
                    Err(e) => {
                        alerts.push(("Update Failed".into(), e, true));
                    }
                },
                BackgroundEvent::Toast {
                    title,
                    message,
                    is_error,
                } => {
                    alerts.push((title, message, is_error));
                }
            }
        }

        if needs_ui_sync {
            self.sync_all_ui(false);
        }

        self.maybe_step_screenshot_capture();

        for (title, msg, is_err) in alerts {
            show_alert(self.mtm, &title, &msg, is_err);
        }
    }

    fn maybe_step_screenshot_capture(&self) {
        let Some(out_dir) = self.screenshot_out_dir.borrow().clone() else {
            return;
        };
        let ready = {
            let st = self.state.borrow();
            !st.catalog_loading && !st.app_icons.is_empty()
        };
        let tick = self.screenshot_ticks.get();
        if !ready && tick < 80 {
            self.screenshot_ticks.set(tick + 1);
            return;
        }
        // Only capture once
        *self.screenshot_out_dir.borrow_mut() = None;

        let _ = std::fs::create_dir_all(&out_dir);
        let win = &self.main_window.window;
        if let Some(dark) = unsafe { NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua) } {
            win.setAppearance(Some(&dark));
        }
        win.setFrame_display(
            objc2_foundation::NSRect::new(
                objc2_foundation::NSPoint::new(120.0, 120.0),
                objc2_foundation::NSSize::new(1120.0, 740.0),
            ),
            true,
        );
        self.main_window
            .split_view
            .setPosition_ofDividerAtIndex(220.0, 0);

        // 1. Install Browse view (2-column Popular Applications with real icons)
        {
            let mut st = self.state.borrow_mut();
            st.route = NavigationRoute::Install;
            st.install_state.selected_app = None;
            st.install_state.search_query.clear();
            st.install_state.target_bottle_hint = None;
        }
        self.sync_all_ui(false);
        snapshot_window(win, &out_dir.join("install-view.png"));

        // 2. Bottle Detail view (first bottle, e.g. Steam)
        let first_bottle = self.state.borrow().bottles.first().map(|b| b.name.clone());
        if let Some(bname) = first_bottle {
            self.state.borrow_mut().route = NavigationRoute::Bottle(bname);
            self.sync_all_ui(false);
            snapshot_window(win, &out_dir.join("bottle-view.png"));
        }

        // 3. Install Detail view (Steam package details + checklist)
        let steam_app = self
            .state
            .borrow()
            .catalog
            .as_ref()
            .and_then(|c| c.get_by_appid("com.codeweavers.c4.206").cloned());
        if let Some(app) = steam_app {
            self.configure_install_for_app(app, None);
            self.state.borrow_mut().route = NavigationRoute::Install;
            self.sync_all_ui(false);
            snapshot_window(win, &out_dir.join("installer-detail.png"));
        }

        let app = NSApplication::sharedApplication(self.mtm);
        app.terminate(None);
    }

    fn enqueue_action(&self, action: UiAction) {
        self.pending_actions.borrow_mut().push_back(action);
        if self.draining.get() {
            return;
        }
        self.draining.set(true);
        while let Some(act) = self.pending_actions.borrow_mut().pop_front() {
            self.handle_action(act);
        }
        self.draining.set(false);
    }

    fn handle_menu_action(&self, ma: MenuAction) {
        let selected_bottle_name = self.state.borrow().selected_bottle().map(|b| b.name.clone());
        let fallback_bottle = selected_bottle_name.clone().or_else(|| {
            self.state
                .borrow()
                .default_or_first_bottle()
                .map(|b| b.name.clone())
        });

        match ma {
            MenuAction::About => self.enqueue_action(UiAction::ShowAbout),
            MenuAction::CheckForUpdates => {
                self.enqueue_action(UiAction::CheckForUpdates { silent: false });
            }
            MenuAction::OpenPreferences => self.enqueue_action(UiAction::ShowPreferences),
            MenuAction::OpenFile => self.enqueue_action(UiAction::OpenFileDialog),
            MenuAction::OpenRecent { path, bottle } => {
                let p = PathBuf::from(&path);
                if let Some(b) = self.state.borrow().bottle_by_name(&bottle).cloned() {
                    let opts = RunOptions {
                        bottle: b.name.clone(),
                        command: path,
                        use_start: true,
                        ..Default::default()
                    };
                    self.enqueue_action(UiAction::ExecuteRunCommand(opts));
                } else {
                    self.enqueue_action(UiAction::OpenExternalFile(p));
                }
            }
            MenuAction::ClearRecent => {
                let mut st = self.state.borrow_mut();
                st.prefs.recent_items.clear();
                let _ = st.prefs.save();
                drop(st);
                self.sync_all_ui(false);
            }
            MenuAction::FocusSearch => self.enqueue_action(UiAction::FocusSearch),
            MenuAction::NewBottle => self.enqueue_action(UiAction::ShowNewBottleSheet),
            MenuAction::DuplicateBottle => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::ShowDuplicateBottleSheet(b));
                }
            }
            MenuAction::RenameBottle => {
                if let Some(b) = selected_bottle_name {
                    self.prompt_rename_bottle(&b);
                }
            }
            MenuAction::DeleteBottle => {
                if let Some(b) = selected_bottle_name {
                    if show_confirm_alert(
                        self.mtm,
                        &format!("Delete '{}'?", b),
                        "Deleting a bottle permanently removes all Windows applications and data inside it.",
                        "Delete",
                        true,
                    ) {
                        self.enqueue_action(UiAction::DeleteBottle(b));
                    }
                }
            }
            MenuAction::OpenCDrive => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::OpenCDrive(b));
                }
            }
            MenuAction::ExportBottleArchive => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::ExportBottleArchive(b));
                }
            }
            MenuAction::ImportBottleArchive => {
                self.enqueue_action(UiAction::ShowRestoreArchiveSheet(None));
            }
            MenuAction::PublishBottle => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::ShowPublishBottleSheet(b));
                }
            }
            MenuAction::UpdatePublishedBottles => {
                self.enqueue_action(UiAction::ShowUpdatePublishedSheet);
            }
            MenuAction::SyncAssociations => {
                if let Some(b) = fallback_bottle {
                    self.enqueue_action(UiAction::SyncBottleAssociations(b));
                }
            }
            MenuAction::ToggleDefaultBottle => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::SetDefaultBottle(b));
                }
            }
            MenuAction::ToggleHighResolution => {
                if let Some(b) = self.state.borrow().selected_bottle().cloned() {
                    let next = !b.settings.high_resolution;
                    if show_confirm_alert(
                        self.mtm,
                        "Change High Resolution Mode?",
                        "Changing this setting will reboot the bottle and cause any running applications in the bottle to quit.\n\nWARNING: Many Windows applications render incorrectly in high resolution mode.",
                        if next {
                            "Reboot Bottle and Enable High Resolution Mode"
                        } else {
                            "Reboot Bottle and Disable High Resolution Mode"
                        },
                        false,
                    ) {
                        self.enqueue_action(UiAction::SetHighResolution(b.name, next));
                    }
                }
            }
            MenuAction::SetGraphicsBackend(g) => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::SetGraphicsBackend(b, g));
                }
            }
            MenuAction::SetVulkanBackend(v) => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::SetVulkanBackend(b, v));
                }
            }
            MenuAction::ToggleDlss => {
                if let Some(b) = self.state.borrow().selected_bottle().cloned() {
                    self.enqueue_action(UiAction::SetDlss(b.name, !b.settings.dlss));
                }
            }
            MenuAction::ToggleMsync => {
                if let Some(b) = self.state.borrow().selected_bottle().cloned() {
                    let next = !b.settings.msync;
                    if show_confirm_alert(
                        self.mtm,
                        "Change MSync Setting?",
                        "Changing this setting will reboot the bottle and cause any running applications in the bottle to quit.\n\nWARNING: Some Windows applications will not work correctly with MSync enabled.",
                        if next {
                            "Reboot Bottle and Enable MSync"
                        } else {
                            "Reboot Bottle and Disable MSync"
                        },
                        false,
                    ) {
                        self.enqueue_action(UiAction::SetMsync(b.name, next));
                    }
                }
            }
            MenuAction::TogglePreview => {
                if let Some(b) = self.state.borrow().selected_bottle().cloned() {
                    self.enqueue_action(UiAction::SetPreview(b.name, !b.settings.preview));
                }
            }
            MenuAction::InstallIntoBottle => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::InstallIntoBottle(b));
                } else {
                    self.enqueue_action(UiAction::Navigate(NavigationRoute::Install));
                }
            }
            MenuAction::RunCommand => {
                self.enqueue_action(UiAction::ShowRunCommand {
                    bottle: fallback_bottle,
                    launcher: None,
                });
            }
            MenuAction::OpenShell => {
                if let Some(b) = fallback_bottle {
                    self.enqueue_action(UiAction::OpenShell(b));
                }
            }
            MenuAction::SimulateReboot => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::SimulateReboot(b));
                }
            }
            MenuAction::KillAllProcesses => {
                if let Some(b) = selected_bottle_name {
                    self.enqueue_action(UiAction::ForceQuitBottle(b));
                }
            }
            MenuAction::RebuildBottle => {
                if show_confirm_alert(
                    self.mtm,
                    "Clear and Rebuild Programs?",
                    "This will remove and regenerate all CrossOver macOS application launchers in your Programs folder.",
                    "Rebuild",
                    false,
                ) {
                    self.enqueue_action(UiAction::RebuildPrograms);
                }
            }
            MenuAction::RepairBottles => {
                if show_confirm_alert(
                    self.mtm,
                    "Repair Bottles?",
                    "This will reinitialize system DLLs and symbolic links across your bottles to repair damage from antivirus software or updates.",
                    "Repair",
                    false,
                ) {
                    self.enqueue_action(UiAction::RepairAllBottles);
                }
            }
            MenuAction::RefreshBottles => self.enqueue_action(UiAction::RefreshBottles),
            MenuAction::ShowInstallView => {
                self.enqueue_action(UiAction::Navigate(NavigationRoute::Install));
            }
            MenuAction::ShowHomeView => {
                self.enqueue_action(UiAction::Navigate(NavigationRoute::Home));
            }
            MenuAction::OpenWineCfg => self.launch_standard_cp(selected_bottle_name, "winecfg"),
            MenuAction::OpenGameControllers => {
                self.launch_standard_cp(selected_bottle_name, "joy.cpl")
            }
            MenuAction::OpenTaskManager => self.launch_standard_cp(selected_bottle_name, "taskmgr"),
            MenuAction::OpenInternetSettings => {
                self.launch_standard_cp(selected_bottle_name, "inetcpl.cpl")
            }
            MenuAction::OpenOptiScalerManager => {
                if let Some(b) = fallback_bottle {
                    self.enqueue_action(UiAction::ShowOptiScalerManager(b));
                } else {
                    show_alert(
                        self.mtm,
                        "No Bottles Found",
                        "Create a bottle first before configuring FSR 4.1 / OptiScaler.",
                        false,
                    );
                }
            }
            MenuAction::OpenCustomEnginesManager => {
                self.enqueue_action(UiAction::ShowCustomEnginesManager);
            }
            MenuAction::UpdateCrossTies => {
                self.enqueue_action(UiAction::UpdateCrossTiesOnline);
            }
            MenuAction::ViewLogs => {
                let logs = self.state.borrow().user_paths.logs_dir.clone();
                let _ = Command::new("open").arg(&logs).spawn();
            }
            MenuAction::ShowMainWindow => self.main_window.show(),
            MenuAction::OpenHelp => {
                self.enqueue_action(UiAction::OpenUrl(
                    "https://www.codeweavers.com/support/docs/crossover-mac".into(),
                ));
            }
            MenuAction::OpenCompatibilityDatabase => {
                self.enqueue_action(UiAction::OpenUrl(
                    "https://www.codeweavers.com/compatibility".into(),
                ));
            }
            MenuAction::OpenSupport => {
                self.enqueue_action(UiAction::OpenUrl(
                    "https://www.codeweavers.com/support".into(),
                ));
            }
            MenuAction::OpenReleaseNotes => {
                self.enqueue_action(UiAction::OpenUrl(
                    "https://www.codeweavers.com/crossover/changelog".into(),
                ));
            }
            MenuAction::OpenLicenses => self.enqueue_action(UiAction::ShowLicense),
        }
    }

    fn launch_standard_cp(&self, bottle: Option<String>, cp_id: &str) {
        let Some(bname) = bottle else { return };
        if let Some(cp) = cx_core::ControlPanelEntry::standard_items()
            .into_iter()
            .find(|c| c.id == cp_id)
        {
            self.enqueue_action(UiAction::LaunchControlPanel {
                bottle: bname,
                panel: cp,
            });
        }
    }

    fn prompt_rename_bottle(&self, old_name: &str) {
        let alert = objc2_app_kit::NSAlert::new(self.mtm);
        alert.setMessageText(&ns_str(&format!("Rename '{}'", old_name)));
        alert.setInformativeText(&ns_str("Enter a new name for this bottle:"));
        let field = objc2_app_kit::NSTextField::initWithFrame(
            objc2_app_kit::NSTextField::alloc(self.mtm),
            objc2_foundation::NSRect::new(
                objc2_foundation::NSPoint::new(0.0, 0.0),
                objc2_foundation::NSSize::new(260.0, 24.0),
            ),
        );
        field.setStringValue(&ns_str(old_name));
        alert.setAccessoryView(Some(&field));
        alert.addButtonWithTitle(&ns_str("Rename"));
        alert.addButtonWithTitle(&ns_str("Cancel"));
        let resp = alert.runModal();
        if resp == objc2_app_kit::NSAlertFirstButtonReturn {
            let new_name = field.stringValue().to_string();
            if new_name.trim() != old_name {
                self.enqueue_action(UiAction::RenameBottle {
                    old_name: old_name.to_string(),
                    new_name,
                });
            }
        }
    }

    fn handle_action(&self, action: UiAction) {
        let dispatch = self.dispatcher();
        match action {
            UiAction::Navigate(route) => {
                {
                    let mut st = self.state.borrow_mut();
                    st.route = route.clone();
                    st.selected_launcher_id = None;
                    if route != NavigationRoute::Install {
                        st.install_state.target_bottle_hint = None;
                    }
                }
                self.sync_all_ui(false);
            }
            UiAction::RefreshBottles => {
                self.spawn_refresh_bottles();
            }
            UiAction::ShowNewBottleSheet => {
                let st = self.state.borrow();
                self.sheets
                    .show_new_bottle_window(self.mtm, BottleDialogMode::New, &st, &dispatch);
            }
            UiAction::ShowDuplicateBottleSheet(src) => {
                let st = self.state.borrow();
                self.sheets.show_new_bottle_window(
                    self.mtm,
                    BottleDialogMode::Duplicate(src),
                    &st,
                    &dispatch,
                );
            }
            UiAction::ShowRestoreArchiveSheet(path) => {
                let picked = path.or_else(|| {
                    pick_open_file(
                        self.mtm,
                        "Select Bottle Archive",
                        &["cxarchive", "tgz", "gz", "bz2", "tar"],
                        false,
                    )
                });
                if let Some(archive) = picked {
                    let st = self.state.borrow();
                    self.sheets.show_new_bottle_window(
                        self.mtm,
                        BottleDialogMode::RestoreArchive(Some(archive)),
                        &st,
                        &dispatch,
                    );
                }
            }
            UiAction::CreateBottle {
                name,
                template,
                description,
            } => {
                let Some((engine, tx)) = self.engine_and_tx() else {
                    show_alert(
                        self.mtm,
                        "Wine Engine Not Found",
                        "Configure a valid CrossOver Wine engine path in Preferences → System Integration.",
                        true,
                    );
                    return;
                };
                std::thread::spawn(move || {
                    let desc = if description.trim().is_empty() {
                        None
                    } else {
                        Some(description.as_str())
                    };
                    let res = engine
                        .create_bottle(&name, template, desc, &[], &mut |_| {})
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleCreated(res));
                });
            }
            UiAction::DuplicateBottle { source, new_name } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(src_bottle) = self.state.borrow().bottle_by_name(&source).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&source, "Duplicating…");
                std::thread::spawn(move || {
                    let res = engine
                        .duplicate_bottle(&src_bottle, &new_name)
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Duplicate Bottle".into(),
                        result: res,
                        select_bottle: Some(new_name),
                    });
                });
            }
            UiAction::RestoreArchive {
                archive_path,
                bottle_name,
            } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                std::thread::spawn(move || {
                    let res = engine
                        .restore_bottle_archive(&archive_path, &bottle_name)
                        .map(|b| format!("Restored bottle '{}' successfully.", b.name))
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Restore Bottle Archive".into(),
                        result: res,
                        select_bottle: Some(bottle_name),
                    });
                });
            }
            UiAction::RenameBottle { old_name, new_name } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&old_name).cloned() else {
                    return;
                };
                std::thread::spawn(move || {
                    let res = engine
                        .rename_bottle(&bottle, &new_name)
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Rename Bottle".into(),
                        result: res,
                        select_bottle: Some(new_name),
                    });
                });
            }
            UiAction::DeleteBottle(name) => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&name).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&name, "Deleting…");
                std::thread::spawn(move || {
                    let res = engine
                        .delete_bottle(&bottle)
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Delete Bottle".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::ExportBottleArchive(name) => {
                let default_file = format!("{}.cxarchive", name);
                let Some(dest) = pick_save_file(self.mtm, "Export Bottle to Archive", &default_file)
                else {
                    return;
                };
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&name).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&name, "Exporting archive…");
                std::thread::spawn(move || {
                    let res = engine
                        .export_bottle_archive(&bottle, &dest)
                        .map(|_| format!("Exported '{}' to {}", bottle.name, dest.display()))
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Export Bottle Archive".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::OpenCDrive(name) => {
                if let (Some(engine), Some(bottle)) = (
                    self.state.borrow().make_engine(),
                    self.state.borrow().bottle_by_name(&name).cloned(),
                ) {
                    if let Err(e) = engine.open_c_drive(&bottle) {
                        show_alert(self.mtm, "Open C: Drive Failed", &format!("{:#}", e), true);
                    }
                }
            }
            UiAction::OpenShell(name) => {
                if let (Some(engine), Some(bottle)) = (
                    self.state.borrow().make_engine(),
                    self.state.borrow().bottle_by_name(&name).cloned(),
                ) {
                    if let Err(e) = engine.open_shell(&bottle) {
                        show_alert(self.mtm, "Open Shell Failed", &format!("{:#}", e), true);
                    }
                }
            }
            UiAction::QuitBottle(name) => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&name).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&name, "Quitting…");
                std::thread::spawn(move || {
                    let res = engine
                        .quit_bottle(&bottle)
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Quit Bottle".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::ForceQuitBottle(name) => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&name).cloned() else {
                    return;
                };
                std::thread::spawn(move || {
                    let res = engine
                        .force_quit_bottle(&bottle)
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Force Quit Bottle".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::SimulateReboot(name) => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&name).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&name, "Rebooting…");
                std::thread::spawn(move || {
                    let res = engine
                        .simulate_reboot(&bottle)
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Simulate Reboot".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::RepairBottle(name) => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&name).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&name, "Repairing…");
                std::thread::spawn(move || {
                    let res = engine
                        .repair_bottle(&bottle)
                        .map(|_| format!("Repaired bottle '{}'.", bottle.name))
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Repair Bottle".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::RepairAllBottles => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let bottles = self.state.borrow().bottles.clone();
                std::thread::spawn(move || {
                    let mut repaired = 0usize;
                    let mut errs = Vec::new();
                    for b in &bottles {
                        if !b.is_published {
                            match engine.repair_bottle(b) {
                                Ok(()) => repaired += 1,
                                Err(e) => errs.push(format!("{}: {}", b.name, e)),
                            }
                        }
                    }
                    let res = if errs.is_empty() {
                        Ok(format!("Repaired {} bottle(s).", repaired))
                    } else {
                        Err(errs.join("\n"))
                    };
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Repair Bottles".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::RebuildPrograms => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let bottles = self.state.borrow().bottles.clone();
                std::thread::spawn(move || {
                    let res = engine
                        .rebuild_programs_folder(&bottles)
                        .map(|n| format!("Rebuilt {} macOS program launcher(s).", n))
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Rebuild Programs".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::SetDefaultBottle(name) => {
                if let Some(engine) = self.state.borrow().make_engine() {
                    if let Err(e) = engine.set_default_bottle(&name) {
                        show_alert(self.mtm, "Set Default Bottle Failed", &format!("{:#}", e), true);
                    }
                }
                self.refresh_bottles_sync();
                self.sync_all_ui(false);
            }
            UiAction::SetGraphicsBackend(name, backend) => {
                if let (Some(engine), Some(bottle)) = (
                    self.state.borrow().make_engine(),
                    self.state.borrow().bottle_by_name(&name).cloned(),
                ) {
                    if let Err(e) = engine.set_graphics_backend(&bottle, backend) {
                        show_alert(self.mtm, "Graphics Setting Failed", &format!("{:#}", e), true);
                    }
                }
                self.refresh_bottles_sync();
                self.sync_all_ui(false);
            }
            UiAction::SetVulkanBackend(name, backend) => {
                if let (Some(engine), Some(bottle)) = (
                    self.state.borrow().make_engine(),
                    self.state.borrow().bottle_by_name(&name).cloned(),
                ) {
                    if let Err(e) = engine.set_vulkan_backend(&bottle, backend) {
                        show_alert(self.mtm, "Vulkan Setting Failed", &format!("{:#}", e), true);
                    }
                }
                self.refresh_bottles_sync();
                self.sync_all_ui(false);
            }
            UiAction::SetDlss(name, enabled) => {
                if let (Some(engine), Some(bottle)) = (
                    self.state.borrow().make_engine(),
                    self.state.borrow().bottle_by_name(&name).cloned(),
                ) {
                    if let Err(e) = engine.set_dlss(&bottle, enabled) {
                        show_alert(self.mtm, "DLSS Setting Failed", &format!("{:#}", e), true);
                    }
                }
                self.refresh_bottles_sync();
                self.sync_all_ui(false);
            }
            UiAction::SetMetalHud(name, enabled) => {
                if let (Some(engine), Some(bottle)) = (
                    self.state.borrow().make_engine(),
                    self.state.borrow().bottle_by_name(&name).cloned(),
                ) {
                    if let Err(e) = engine.set_metal_hud(&bottle, enabled) {
                        show_alert(
                            self.mtm,
                            "Metal HUD Setting Failed",
                            &format!("{:#}", e),
                            true,
                        );
                    }
                }
                self.refresh_bottles_sync();
                self.sync_all_ui(false);
            }
            UiAction::SetBottleFsr4 {
                bottle,
                enabled,
                config,
            } => {
                if let (Some(engine), Some(b)) = (
                    self.state.borrow().make_engine(),
                    self.state.borrow().bottle_by_name(&bottle).cloned(),
                ) {
                    if let Err(e) = engine.set_bottle_fsr4(&b, enabled, &config) {
                        show_alert(
                            self.mtm,
                            "FSR 4.1 Setting Failed",
                            &format!("{:#}", e),
                            true,
                        );
                    }
                }
                self.refresh_bottles_sync();
                self.sync_all_ui(false);
            }
            UiAction::ShowOptiScalerManager(name) => {
                let st = self.state.borrow();
                if let Some(b) = st.bottle_by_name(&name) {
                    self.sheets
                        .extra
                        .show_optiscaler_window(self.mtm, b, &st, &dispatch);
                }
            }
            UiAction::DownloadOptiScaler { bottle, nightly } => {
                let Some((engine, tx)) = self.engine_and_tx() else {
                    return;
                };
                let channel = if nightly { "Nightly (Opti v10)" } else { "Stable" };
                self.mark_bottle_busy(&bottle, &format!("Downloading OptiScaler {}…", channel));
                std::thread::spawn(move || {
                    let res = engine
                        .download_optiscaler(nightly)
                        .map(|(tag, dir)| {
                            format!(
                                "Downloaded OptiScaler {} to {}.\n\nRe-open FSR 4.1 Setup to inject it into a game.",
                                tag,
                                dir.display()
                            )
                        })
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "OptiScaler Download".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::InjectOptiScaler {
                bottle,
                game_dir,
                config,
            } => {
                let Some((engine, tx)) = self.engine_and_tx() else {
                    return;
                };
                let Some(b) = self.state.borrow().bottle_by_name(&bottle).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&bottle, "Injecting OptiScaler + FSR 4.1…");
                std::thread::spawn(move || {
                    let res = engine
                        .inject_optiscaler_into_game(&b, &game_dir, &config)
                        .map(|m| {
                            format!(
                                "Injected OptiScaler {} ({}) into {}.\n\nBottle WINEDLLOVERRIDES and FSR 4.1 environment variables have been configured. Launch your game and press Insert to open the in-game OptiScaler GUI.",
                                m.version,
                                m.proxy_dll,
                                game_dir.display()
                            )
                        })
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "FSR 4.1 / OptiScaler Injected".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::RemoveOptiScaler { bottle, game_dir } => {
                let Some((engine, tx)) = self.engine_and_tx() else {
                    return;
                };
                self.mark_bottle_busy(&bottle, "Removing OptiScaler…");
                std::thread::spawn(move || {
                    let res = engine
                        .remove_optiscaler_from_game(&game_dir)
                        .map(|n| {
                            format!(
                                "Removed {} OptiScaler file(s) from {} and restored any original backed-up DLLs.",
                                n,
                                game_dir.display()
                            )
                        })
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Remove OptiScaler".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::ShowCustomEnginesManager => {
                let st = self.state.borrow();
                self.sheets
                    .extra
                    .show_custom_engines_window(self.mtm, &st, &dispatch);
            }
            UiAction::AddCustomEngine(path) => {
                match cx_core::CustomEngineProfile::inspect_directory(&path) {
                    Ok(profile) => {
                        let summary = format!(
                            "Registered '{}' ({}, {}). You can now assign it per bottle under Advanced Settings → Engine.",
                            profile.name,
                            profile.kind.display_name(),
                            profile.version
                        );
                        {
                            let mut st = self.state.borrow_mut();
                            st.prefs
                                .custom_engines
                                .retain(|e| e.root_path != profile.root_path);
                            st.prefs.custom_engines.push(profile);
                            let _ = st.prefs.save();
                        }
                        self.sync_all_ui(false);
                        let st = self.state.borrow();
                        self.sheets
                            .extra
                            .show_custom_engines_window(self.mtm, &st, &dispatch);
                        drop(st);
                        show_alert(self.mtm, "Custom Engine Added", &summary, false);
                    }
                    Err(e) => {
                        show_alert(
                            self.mtm,
                            "Invalid Wine / Proton Engine",
                            &format!("{:#}", e),
                            true,
                        );
                    }
                }
            }
            UiAction::RemoveCustomEngine(id) => {
                {
                    let mut st = self.state.borrow_mut();
                    st.prefs.custom_engines.retain(|e| e.id != id);
                    let _ = st.prefs.save();
                }
                self.sync_all_ui(false);
                let st = self.state.borrow();
                self.sheets
                    .extra
                    .show_custom_engines_window(self.mtm, &st, &dispatch);
            }
            UiAction::SetBottleEngine { bottle, engine_id } => {
                let Some((engine, tx)) = self.engine_and_tx() else {
                    return;
                };
                let (b_opt, profile_opt) = {
                    let st = self.state.borrow();
                    let b = st.bottle_by_name(&bottle).cloned();
                    let p = engine_id.as_ref().and_then(|id| {
                        st.prefs
                            .custom_engines
                            .iter()
                            .find(|e| &e.id == id)
                            .cloned()
                    });
                    (b, p)
                };
                let Some(b) = b_opt else { return };
                self.mark_bottle_busy(&bottle, "Switching Wine engine…");
                std::thread::spawn(move || {
                    let res = engine
                        .set_bottle_engine(&b, profile_opt.as_ref())
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Bottle Engine".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::SetMsync(name, enabled) => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&name).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&name, "Updating MSync…");
                std::thread::spawn(move || {
                    let res = engine
                        .set_msync(&bottle, enabled)
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "MSync Setting".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::SetHighResolution(name, enabled) => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&name).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&name, "Updating High Resolution Mode…");
                std::thread::spawn(move || {
                    let res = engine
                        .set_high_resolution(&bottle, enabled)
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "High Resolution Mode".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::SetPreview(name, enabled) => {
                if let (Some(engine), Some(bottle)) = (
                    self.state.borrow().make_engine(),
                    self.state.borrow().bottle_by_name(&name).cloned(),
                ) {
                    if let Err(e) = engine.set_preview(&bottle, enabled) {
                        show_alert(self.mtm, "Preview Setting Failed", &format!("{:#}", e), true);
                    }
                }
                self.refresh_bottles_sync();
                self.sync_all_ui(false);
            }
            UiAction::SetBottleDescription(name, desc) => {
                if let (Some(engine), Some(bottle)) = (
                    self.state.borrow().make_engine(),
                    self.state.borrow().bottle_by_name(&name).cloned(),
                ) {
                    let _ = engine.set_bottle_description(&bottle, &desc);
                }
                if let Some(b) = self
                    .state
                    .borrow_mut()
                    .bottles
                    .iter_mut()
                    .find(|b| b.name == name)
                {
                    b.settings.description = desc;
                }
            }
            UiAction::ToggleInspectorSection(sec, expanded) => {
                let mut st = self.state.borrow_mut();
                match sec {
                    "actions" => st.prefs.sidebar_actions_expanded = expanded,
                    "advanced" => st.prefs.sidebar_advanced_expanded = expanded,
                    "control_panels" => st.prefs.sidebar_control_panels_expanded = expanded,
                    "details" => st.prefs.sidebar_details_expanded = expanded,
                    _ => {}
                }
                let _ = st.prefs.save();
            }
            UiAction::SelectBottleLauncher {
                bottle: _,
                launcher_id,
            } => {
                self.state.borrow_mut().selected_launcher_id = launcher_id;
                self.sync_all_ui(false);
            }
            UiAction::LaunchEntry { bottle, entry } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(b) = self.state.borrow().bottle_by_name(&bottle).cloned() else {
                    return;
                };
                {
                    let mut st = self.state.borrow_mut();
                    st.prefs.add_recent_item(entry.command.clone(), bottle.clone());
                    let _ = st.prefs.save();
                }
                std::thread::spawn(move || {
                    if let Err(e) = engine.launch_entry(&b, &entry, None) {
                        let _ = tx.send(BackgroundEvent::Toast {
                            title: format!("Could Not Open '{}'", entry.name),
                            message: format!("{:#}", e),
                            is_error: true,
                        });
                    }
                });
            }
            UiAction::LaunchControlPanel { bottle, panel } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(b) = self.state.borrow().bottle_by_name(&bottle).cloned() else {
                    return;
                };
                std::thread::spawn(move || {
                    if let Err(e) = engine.launch_control_panel(&b, &panel) {
                        let _ = tx.send(BackgroundEvent::Toast {
                            title: format!("Could Not Launch '{}'", panel.name),
                            message: format!("{:#}", e),
                            is_error: true,
                        });
                    }
                });
            }
            UiAction::ToggleLauncherHidden(id) => {
                {
                    let mut st = self.state.borrow_mut();
                    st.prefs.toggle_launcher_hidden(&id);
                    let _ = st.prefs.save();
                }
                self.sync_all_ui(false);
            }
            UiAction::ToggleAppLauncher {
                bottle,
                entry,
                enabled,
            } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(b) = self.state.borrow().bottle_by_name(&bottle).cloned() else {
                    return;
                };
                std::thread::spawn(move || {
                    let res = if enabled {
                        engine
                            .create_app_launcher(&b, &entry, true)
                            .map(|p| {
                                format!(
                                    "Created app entry for '{}' at {}. It is now searchable in Spotlight / Alt+Space.",
                                    entry.name,
                                    p.display()
                                )
                            })
                            .map_err(|e| format!("{:#}", e))
                    } else {
                        engine
                            .remove_app_launcher(&b.name, &entry.name)
                            .map(|_| format!("Removed app entry for '{}'.", entry.name))
                            .map_err(|e| format!("{:#}", e))
                    };
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "App Entry".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::ToggleAppInDock {
                bottle,
                entry,
                enabled,
            } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(b) = self.state.borrow().bottle_by_name(&bottle).cloned() else {
                    return;
                };
                std::thread::spawn(move || {
                    let res = if enabled {
                        engine
                            .pin_app_to_dock(&b, &entry, true)
                            .map(|_| String::new())
                            .map_err(|e| format!("{:#}", e))
                    } else {
                        let p = engine.launcher_bundle_path(&b.name, &entry.name);
                        cx_engine::WineEngine::remove_app_from_dock(&p)
                            .map(|_| String::new())
                            .map_err(|e| format!("{:#}", e))
                    };
                    if let Err(e) = res {
                        let _ = tx.send(BackgroundEvent::Toast {
                            title: "Dock Update Failed".into(),
                            message: e,
                            is_error: true,
                        });
                    }
                });
            }
            UiAction::RevealAppLauncher { bottle, entry } => {
                if let Some(engine) = self.state.borrow().make_engine() {
                    let p = engine.launcher_bundle_path(&bottle, &entry.name);
                    if p.exists() {
                        let _ = Command::new("open").arg("-R").arg(&p).spawn();
                    }
                }
            }
            UiAction::UninstallSoftware { bottle, software } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(b) = self.state.borrow().bottle_by_name(&bottle).cloned() else {
                    return;
                };
                std::thread::spawn(move || {
                    let res = engine
                        .uninstall_software(&b, &software)
                        .map(|_| String::new())
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: format!("Uninstall {}", software.display_name),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::ShowRunCommand { bottle, launcher } => {
                let st = self.state.borrow();
                self.sheets.show_run_command_window(
                    self.mtm,
                    bottle.as_deref(),
                    launcher.as_ref(),
                    &st,
                    &dispatch,
                );
            }
            UiAction::ExecuteRunCommand(opts) => {
                let Some((engine, tx)) = self.engine_and_tx() else {
                    show_alert(
                        self.mtm,
                        "Wine Engine Not Found",
                        "Cannot run command without a configured Wine engine.",
                        true,
                    );
                    return;
                };
                let Some(b) = self.state.borrow().bottle_by_name(&opts.bottle).cloned() else {
                    show_alert(
                        self.mtm,
                        "No Bottle Selected",
                        "Please create or select a bottle before running a command.",
                        true,
                    );
                    return;
                };
                {
                    let mut st = self.state.borrow_mut();
                    if !opts.log_channels.trim().is_empty() {
                        st.prefs.add_recent_logging_channel(&opts.log_channels);
                    }
                    st.prefs
                        .add_recent_item(opts.command.clone(), opts.bottle.clone());
                    let _ = st.prefs.save();
                }
                let cmd_name = opts.command.clone();
                std::thread::spawn(move || {
                    let res = engine
                        .run_command(&b, &opts, false)
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::CommandFinished {
                        command: cmd_name,
                        result: res,
                    });
                });
            }
            UiAction::SaveCommandAsLauncher {
                bottle,
                name,
                command,
                args,
            } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(b) = self.state.borrow().bottle_by_name(&bottle).cloned() else {
                    return;
                };
                std::thread::spawn(move || {
                    let res = engine
                        .save_command_as_launcher(&b, &name, &command, &args, None)
                        .map(|l| format!("Saved launcher '{}' in bottle '{}'.", l.name, b.name))
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Save Command as Launcher".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::InstallIntoBottle(bottle_name) => {
                {
                    let mut st = self.state.borrow_mut();
                    st.route = NavigationRoute::Install;
                    st.install_state.target_bottle_hint = Some(bottle_name.clone());
                    st.install_state.target_bottle =
                        Some(InstallTargetBottle::Existing(bottle_name));
                    st.install_state.selected_app = None;
                }
                self.sync_all_ui(false);
            }
            UiAction::OpenFileDialog => {
                if let Some(path) = pick_open_file(
                    self.mtm,
                    "Open Windows File or CrossOver Archive",
                    &["exe", "msi", "lnk", "cxarchive", "tie", "c4p"],
                    false,
                ) {
                    self.enqueue_action(UiAction::OpenExternalFile(path));
                }
            }
            UiAction::OpenExternalFile(path) => {
                self.handle_external_file(path);
            }
            UiAction::SelectCatalogApp(app) => {
                self.configure_install_for_app(app, None);
                self.sync_all_ui(false);
            }
            UiAction::SelectUnlistedApp => {
                let unknown = self
                    .state
                    .borrow()
                    .catalog
                    .as_ref()
                    .map(|c| c.unknown_app())
                    .unwrap_or_else(fallback_unknown_app);
                self.configure_install_for_app(unknown, None);
                self.sync_all_ui(false);
            }
            UiAction::BackToCatalogBrowse => {
                {
                    let mut st = self.state.borrow_mut();
                    if !st.install_state.is_installing {
                        st.install_state.selected_app = None;
                        st.install_state.install_finished_message = None;
                        st.install_state.install_failed_message = None;
                        st.install_state.progress_logs.clear();
                    }
                }
                self.sync_all_ui(false);
            }
            UiAction::UpdateCatalogSearch(q) => {
                self.state.borrow_mut().install_state.search_query = q;
                self.sync_all_ui(true);
            }
            UiAction::SetInstallerSource(src) => {
                self.state.borrow_mut().install_state.installer_source = src;
                self.sync_all_ui(false);
            }
            UiAction::SetInstallTargetBottle(target) => {
                self.state.borrow_mut().install_state.target_bottle = Some(target);
                self.sync_all_ui(false);
            }
            UiAction::ShowSelectBottleSheet => {
                let st = self.state.borrow();
                self.sheets
                    .show_select_bottle_window(self.mtm, &st, &dispatch);
            }
            UiAction::ShowInstallOptionsSheet => {
                let st = self.state.borrow();
                self.sheets
                    .show_install_options_window(self.mtm, &st, &dispatch);
            }
            UiAction::UpdateInstallOptions {
                extra_env,
                language,
                create_log_file,
                log_channels,
                log_file_path,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.install_state.extra_env = extra_env;
                    st.install_state.language = language;
                    st.install_state.create_log_file = create_log_file;
                    st.install_state.log_channels = log_channels;
                    st.install_state.log_file_path = log_file_path;
                }
                self.sync_all_ui(false);
            }
            UiAction::ToggleInstallDescriptionExpanded => {
                {
                    let mut st = self.state.borrow_mut();
                    st.install_state.description_expanded = !st.install_state.description_expanded;
                }
                self.sync_all_ui(false);
            }
            UiAction::ToggleInstallNotesExpanded => {
                {
                    let mut st = self.state.borrow_mut();
                    st.install_state.notes_expanded = !st.install_state.notes_expanded;
                }
                self.sync_all_ui(false);
            }
            UiAction::StartInstallation => {
                self.start_installation();
            }
            UiAction::CancelInstallation => {
                if let Some(flag) = self.state.borrow().install_state.cancel_flag.clone() {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            UiAction::ShowPreferences => {
                let st = self.state.borrow();
                self.sheets.show_preferences_window(self.mtm, &st, &dispatch);
            }
            UiAction::SavePreferences(new_prefs) => {
                let _ = new_prefs.save();
                {
                    let mut st = self.state.borrow_mut();
                    st.prefs = new_prefs;
                    st.engine_paths =
                        cx_core::EnginePaths::discover(st.prefs.engine_root.as_deref());
                    st.user_paths = UserPaths::from_prefs(&st.prefs);
                }
                self.refresh_bottles_sync();
                self.sync_all_ui(false);
            }
            UiAction::ClearInstallerCache => {
                let cache = self.state.borrow().user_paths.installer_cache_dir.clone();
                match clear_installer_cache(&cache) {
                    Ok(()) => show_alert(
                        self.mtm,
                        "Installer Cache Cleared",
                        "Downloaded installer files have been removed.",
                        false,
                    ),
                    Err(e) => show_alert(
                        self.mtm,
                        "Could Not Clear Cache",
                        &format!("{:#}", e),
                        true,
                    ),
                }
            }
            UiAction::OpenInstallerCacheInFinder => {
                let cache = self.state.borrow().user_paths.installer_cache_dir.clone();
                let _ = std::fs::create_dir_all(&cache);
                let _ = Command::new("open").arg(&cache).spawn();
            }
            UiAction::ShowSubmitRating(name) => {
                let appid = {
                    let st = self.state.borrow();
                    st.bottle_by_name(&name)
                        .and_then(|b| b.creator_appid.clone())
                        .or_else(|| {
                            st.install_state
                                .selected_app
                                .as_ref()
                                .map(|a| a.appid.clone())
                        })
                        .unwrap_or_default()
                };
                self.sheets.extra.show_full_submit_rating_window(
                    self.mtm,
                    &name,
                    &appid,
                    &dispatch,
                );
            }
            UiAction::SubmitRatingOnline {
                appid,
                rating,
                notes,
                email,
                password,
            } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let cx_ver = engine.engine.product_version();
                std::thread::spawn(move || {
                    let res = submit_rating(&appid, rating, &notes, &email, &password, &cx_ver)
                        .map_err(|e| format!("{:#}", e));
                    match res {
                        Ok(msg) => {
                            let _ = tx.send(BackgroundEvent::Toast {
                                title: "Rating Submitted".into(),
                                message: if msg.is_empty() {
                                    "Thank you for submitting your compatibility rating!".into()
                                } else {
                                    msg
                                },
                                is_error: false,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(BackgroundEvent::Toast {
                                title: "Could Not Submit Rating".into(),
                                message: e,
                                is_error: true,
                            });
                        }
                    }
                });
            }
            UiAction::ShowPublishBottleSheet(src) => {
                let st = self.state.borrow();
                self.sheets
                    .extra
                    .show_publish_bottle_window(self.mtm, &src, &st, &dispatch);
            }
            UiAction::ShowUpdatePublishedSheet => {
                let st = self.state.borrow();
                self.sheets
                    .extra
                    .show_update_published_window(self.mtm, &st, &dispatch);
            }
            UiAction::ShowNoBottleSheet(path) => {
                let st = self.state.borrow();
                self.sheets
                    .extra
                    .show_no_bottle_window(self.mtm, &path, &st, &dispatch);
            }
            UiAction::ShowRosettaSheet => {
                self.sheets.extra.show_rosetta_window(self.mtm);
            }
            UiAction::CreateBottleAndRun {
                name,
                template,
                run_path,
            } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                std::thread::spawn(move || {
                    match engine.create_bottle(&name, template, None, &[], &mut |_| {}) {
                        Ok(bottle) => {
                            let opts = RunOptions {
                                bottle: bottle.name.clone(),
                                command: run_path.display().to_string(),
                                use_start: run_path
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .map(|e| e.eq_ignore_ascii_case("lnk"))
                                    .unwrap_or(false),
                                ..Default::default()
                            };
                            let _ = engine.run_command(&bottle, &opts, false);
                            let _ = tx.send(BackgroundEvent::BottleCreated(Ok(bottle)));
                        }
                        Err(e) => {
                            let _ =
                                tx.send(BackgroundEvent::BottleCreated(Err(format!("{:#}", e))));
                        }
                    }
                });
            }
            UiAction::PublishBottle {
                source,
                publish_name,
            } => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(src_bottle) = self.state.borrow().bottle_by_name(&source).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&source, "Publishing…");
                std::thread::spawn(move || {
                    let res = engine
                        .publish_bottle(&src_bottle, &publish_name)
                        .map(|p| format!("Published '{}' to {}.", publish_name, p.display()))
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Publish Bottle".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::UpdatePublishedBottles(names) => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                std::thread::spawn(move || {
                    let res = engine
                        .upgrade_published_bottles(&names)
                        .map(|n| format!("Upgraded {} published bottle(s).", n))
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Upgrade Published Bottles".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::SyncBottleAssociations(name) => {
                let Some((engine, tx)) = self.engine_and_tx() else { return };
                let Some(bottle) = self.state.borrow().bottle_by_name(&name).cloned() else {
                    return;
                };
                self.mark_bottle_busy(&name, "Syncing associations…");
                std::thread::spawn(move || {
                    let res = engine
                        .sync_bottle_associations(&bottle)
                        .map(|list| {
                            format!(
                                "Synced {} file association(s) for '{}'.",
                                list.len(),
                                bottle.name
                            )
                        })
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::BottleOperationDone {
                        title: "Sync File Associations".into(),
                        result: res,
                        select_bottle: None,
                    });
                });
            }
            UiAction::InstallMissingDependencies(bottle_name) => {
                let first_dep = self
                    .state
                    .borrow()
                    .missing_deps_by_bottle
                    .get(&bottle_name)
                    .and_then(|deps| deps.first().cloned());
                if let Some(dep) = first_dep {
                    {
                        let mut st = self.state.borrow_mut();
                        st.route = NavigationRoute::Install;
                        st.install_state.target_bottle_hint = Some(bottle_name.clone());
                    }
                    self.configure_install_for_app(dep, None);
                    self.sync_all_ui(false);
                }
            }
            UiAction::DropFiles {
                paths,
                target_bottle,
            } => {
                for p in paths {
                    self.handle_dropped_path(p, target_bottle.clone());
                }
            }
            UiAction::AddInstallDependency(appid) => {
                {
                    let mut st = self.state.borrow_mut();
                    st.install_state.manual_removed_deps.retain(|d| d != &appid);
                    if !st.install_state.manual_added_deps.contains(&appid) {
                        st.install_state.manual_added_deps.push(appid);
                    }
                }
                self.sync_all_ui(false);
            }
            UiAction::RemoveInstallDependency(appid) => {
                {
                    let mut st = self.state.borrow_mut();
                    st.install_state.manual_added_deps.retain(|d| d != &appid);
                    if !st.install_state.manual_removed_deps.contains(&appid) {
                        st.install_state.manual_removed_deps.push(appid);
                    }
                }
                self.sync_all_ui(false);
            }
            UiAction::RevertInstallDependencies => {
                {
                    let mut st = self.state.borrow_mut();
                    st.install_state.manual_added_deps.clear();
                    st.install_state.manual_removed_deps.clear();
                }
                self.sync_all_ui(false);
            }
            UiAction::UpdateCrossTiesOnline => {
                let st = self.state.borrow();
                let Some(engine_paths) = st.engine_paths.clone() else {
                    return;
                };
                let user_paths = st.user_paths.clone();
                let tx = st.bg_tx.clone();
                drop(st);
                self.state.borrow_mut().catalog_loading = true;
                self.sync_all_ui(false);
                std::thread::spawn(move || {
                    let tie_res = update_crossties(&engine_paths, &user_paths, None);
                    let _ = update_compatdb(&engine_paths, &user_paths);
                    let cat_res = SoftwareCatalog::load(&engine_paths, &user_paths)
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::CatalogLoaded(cat_res));
                    match tie_res {
                        Ok(p) => {
                            let _ = tx.send(BackgroundEvent::Toast {
                                title: "Application Database Updated".into(),
                                message: format!(
                                    "Verified and updated CrossTie database at {}.",
                                    p.display()
                                ),
                                is_error: false,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(BackgroundEvent::Toast {
                                title: "Could Not Update Database".into(),
                                message: format!("{:#}", e),
                                is_error: true,
                            });
                        }
                    }
                });
            }
            UiAction::UpdateCompatDbOnline => {
                let st = self.state.borrow();
                let Some(engine_paths) = st.engine_paths.clone() else {
                    return;
                };
                let user_paths = st.user_paths.clone();
                let tx = st.bg_tx.clone();
                drop(st);
                std::thread::spawn(move || match update_compatdb(&engine_paths, &user_paths) {
                    Ok(p) => {
                        let _ = tx.send(BackgroundEvent::Toast {
                            title: "Compatibility Database Updated".into(),
                            message: format!("Updated {}.", p.display()),
                            is_error: false,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(BackgroundEvent::Toast {
                            title: "CompatDB Update Failed".into(),
                            message: format!("{:#}", e),
                            is_error: true,
                        });
                    }
                });
            }
            UiAction::ShowAbout => {
                let ep = self.state.borrow().engine_paths.clone();
                self.sheets.show_about_window(self.mtm, ep.as_ref());
            }
            UiAction::CheckForUpdates { silent } => {
                let tx = self.state.borrow().bg_tx.clone();
                std::thread::spawn(move || {
                    let res = cx_core::check_github_release(
                        cx_core::GITHUB_REPO,
                        cx_core::CURRENT_VERSION,
                    )
                    .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::UpdateCheckFinished {
                        silent,
                        result: res,
                    });
                });
            }
            UiAction::InstallUpdate(release) => {
                let tx = self.state.borrow().bg_tx.clone();
                std::thread::spawn(move || {
                    let res = cx_core::download_and_install_update(&release)
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(BackgroundEvent::UpdateInstalled(res));
                });
            }
            UiAction::ShowLicense => {
                let ep = self.state.borrow().engine_paths.clone();
                self.sheets.show_license_window(self.mtm, ep.as_ref());
            }
            UiAction::OpenUrl(url) => {
                let _ = Command::new("open").arg(&url).spawn();
            }
            UiAction::FocusSearch => {
                {
                    let mut st = self.state.borrow_mut();
                    st.route = NavigationRoute::Install;
                    st.install_state.selected_app = None;
                }
                self.sync_all_ui(false);
                self.main_window.focus_install_search();
            }
        }
    }

    fn recompute_missing_dependencies(&self) {
        let mut st = self.state.borrow_mut();
        st.missing_deps_by_bottle.clear();
        let Some(cat) = st.catalog.clone() else {
            return;
        };
        let bottles = st.bottles.clone();
        for b in &bottles {
            let missing: Vec<cx_catalog::AppProfile> = AppDetector::find_missing_dependencies(&cat, b)
                .into_iter()
                .cloned()
                .collect();
            if !missing.is_empty() {
                st.missing_deps_by_bottle.insert(b.name.clone(), missing);
            }
        }
    }

    fn handle_dropped_path(&self, path: PathBuf, target_bottle: Option<String>) {
        if let Some(ref b) = target_bottle {
            self.state.borrow_mut().install_state.target_bottle_hint = Some(b.clone());
        }
        if path.is_dir() {
            // Disc / folder AutoPlay matching via CdDetector (cddetector.pyc)
            let matched = self
                .state
                .borrow()
                .catalog
                .as_ref()
                .and_then(|cat| CdDetector::match_directory(cat, &path).into_iter().next().cloned())
                .unwrap_or_else(|| {
                    self.state
                        .borrow()
                        .catalog
                        .as_ref()
                        .map(|c| c.unknown_app())
                        .unwrap_or_else(fallback_unknown_app)
                });
            self.configure_install_for_app(matched, Some(path));
            self.state.borrow_mut().route = NavigationRoute::Install;
            self.sync_all_ui(false);
            return;
        }
        self.handle_external_file(path);
    }

    fn handle_external_file(&self, path: PathBuf) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        match ext.as_str() {
            "cxarchive" => {
                self.enqueue_action(UiAction::ShowRestoreArchiveSheet(Some(path)));
            }
            "tie" | "c4p" => {
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("CrossTie file")
                    .to_string();
                if let Some(eng) = self.state.borrow().engine_paths.clone() {
                    match taste_c4p(&path, &eng) {
                        CrossTieTrust::TrustedBuiltin | CrossTieTrust::TrustedSigned => {}
                        CrossTieTrust::Untrusted => {
                            if !show_untrusted_crosstie_alert(self.mtm, &fname) {
                                return;
                            }
                        }
                        CrossTieTrust::Invalid(reason) => {
                            show_alert(
                                self.mtm,
                                "Invalid File",
                                &format!("{} is not a valid CrossTie file: {}", fname, reason),
                                true,
                            );
                            return;
                        }
                    }
                }
                match cx_catalog::parse_tie_file(&path) {
                    Ok(db) => {
                        if let Some(app) = db.apps.into_iter().next() {
                            self.configure_install_for_app(app, None);
                            self.state.borrow_mut().route = NavigationRoute::Install;
                            self.sync_all_ui(false);
                        }
                    }
                    Err(e) => show_alert(
                        self.mtm,
                        "Invalid CrossTie File",
                        &format!("Could not parse {}: {:#}", path.display(), e),
                        true,
                    ),
                }
            }
            "lnk" => {
                if let Some(b) = self.state.borrow().default_or_first_bottle().cloned() {
                    let opts = RunOptions {
                        bottle: b.name,
                        command: path.display().to_string(),
                        use_start: true,
                        ..Default::default()
                    };
                    self.enqueue_action(UiAction::ExecuteRunCommand(opts));
                } else {
                    self.enqueue_action(UiAction::ShowNoBottleSheet(path));
                }
            }
            "exe" | "msi" | "msp" | "msu" => {
                let install_exe = self.state.borrow().prefs.install_exe_files;
                if install_exe || ext == "msi" {
                    let matched = self
                        .state
                        .borrow()
                        .catalog
                        .as_ref()
                        .and_then(|c| c.match_installer_file(&path).into_iter().next().cloned())
                        .unwrap_or_else(|| {
                            self.state
                                .borrow()
                                .catalog
                                .as_ref()
                                .map(|c| c.unknown_app())
                                .unwrap_or_else(fallback_unknown_app)
                        });
                    self.configure_install_for_app(matched, Some(path));
                    self.state.borrow_mut().route = NavigationRoute::Install;
                    self.sync_all_ui(false);
                } else if let Some(b) = self.state.borrow().default_or_first_bottle().cloned() {
                    let opts = RunOptions {
                        bottle: b.name,
                        command: path.display().to_string(),
                        use_start: false,
                        ..Default::default()
                    };
                    self.enqueue_action(UiAction::ExecuteRunCommand(opts));
                } else {
                    self.enqueue_action(UiAction::ShowNoBottleSheet(path));
                }
            }
            _ => {
                if let Some(b) = self.state.borrow().default_or_first_bottle().cloned() {
                    let opts = RunOptions {
                        bottle: b.name,
                        command: path.display().to_string(),
                        use_start: true,
                        ..Default::default()
                    };
                    self.enqueue_action(UiAction::ExecuteRunCommand(opts));
                }
            }
        }
    }

    fn configure_install_for_app(&self, app: cx_catalog::AppProfile, local_file: Option<PathBuf>) {
        let mut st = self.state.borrow_mut();
        let source = if let Some(file) = local_file {
            InstallerSourceChoice::LocalFile(file)
        } else if let Some(ref url) = app.download_url64.as_ref().or(app.download_url.as_ref()) {
            InstallerSourceChoice::AutoDownload((*url).clone())
        } else if let Some(ref sid) = app.steam_id {
            InstallerSourceChoice::Steam(sid.clone())
        } else {
            InstallerSourceChoice::Unselected
        };

        let target_bottle = if let Some(ref hint) = st.install_state.target_bottle_hint {
            InstallTargetBottle::Existing(hint.clone())
        } else {
            let tpl = app.preferred_template(st.prefs.enable_32bit_bottles);
            let base_name = if app.is_unknown_app {
                "Untitled Bottle".to_string()
            } else {
                sanitize_bottle_name(&app.name)
            };
            let unique_name = unique_bottle_name(&base_name, &st.bottles);
            InstallTargetBottle::New {
                name: unique_name,
                template: tpl,
            }
        };

        st.install_state.selected_app = Some(app);
        st.install_state.installer_source = source;
        st.install_state.target_bottle = Some(target_bottle);
        st.install_state.description_expanded = false;
        st.install_state.notes_expanded = false;
        st.install_state.progress_fraction = 0.0;
        st.install_state.progress_step_text.clear();
        st.install_state.progress_logs.clear();
        st.install_state.install_finished_message = None;
        st.install_state.install_failed_message = None;
    }

    fn start_installation(&self) {
        let (engine, catalog_opt, req, bottle_name, tx, cancel) = {
            let mut st = self.state.borrow_mut();
            if st.install_state.is_installing {
                return;
            }
            let Some(app) = st.install_state.selected_app.clone() else {
                return;
            };
            let Some(engine) = st.make_engine() else {
                drop(st);
                show_alert(
                    self.mtm,
                    "Wine Engine Not Found",
                    "Configure a valid CrossOver Wine engine path in Preferences → System Integration.",
                    true,
                );
                return;
            };
            let source = match &st.install_state.installer_source {
                InstallerSourceChoice::AutoDownload(u) => InstallerSource::AutoDownload(u.clone()),
                InstallerSourceChoice::Steam(id) => InstallerSource::Steam(id.clone()),
                InstallerSourceChoice::LocalFile(p) => InstallerSource::LocalFile(p.clone()),
                InstallerSourceChoice::Unselected => {
                    drop(st);
                    if let Some(p) = pick_open_file(
                        self.mtm,
                        "Pick Installer File",
                        &["exe", "msi", "msp", "msu", "zip", "cab", "gz", "tar"],
                        false,
                    ) {
                        self.state.borrow_mut().install_state.installer_source =
                            InstallerSourceChoice::LocalFile(p);
                        self.sync_all_ui(false);
                        self.enqueue_action(UiAction::StartInstallation);
                    }
                    return;
                }
            };
            let (target_bottle, bottle_name) = match st.install_state.target_bottle.clone() {
                Some(InstallTargetBottle::Existing(n)) => {
                    (TargetBottleChoice::Existing(n.clone()), n)
                }
                Some(InstallTargetBottle::New { name, template }) => (
                    TargetBottleChoice::New {
                        name: name.clone(),
                        template,
                    },
                    name,
                ),
                None => {
                    let tpl = app.preferred_template(st.prefs.enable_32bit_bottles);
                    let n = unique_bottle_name(&sanitize_bottle_name(&app.name), &st.bottles);
                    (
                        TargetBottleChoice::New {
                            name: n.clone(),
                            template: tpl,
                        },
                        n,
                    )
                }
            };
            let cancel = Arc::new(AtomicBool::new(false));
            st.install_state.is_installing = true;
            st.install_state.cancel_flag = Some(cancel.clone());
            st.install_state.progress_fraction = 0.02;
            st.install_state.progress_step_text = "Preparing installation…".into();
            st.install_state.progress_logs.clear();
            st.install_state.install_finished_message = None;
            st.install_state.install_failed_message = None;

            let req = InstallRequest {
                app,
                source,
                target_bottle,
                extra_env: parse_env_string(&st.install_state.extra_env),
                create_log_file: st.install_state.create_log_file,
                log_channels: st.install_state.log_channels.clone(),
                log_file_path: st.install_state.log_file_path.clone(),
            };
            (
                engine,
                st.catalog.clone(),
                req,
                bottle_name,
                st.bg_tx.clone(),
                cancel,
            )
        };

        self.sync_all_ui(false);

        std::thread::spawn(move || {
            let fallback_cat = SoftwareCatalog::from_database(
                cx_catalog::TieDatabase {
                    highlighted_mac_appids: Vec::new(),
                    apps: Vec::new(),
                    autorun_appid: None,
                    revoked_ranges: Vec::new(),
                },
                Some(fallback_unknown_app()),
            );
            let cat = catalog_opt.as_ref().unwrap_or(&fallback_cat);
            let tx_prog = tx.clone();
            let res = execute_install(&engine, cat, &req, cancel, |p| {
                let _ = tx_prog.send(BackgroundEvent::InstallProgress {
                    fraction: p.fraction,
                    step_text: p.step_text,
                    log_line: p.log_line,
                });
            })
            .map_err(|e| format!("{:#}", e));
            let _ = tx.send(BackgroundEvent::InstallFinished {
                bottle_name,
                result: res,
            });
        });
    }

    fn engine_and_tx(
        &self,
    ) -> Option<(cx_engine::WineEngine, std::sync::mpsc::Sender<BackgroundEvent>)> {
        let st = self.state.borrow();
        let eng = st.make_engine()?;
        Some((eng, st.bg_tx.clone()))
    }

    fn mark_bottle_busy(&self, name: &str, status: &str) {
        {
            let mut st = self.state.borrow_mut();
            if let Some(b) = st.bottles.iter_mut().find(|b| b.name == name) {
                b.is_busy = true;
                b.status = status.to_string();
            }
        }
        self.sync_all_ui(false);
    }

    fn build_dock_menu(&self) -> Retained<NSMenu> {
        self.dock_bag.clear();
        let menu = NSMenu::initWithTitle(NSMenu::alloc(self.mtm), &ns_str("Programs"));
        let dispatch = self.dispatcher();
        let launchers = self.state.borrow().all_home_launchers();
        if launchers.is_empty() {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(self.mtm),
                    &ns_str("No Installed Applications"),
                    None,
                    &ns_str(""),
                )
            };
            item.setEnabled(false);
            menu.addItem(&item);
        } else {
            for entry in launchers.into_iter().take(20) {
                let title = format!("{} ({})", entry.name, entry.bottle_name);
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(self.mtm),
                        &ns_str(&title),
                        None,
                        &ns_str(""),
                    )
                };
                let d = dispatch.clone();
                let bname = entry.bottle_name.clone();
                self.dock_bag.bind_menu_item(&item, move || {
                    d(UiAction::LaunchEntry {
                        bottle: bname.clone(),
                        entry: entry.clone(),
                    });
                });
                menu.addItem(&item);
            }
        }
        menu
    }

    fn handle_should_terminate(&self) -> NSApplicationTerminateReply {
        let running: Vec<String> = self
            .state
            .borrow()
            .running_bottles()
            .into_iter()
            .map(|b| b.name.clone())
            .collect();
        if running.is_empty() {
            return NSApplicationTerminateReply::TerminateNow;
        }
        match show_shutdown_dialog(self.mtm, &running) {
            ShutdownChoice::Cancel => NSApplicationTerminateReply::TerminateCancel,
            ShutdownChoice::ForceQuit => {
                if let Some(engine) = self.state.borrow().make_engine() {
                    let bottles = self.state.borrow().bottles.clone();
                    for b in bottles.iter().filter(|b| b.is_running) {
                        let _ = engine.force_quit_bottle(b);
                    }
                }
                NSApplicationTerminateReply::TerminateNow
            }
            ShutdownChoice::WaitAndQuit => {
                if let Some(engine) = self.state.borrow().make_engine() {
                    let bottles = self.state.borrow().bottles.clone();
                    for b in bottles.iter().filter(|b| b.is_running) {
                        let _ = engine.quit_bottle(b);
                    }
                }
                NSApplicationTerminateReply::TerminateNow
            }
        }
    }
}

fn sanitize_bottle_name(raw: &str) -> String {
    const FORBIDDEN: &[char] = &['\\', '/', '*', '?', ':', '|', '<', '>', '"', '\'', '{', '}'];
    let cleaned: String = raw
        .chars()
        .map(|c| if FORBIDDEN.contains(&c) { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        "Windows Bottle".to_string()
    } else {
        trimmed.to_string()
    }
}

fn unique_bottle_name(base: &str, existing: &[cx_core::BottleInfo]) -> String {
    if !existing
        .iter()
        .any(|b| b.name.eq_ignore_ascii_case(base))
    {
        return base.to_string();
    }
    for i in 2..=999 {
        let candidate = format!("{} {}", base, i);
        if !existing
            .iter()
            .any(|b| b.name.eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
    }
    format!("{}-new", base)
}

fn fallback_unknown_app() -> cx_catalog::AppProfile {
    cx_catalog::AppProfile {
        appid: "com.codeweavers.unknown".into(),
        name: "Unlisted Application".into(),
        localized_names: Vec::new(),
        description: "Install any Windows application using your own installer file.".into(),
        categories: Vec::new(),
        flags: vec!["application".into()],
        medal: None,
        bottle_templates: vec!["win10_64".into(), "win11_64".into()],
        steam_id: None,
        download_url: None,
        download_url64: None,
        download_page_url: None,
        download_globs: Vec::new(),
        cd_globs: Vec::new(),
        cd_patterns: Vec::new(),
        installed_key_patterns: Vec::new(),
        installed_display_patterns: Vec::new(),
        installed_registry_globs: Vec::new(),
        installed_file_globs: Vec::new(),
        install_profile: cx_catalog::InstallProfile {
            post_install_reboot: true,
            ..Default::default()
        },
        source_file: None,
        is_unknown_app: true,
    }
}

// ---------------------------------------------------------------------------
// NSApplicationDelegate
// ---------------------------------------------------------------------------

struct CxAppDelegateIvars {
    controller: RefCell<Option<Rc<AppController>>>,
    cli_files: RefCell<Vec<PathBuf>>,
    screenshot_dir: RefCell<Option<PathBuf>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CxAppDelegateIvars]
    struct CxAppDelegate;

    unsafe impl NSObjectProtocol for CxAppDelegate {}

    unsafe impl NSApplicationDelegate for CxAppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn application_did_finish_launching(&self, _notification: &NSNotification) {
            let mtm = MainThreadMarker::from(self);
            let ctrl = AppController::new(mtm);
            if let Some(dir) = self.ivars().screenshot_dir.borrow_mut().take() {
                *ctrl.screenshot_out_dir.borrow_mut() = Some(dir);
            }
            let files = std::mem::take(&mut *self.ivars().cli_files.borrow_mut());
            ctrl.start(files);
            ctrl.start_event_timer();
            *self.ivars().controller.borrow_mut() = Some(ctrl);

            let app = NSApplication::sharedApplication(mtm);
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn application_should_handle_reopen(
            &self,
            _sender: &NSApplication,
            has_visible_windows: bool,
        ) -> bool {
            if !has_visible_windows {
                if let Some(ctrl) = self.ivars().controller.borrow().as_ref() {
                    ctrl.main_window.show();
                }
            }
            true
        }

        #[unsafe(method(application:openFiles:))]
        fn application_open_files(&self, _sender: &NSApplication, filenames: &NSArray<NSString>) {
            if let Some(ctrl) = self.ivars().controller.borrow().as_ref() {
                for name in filenames.iter() {
                    let p = PathBuf::from(name.to_string());
                    ctrl.enqueue_action(UiAction::OpenExternalFile(p));
                }
            } else {
                let mut cli = self.ivars().cli_files.borrow_mut();
                for name in filenames.iter() {
                    cli.push(PathBuf::from(name.to_string()));
                }
            }
        }

        #[unsafe(method(applicationDockMenu:))]
        fn application_dock_menu(&self, _sender: &NSApplication) -> *mut NSMenu {
            if let Some(ctrl) = self.ivars().controller.borrow().as_ref() {
                let menu = ctrl.build_dock_menu();
                return Retained::autorelease_return(menu);
            }
            std::ptr::null_mut()
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn application_should_terminate(
            &self,
            _sender: &NSApplication,
        ) -> NSApplicationTerminateReply {
            if let Some(ctrl) = self.ivars().controller.borrow().as_ref() {
                return ctrl.handle_should_terminate();
            }
            NSApplicationTerminateReply::TerminateNow
        }
    }
);

impl CxAppDelegate {
    fn new(
        mtm: MainThreadMarker,
        cli_files: Vec<PathBuf>,
        screenshot_dir: Option<PathBuf>,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(CxAppDelegateIvars {
            controller: RefCell::new(None),
            cli_files: RefCell::new(cli_files),
            screenshot_dir: RefCell::new(screenshot_dir),
        });
        unsafe { msg_send![super(this), init] }
    }
}

fn snapshot_window(window: &objc2_app_kit::NSWindow, dest: &Path) {
    let Some(content) = window.contentView() else {
        return;
    };
    let target_view = unsafe { content.superview() }.unwrap_or(content);
    target_view.layoutSubtreeIfNeeded();
    window.displayIfNeeded();
    let bounds = target_view.bounds();
    let Some(rep) = target_view.bitmapImageRepForCachingDisplayInRect(bounds) else {
        return;
    };
    target_view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    let props = NSDictionary::new();
    if let Some(png_data) = unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props)
    } {
        let bytes = unsafe { png_data.as_bytes_unchecked() };
        let _ = std::fs::write(dest, bytes);
    }
}

fn read_bundle_launcher_metadata() -> Option<(String, String, bool)> {
    let exe = std::env::current_exe().ok()?;
    let info_plist = exe.parent()?.parent()?.join("Info.plist");
    if !info_plist.is_file() {
        return None;
    }
    let val = plist::Value::from_file(&info_plist).ok()?;
    let dict = val.as_dictionary()?;
    let bottle = dict.get("CXLauncherBottle")?.as_string()?.to_string();
    let entry = dict.get("CXLauncherEntry")?.as_string()?.to_string();
    let boot_cx = dict
        .get("CXLauncherBootCrossOver")
        .and_then(|v| v.as_boolean())
        .unwrap_or(true);
    Some((bottle, entry, boot_cx))
}

fn run_standalone_launcher(bottle_name: &str, entry_key: &str, boot_crossover: bool) {
    // Handshake with WindowServer/LaunchServices immediately so macOS Dock stops bouncing
    // and never displays "Running in Background" after we exit.
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        app.finishLaunching();
    }

    let prefs = cx_core::AppPreferences::load();
    let Some(engine) = cx_engine::WineEngine::discover(&prefs) else {
        eprintln!("CrossOver Rust: Wine engine not found");
        return;
    };

    if boot_crossover {
        // Open the main CrossOver.app in the background (never re-opening our own launcher bundle!)
        let cx_app = cx_core::paths::home_dir()
            .map(|h| h.join("Applications/CrossOver.app"))
            .filter(|p| p.is_dir())
            .or_else(|| {
                let sys = PathBuf::from("/Applications/CrossOver.app");
                sys.is_dir().then_some(sys)
            });
        if let Some(app_bundle) = cx_app {
            let _ = Command::new("/usr/bin/open")
                .arg("-g")
                .arg(app_bundle)
                .spawn();
        }
    }

    let bottles = engine.list_bottles(&prefs);
    let Some(bottle) = bottles.iter().find(|b| b.name == bottle_name) else {
        eprintln!("CrossOver Rust: bottle '{}' not found", bottle_name);
        return;
    };

    if let Some(entry) = bottle.launchers.iter().find(|l| {
        l.raw_path == entry_key
            || l.shortcut_path == entry_key
            || l.command == entry_key
            || l.name.eq_ignore_ascii_case(entry_key)
    }) {
        let _ = engine.launch_entry(bottle, entry, None);
    } else if !entry_key.is_empty() {
        let opts = RunOptions {
            bottle: bottle.name.clone(),
            command: entry_key.to_string(),
            use_start: entry_key.to_lowercase().ends_with(".lnk"),
            ..Default::default()
        };
        let _ = engine.run_command(bottle, &opts, false);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("CrossOver Rust {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    // Standalone per-app `.app` launcher mode via bundle Info.plist (genuine Mach-O `.app`)
    if let Some((bottle_name, entry_key, boot_crossover)) = read_bundle_launcher_metadata() {
        run_standalone_launcher(&bottle_name, &entry_key, boot_crossover);
        return;
    }

    // Standalone per-app `.app` launcher mode via CLI:
    //   CrossOver --run-launcher "<bottle>" "<entry_key>" [--boot-crossover]
    if let Some(pos) = args.iter().position(|a| a == "--run-launcher") {
        let bottle_name = args.get(pos + 1).cloned().unwrap_or_default();
        let entry_key = args.get(pos + 2).cloned().unwrap_or_default();
        let boot_crossover = args.iter().any(|a| a == "--boot-crossover");
        run_standalone_launcher(&bottle_name, &entry_key, boot_crossover);
        return;
    }

    let screenshot_dir = args
        .iter()
        .position(|a| a == "--capture-screenshots")
        .and_then(|pos| args.get(pos + 1))
        .map(PathBuf::from);

    let cli_files: Vec<PathBuf> = args
        .into_iter()
        .filter(|a| !a.starts_with('-'))
        .map(PathBuf::from)
        .filter(|p| {
            screenshot_dir.as_ref().map(|d| d != p).unwrap_or(true) && Path::new(p).exists()
        })
        .collect();

    let mtm = MainThreadMarker::new().expect("CrossOver must run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    let delegate = CxAppDelegate::new(mtm, cli_files, screenshot_dir);
    let delegate_proto = ProtocolObject::from_ref(&*delegate);
    app.setDelegate(Some(delegate_proto));

    app.run();
}
