#![allow(dead_code)]

use std::rc::Rc;

use cx_core::{BottleInfo, GraphicsBackend, RecentItem, VulkanBackend};
use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{sel, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSMenu,
    NSMenuItem,
};
use objc2_foundation::MainThreadMarker;

use crate::theme::ns_str;
use crate::widgets::RetainBag;

/// Every application-level command dispatched by the native macOS menu bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    // CrossOver (App) menu
    About,
    CheckForUpdates,
    OpenPreferences,

    // File menu
    OpenFile,
    OpenRecent { path: String, bottle: String },
    ClearRecent,

    // Edit menu
    FocusSearch,

    // Bottle menu
    NewBottle,
    InstallIntoBottle,
    RunCommand,
    OpenShell,
    ToggleDefaultBottle,
    ToggleHighResolution,
    SetGraphicsBackend(GraphicsBackend),
    SetVulkanBackend(VulkanBackend),
    ToggleDlss,
    ToggleMsync,
    TogglePreview,
    OpenCDrive,
    RebuildBottle,
    SimulateReboot,
    KillAllProcesses,
    ExportBottleArchive,
    ImportBottleArchive,
    PublishBottle,
    UpdatePublishedBottles,
    DuplicateBottle,
    RenameBottle,
    DeleteBottle,
    RefreshBottles,
    RepairBottles,

    // Configure menu
    ShowInstallView,
    ShowHomeView,
    OpenWineCfg,
    OpenGameControllers,
    OpenTaskManager,
    OpenInternetSettings,
    OpenOptiScalerManager,
    OpenCustomEnginesManager,
    SyncAssociations,
    UpdateCrossTies,
    ViewLogs,

    // Window menu
    ShowMainWindow,

    // Help menu
    OpenHelp,
    OpenCompatibilityDatabase,
    OpenSupport,
    OpenReleaseNotes,
    OpenLicenses,
}

/// Native 7-menu CrossOver macOS `MainMenu` controller.
pub struct MenuBar {
    pub main_menu: Retained<NSMenu>,
    recent_menu: Retained<NSMenu>,
    recent_bag: RetainBag,
    bag: RetainBag,
    on_action: Rc<dyn Fn(MenuAction)>,

    // Bottle-specific items toggled on/off based on whether a bottle is selected
    bottle_dependent_items: Vec<Retained<NSMenuItem>>,
    item_publish: Retained<NSMenuItem>,

    // Bottle -> Settings checkable items
    item_default_bottle: Retained<NSMenuItem>,
    item_high_resolution: Retained<NSMenuItem>,
    item_gfx_auto: Retained<NSMenuItem>,
    item_gfx_d3dmetal: Retained<NSMenuItem>,
    item_gfx_dxmt: Retained<NSMenuItem>,
    item_gfx_dxvk: Retained<NSMenuItem>,
    item_gfx_wine: Retained<NSMenuItem>,
    item_vk_moltenvk: Retained<NSMenuItem>,
    item_vk_mtlvk: Retained<NSMenuItem>,
    item_dlss: Retained<NSMenuItem>,
    item_msync: Retained<NSMenuItem>,
    item_preview: Retained<NSMenuItem>,
}

impl MenuBar {
    /// Build the complete 7-menu CrossOver `MainMenu` and install it on `NSApplication`.
    pub fn install(mtm: MainThreadMarker, on_action: Rc<dyn Fn(MenuAction)>) -> Self {
        let bag = RetainBag::new();
        let main_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("MainMenu"));

        // ===================================================================
        // 1. CrossOver (Application Menu)
        // ===================================================================
        let app_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("CrossOver"));
        app_menu.addItem(&action_item(
            mtm,
            "About CrossOver",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::About,
        ));
        app_menu.addItem(&action_item(
            mtm,
            "Check for Updates…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::CheckForUpdates,
        ));
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        app_menu.addItem(&action_item(
            mtm,
            "Settings…",
            ",",
            NSEventModifierFlags::Command,
            &bag,
            &on_action,
            MenuAction::OpenPreferences,
        ));
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));

        let services_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Services"));
        let services_item = submenu_holder(mtm, "Services", &services_menu);
        app_menu.addItem(&services_item);

        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        app_menu.addItem(&selector_item(
            mtm,
            "Hide CrossOver",
            sel!(hide:),
            "h",
            NSEventModifierFlags::Command,
        ));
        app_menu.addItem(&selector_item(
            mtm,
            "Hide Others",
            sel!(hideOtherApplications:),
            "h",
            NSEventModifierFlags::Option | NSEventModifierFlags::Command,
        ));
        app_menu.addItem(&selector_item(
            mtm,
            "Show All",
            sel!(unhideAllApplications:),
            "",
            NSEventModifierFlags::empty(),
        ));
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        app_menu.addItem(&selector_item(
            mtm,
            "Quit CrossOver",
            sel!(terminate:),
            "q",
            NSEventModifierFlags::Command,
        ));
        main_menu.addItem(&submenu_holder(mtm, "CrossOver", &app_menu));

        // ===================================================================
        // 2. File Menu
        // ===================================================================
        let file_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("File"));
        file_menu.addItem(&action_item(
            mtm,
            "Open…",
            "o",
            NSEventModifierFlags::Command,
            &bag,
            &on_action,
            MenuAction::OpenFile,
        ));

        let recent_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Open Recent"));
        recent_menu.setAutoenablesItems(false);
        let clear_recent = action_item(
            mtm,
            "Clear Menu",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ClearRecent,
        );
        clear_recent.setEnabled(false);
        recent_menu.addItem(&clear_recent);
        file_menu.addItem(&submenu_holder(mtm, "Open Recent", &recent_menu));
        main_menu.addItem(&submenu_holder(mtm, "File", &file_menu));

        // ===================================================================
        // 3. Edit Menu
        // ===================================================================
        let edit_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Edit"));
        edit_menu.addItem(&selector_item(
            mtm,
            "Undo",
            sel!(undo:),
            "z",
            NSEventModifierFlags::Command,
        ));
        edit_menu.addItem(&selector_item(
            mtm,
            "Redo",
            sel!(redo:),
            "z",
            NSEventModifierFlags::Shift | NSEventModifierFlags::Command,
        ));
        edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
        edit_menu.addItem(&selector_item(
            mtm,
            "Cut",
            sel!(cut:),
            "x",
            NSEventModifierFlags::Command,
        ));
        edit_menu.addItem(&selector_item(
            mtm,
            "Copy",
            sel!(copy:),
            "c",
            NSEventModifierFlags::Command,
        ));
        edit_menu.addItem(&selector_item(
            mtm,
            "Paste",
            sel!(paste:),
            "v",
            NSEventModifierFlags::Command,
        ));
        edit_menu.addItem(&selector_item(
            mtm,
            "Delete",
            sel!(delete:),
            "",
            NSEventModifierFlags::empty(),
        ));
        edit_menu.addItem(&selector_item(
            mtm,
            "Select All",
            sel!(selectAll:),
            "a",
            NSEventModifierFlags::Command,
        ));
        edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
        edit_menu.addItem(&action_item(
            mtm,
            "Search…",
            "f",
            NSEventModifierFlags::Option | NSEventModifierFlags::Command,
            &bag,
            &on_action,
            MenuAction::FocusSearch,
        ));
        main_menu.addItem(&submenu_holder(mtm, "Edit", &edit_menu));

        // ===================================================================
        // 4. Bottle Menu
        // ===================================================================
        let bottle_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Bottle"));
        bottle_menu.setAutoenablesItems(false);

        let mut bottle_dependent_items: Vec<Retained<NSMenuItem>> = Vec::new();

        bottle_menu.addItem(&action_item(
            mtm,
            "New Bottle…",
            "n",
            NSEventModifierFlags::Command,
            &bag,
            &on_action,
            MenuAction::NewBottle,
        ));

        let item_install_into = action_item(
            mtm,
            "Install Software into Bottle…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::InstallIntoBottle,
        );
        bottle_menu.addItem(&item_install_into);
        bottle_dependent_items.push(item_install_into);

        let item_run_cmd = action_item(
            mtm,
            "Run Command…",
            "r",
            NSEventModifierFlags::Command,
            &bag,
            &on_action,
            MenuAction::RunCommand,
        );
        bottle_menu.addItem(&item_run_cmd);
        bottle_dependent_items.push(item_run_cmd);

        // Alternate Option-key item for Run Command…
        let item_open_shell = action_item(
            mtm,
            "Open Shell",
            "r",
            NSEventModifierFlags::Option | NSEventModifierFlags::Command,
            &bag,
            &on_action,
            MenuAction::OpenShell,
        );
        item_open_shell.setAlternate(true);
        bottle_menu.addItem(&item_open_shell);
        bottle_dependent_items.push(item_open_shell);

        bottle_menu.addItem(&NSMenuItem::separatorItem(mtm));

        // Bottle -> Settings submenu
        let settings_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Settings"));
        settings_menu.setAutoenablesItems(false);

        let item_default_bottle = action_item(
            mtm,
            "Default Bottle",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ToggleDefaultBottle,
        );
        let item_high_resolution = action_item(
            mtm,
            "High Resolution Mode",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ToggleHighResolution,
        );
        settings_menu.addItem(&item_default_bottle);
        settings_menu.addItem(&item_high_resolution);
        settings_menu.addItem(&NSMenuItem::separatorItem(mtm));

        let item_gfx_auto = action_item(
            mtm,
            "Automatic",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::SetGraphicsBackend(GraphicsBackend::Auto),
        );
        let item_gfx_d3dmetal = action_item(
            mtm,
            "D3DMetal",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::SetGraphicsBackend(GraphicsBackend::D3DMetal),
        );
        let item_gfx_dxmt = action_item(
            mtm,
            "DXMT",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::SetGraphicsBackend(GraphicsBackend::Dxmt),
        );
        let item_gfx_dxvk = action_item(
            mtm,
            "DXVK",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::SetGraphicsBackend(GraphicsBackend::Dxvk),
        );
        let item_gfx_wine = action_item(
            mtm,
            "Wine",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::SetGraphicsBackend(GraphicsBackend::Wine),
        );
        settings_menu.addItem(&item_gfx_auto);
        settings_menu.addItem(&item_gfx_d3dmetal);
        settings_menu.addItem(&item_gfx_dxmt);
        settings_menu.addItem(&item_gfx_dxvk);
        settings_menu.addItem(&item_gfx_wine);
        settings_menu.addItem(&NSMenuItem::separatorItem(mtm));

        let item_vk_moltenvk = action_item(
            mtm,
            "MoltenVK",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::SetVulkanBackend(VulkanBackend::MoltenVk),
        );
        let item_vk_mtlvk = action_item(
            mtm,
            "MTLVK",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::SetVulkanBackend(VulkanBackend::MtlVk),
        );
        settings_menu.addItem(&item_vk_moltenvk);
        settings_menu.addItem(&item_vk_mtlvk);
        settings_menu.addItem(&NSMenuItem::separatorItem(mtm));

        let item_dlss = action_item(
            mtm,
            "DLSS",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ToggleDlss,
        );
        let item_msync = action_item(
            mtm,
            "MSync",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ToggleMsync,
        );
        let item_preview = action_item(
            mtm,
            "CrossOver Preview",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::TogglePreview,
        );
        settings_menu.addItem(&item_dlss);
        settings_menu.addItem(&item_msync);
        settings_menu.addItem(&item_preview);

        let settings_holder = submenu_holder(mtm, "Settings", &settings_menu);
        bottle_menu.addItem(&settings_holder);
        bottle_dependent_items.push(settings_holder);

        let item_open_c = action_item(
            mtm,
            "Open C: Drive",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenCDrive,
        );
        bottle_menu.addItem(&item_open_c);
        bottle_dependent_items.push(item_open_c);

        let item_rebuild = action_item(
            mtm,
            "Rebuild Bottle",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::RebuildBottle,
        );
        bottle_menu.addItem(&item_rebuild);
        bottle_dependent_items.push(item_rebuild);

        let item_reboot = action_item(
            mtm,
            "Simulate Reboot",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::SimulateReboot,
        );
        bottle_menu.addItem(&item_reboot);
        bottle_dependent_items.push(item_reboot);

        let item_kill = action_item(
            mtm,
            "Kill All Processes",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::KillAllProcesses,
        );
        bottle_menu.addItem(&item_kill);
        bottle_dependent_items.push(item_kill);

        bottle_menu.addItem(&NSMenuItem::separatorItem(mtm));

        let item_export = action_item(
            mtm,
            "Export Bottle to Archive…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ExportBottleArchive,
        );
        bottle_menu.addItem(&item_export);
        bottle_dependent_items.push(item_export);

        bottle_menu.addItem(&action_item(
            mtm,
            "Import Bottle Archive…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ImportBottleArchive,
        ));

        let item_publish = action_item(
            mtm,
            "Publish Bottle…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::PublishBottle,
        );
        bottle_menu.addItem(&item_publish);

        bottle_menu.addItem(&action_item(
            mtm,
            "Update Published Bottle…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::UpdatePublishedBottles,
        ));

        let item_duplicate = action_item(
            mtm,
            "Duplicate Bottle…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::DuplicateBottle,
        );
        bottle_menu.addItem(&item_duplicate);
        bottle_dependent_items.push(item_duplicate);

        let item_rename = action_item(
            mtm,
            "Rename Bottle…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::RenameBottle,
        );
        bottle_menu.addItem(&item_rename);
        bottle_dependent_items.push(item_rename);

        let item_delete = action_item(
            mtm,
            "Delete Bottle…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::DeleteBottle,
        );
        bottle_menu.addItem(&item_delete);
        bottle_dependent_items.push(item_delete);

        bottle_menu.addItem(&NSMenuItem::separatorItem(mtm));

        bottle_menu.addItem(&action_item(
            mtm,
            "Refresh Bottles",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::RefreshBottles,
        ));

        // Alternate Option-key item for Refresh Bottles
        let item_repair = action_item(
            mtm,
            "Repair Bottles",
            "",
            NSEventModifierFlags::Option,
            &bag,
            &on_action,
            MenuAction::RepairBottles,
        );
        item_repair.setAlternate(true);
        bottle_menu.addItem(&item_repair);

        main_menu.addItem(&submenu_holder(mtm, "Bottle", &bottle_menu));

        // ===================================================================
        // 5. Configure Menu
        // ===================================================================
        let configure_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Configure"));
        configure_menu.setAutoenablesItems(false);

        configure_menu.addItem(&action_item(
            mtm,
            "Install Software…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ShowInstallView,
        ));
        configure_menu.addItem(&action_item(
            mtm,
            "Manage Bottles…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ShowHomeView,
        ));
        configure_menu.addItem(&action_item(
            mtm,
            "Manage Custom Engines…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenCustomEnginesManager,
        ));
        configure_menu.addItem(&action_item(
            mtm,
            "FSR 4.1 / OptiScaler…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenOptiScalerManager,
        ));
        configure_menu.addItem(&NSMenuItem::separatorItem(mtm));

        let item_winecfg = action_item(
            mtm,
            "Wine Configuration…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenWineCfg,
        );
        configure_menu.addItem(&item_winecfg);
        bottle_dependent_items.push(item_winecfg);

        let item_game_ctrl = action_item(
            mtm,
            "Game Controllers…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenGameControllers,
        );
        configure_menu.addItem(&item_game_ctrl);
        bottle_dependent_items.push(item_game_ctrl);

        let item_taskmgr = action_item(
            mtm,
            "Task Manager…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenTaskManager,
        );
        configure_menu.addItem(&item_taskmgr);
        bottle_dependent_items.push(item_taskmgr);

        let item_inet = action_item(
            mtm,
            "Internet Settings…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenInternetSettings,
        );
        configure_menu.addItem(&item_inet);
        bottle_dependent_items.push(item_inet);

        configure_menu.addItem(&NSMenuItem::separatorItem(mtm));
        configure_menu.addItem(&action_item(
            mtm,
            "Sync File Associations",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::SyncAssociations,
        ));
        configure_menu.addItem(&action_item(
            mtm,
            "Update Application Database",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::UpdateCrossTies,
        ));
        configure_menu.addItem(&action_item(
            mtm,
            "View Logs…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::ViewLogs,
        ));
        main_menu.addItem(&submenu_holder(mtm, "Configure", &configure_menu));

        // ===================================================================
        // 6. Window Menu
        // ===================================================================
        let window_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Window"));
        window_menu.addItem(&selector_item(
            mtm,
            "Minimize",
            sel!(performMiniaturize:),
            "m",
            NSEventModifierFlags::Command,
        ));
        window_menu.addItem(&selector_item(
            mtm,
            "Zoom",
            sel!(performZoom:),
            "",
            NSEventModifierFlags::empty(),
        ));
        window_menu.addItem(&selector_item(
            mtm,
            "Close",
            sel!(performClose:),
            "w",
            NSEventModifierFlags::Command,
        ));
        window_menu.addItem(&NSMenuItem::separatorItem(mtm));
        window_menu.addItem(&action_item(
            mtm,
            "CrossOver",
            "0",
            NSEventModifierFlags::Option | NSEventModifierFlags::Command,
            &bag,
            &on_action,
            MenuAction::ShowMainWindow,
        ));
        window_menu.addItem(&NSMenuItem::separatorItem(mtm));
        window_menu.addItem(&selector_item(
            mtm,
            "Bring All to Front",
            sel!(arrangeInFront:),
            "",
            NSEventModifierFlags::empty(),
        ));
        main_menu.addItem(&submenu_holder(mtm, "Window", &window_menu));

        // ===================================================================
        // 7. Help Menu
        // ===================================================================
        let help_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Help"));
        help_menu.addItem(&action_item(
            mtm,
            "CrossOver Help",
            "?",
            NSEventModifierFlags::Command,
            &bag,
            &on_action,
            MenuAction::OpenHelp,
        ));
        help_menu.addItem(&NSMenuItem::separatorItem(mtm));
        help_menu.addItem(&action_item(
            mtm,
            "Compatibility Database",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenCompatibilityDatabase,
        ));
        help_menu.addItem(&action_item(
            mtm,
            "CrossOver Support",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenSupport,
        ));
        help_menu.addItem(&action_item(
            mtm,
            "Release Notes",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenReleaseNotes,
        ));
        help_menu.addItem(&action_item(
            mtm,
            "Licenses…",
            "",
            NSEventModifierFlags::empty(),
            &bag,
            &on_action,
            MenuAction::OpenLicenses,
        ));
        main_menu.addItem(&submenu_holder(mtm, "Help", &help_menu));

        // Attach to NSApplication
        let app = NSApplication::sharedApplication(mtm);
        app.setMainMenu(Some(&main_menu));
        app.setServicesMenu(Some(&services_menu));
        app.setWindowsMenu(Some(&window_menu));
        app.setHelpMenu(Some(&help_menu));

        let bar = Self {
            main_menu,
            recent_menu,
            recent_bag: RetainBag::new(),
            bag,
            on_action,
            bottle_dependent_items,
            item_publish,
            item_default_bottle,
            item_high_resolution,
            item_gfx_auto,
            item_gfx_d3dmetal,
            item_gfx_dxmt,
            item_gfx_dxvk,
            item_gfx_wine,
            item_vk_moltenvk,
            item_vk_mtlvk,
            item_dlss,
            item_msync,
            item_preview,
        };
        bar.update_bottle_menu_state(None);
        bar
    }

    /// Enable/disable bottle-specific menu items and synchronize checkmarks in
    /// `Bottle -> Settings` with the currently selected bottle (if any).
    pub fn update_bottle_menu_state(&self, bottle: Option<&BottleInfo>) {
        let has_bottle = bottle.is_some();
        for item in &self.bottle_dependent_items {
            item.setEnabled(has_bottle);
        }
        let has_private_bottle = bottle.is_some_and(|b| !b.is_published);
        self.item_publish.setEnabled(has_private_bottle);

        let Some(b) = bottle else {
            for item in [
                &self.item_default_bottle,
                &self.item_high_resolution,
                &self.item_gfx_auto,
                &self.item_gfx_d3dmetal,
                &self.item_gfx_dxmt,
                &self.item_gfx_dxvk,
                &self.item_gfx_wine,
                &self.item_vk_moltenvk,
                &self.item_vk_mtlvk,
                &self.item_dlss,
                &self.item_msync,
                &self.item_preview,
            ] {
                item.setEnabled(false);
                item.setState(NSControlStateValueOff);
            }
            return;
        };

        let s = &b.settings;
        let vk_enabled = VulkanBackend::is_selectable_with(s.graphics);

        set_checked(&self.item_default_bottle, s.is_default, true);
        set_checked(&self.item_high_resolution, s.high_resolution, true);

        set_checked(&self.item_gfx_auto, s.graphics == GraphicsBackend::Auto, true);
        set_checked(
            &self.item_gfx_d3dmetal,
            s.graphics == GraphicsBackend::D3DMetal,
            true,
        );
        set_checked(&self.item_gfx_dxmt, s.graphics == GraphicsBackend::Dxmt, true);
        set_checked(&self.item_gfx_dxvk, s.graphics == GraphicsBackend::Dxvk, true);
        set_checked(&self.item_gfx_wine, s.graphics == GraphicsBackend::Wine, true);

        set_checked(
            &self.item_vk_moltenvk,
            s.vulkan == VulkanBackend::MoltenVk,
            vk_enabled,
        );
        set_checked(
            &self.item_vk_mtlvk,
            s.vulkan == VulkanBackend::MtlVk,
            vk_enabled,
        );

        set_checked(&self.item_dlss, s.dlss, true);
        set_checked(&self.item_msync, s.msync, true);
        set_checked(&self.item_preview, s.preview, true);
    }

    /// Rebuild `File -> Open Recent` from persisted `RecentItem` entries.
    pub fn update_recent_menu(&self, mtm: MainThreadMarker, recents: &[RecentItem]) {
        self.recent_menu.removeAllItems();
        self.recent_bag.clear();

        for entry in recents {
            let file_name = std::path::Path::new(&entry.path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&entry.path);
            let title = if entry.bottle.is_empty() {
                file_name.to_string()
            } else {
                format!("{file_name} ({})", entry.bottle)
            };
            let item = action_item(
                mtm,
                &title,
                "",
                NSEventModifierFlags::empty(),
                &self.recent_bag,
                &self.on_action,
                MenuAction::OpenRecent {
                    path: entry.path.clone(),
                    bottle: entry.bottle.clone(),
                },
            );
            self.recent_menu.addItem(&item);
        }

        if !recents.is_empty() {
            self.recent_menu.addItem(&NSMenuItem::separatorItem(mtm));
        }

        let clear = action_item(
            mtm,
            "Clear Menu",
            "",
            NSEventModifierFlags::empty(),
            &self.recent_bag,
            &self.on_action,
            MenuAction::ClearRecent,
        );
        clear.setEnabled(!recents.is_empty());
        self.recent_menu.addItem(&clear);
    }
}

fn set_checked(item: &NSMenuItem, checked: bool, enabled: bool) {
    item.setEnabled(enabled);
    item.setState(if checked {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
}

fn submenu_holder(mtm: MainThreadMarker, title: &str, submenu: &NSMenu) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &ns_str(title),
            None,
            &ns_str(""),
        )
    };
    item.setSubmenu(Some(submenu));
    item
}

fn selector_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    key: &str,
    modifiers: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &ns_str(title),
            Some(action),
            &ns_str(key),
        )
    };
    item.setKeyEquivalentModifierMask(modifiers);
    item
}

fn action_item(
    mtm: MainThreadMarker,
    title: &str,
    key: &str,
    modifiers: NSEventModifierFlags,
    bag: &RetainBag,
    on_action: &Rc<dyn Fn(MenuAction)>,
    action: MenuAction,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &ns_str(title),
            None,
            &ns_str(key),
        )
    };
    item.setKeyEquivalentModifierMask(modifiers);
    let cb = Rc::clone(on_action);
    bag.bind_menu_item(&item, move || cb(action.clone()));
    item
}
