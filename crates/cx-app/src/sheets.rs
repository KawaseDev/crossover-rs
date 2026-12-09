#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use cx_core::{
    default_log_path, parse_env_string, validate_bottle_name, BottleTemplate, EnginePaths,
    LauncherEntry, RunOptions, ENV_PRESETS, LOGGING_PRESETS,
};
use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSAlertStyle, NSBackingStoreType,
    NSBezelStyle, NSBorderType, NSButton, NSButtonType, NSControlStateValueOn, NSImageScaling,
    NSImageView, NSLayoutAttribute, NSLayoutConstraint, NSLineBreakMode, NSMenuItem,
    NSModalResponseOK, NSOpenPanel, NSPopUpButton, NSSavePanel, NSScrollView, NSTabView,
    NSTabViewItem, NSTextField, NSTextView, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSPoint, NSRect, NSSize, NSString,
};

use crate::sheets_extra::ExtraSheets;
use crate::state::{ActionDispatcher, AppState, InstallTargetBottle, UiAction};
use crate::theme::{
    color_control_accent, color_label, color_secondary_label, color_system_orange,
    color_system_red, color_system_yellow, color_tertiary_label, color_text_background,
    edge_insets, font_mono, font_system, load_crossover_icon, load_exe_icon, load_image,
    make_horizontal_stack, make_label, make_section_header, make_separator, make_vertical_stack,
    make_wrapping_label, ns_str, pin_edges, set_fixed_height, set_fixed_size, set_fixed_width,
    sf_symbol, sf_symbol_or_fallback, weight_bold, weight_medium, weight_regular, weight_semibold,
};
use crate::widgets::{
    make_checkbox, make_push_button, make_scroll_view, CxFlippedView, CxTextFieldDelegate,
    RetainBag,
};

// ---------------------------------------------------------------------------
// Public Dialog Enums
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum BottleDialogMode {
    New,
    Duplicate(String),
    RestoreArchive(Option<PathBuf>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownChoice {
    ForceQuit,
    WaitAndQuit,
    Cancel,
}

// ---------------------------------------------------------------------------
// SheetManager
// ---------------------------------------------------------------------------

struct RetainedWindow {
    key: String,
    window: Retained<NSWindow>,
    _bag: RetainBag,
}

/// Retains open auxiliary `NSWindow`s and their `RetainBag`s on the main thread
/// so delegates and button targets stay alive while each window is open.
#[derive(Default)]
pub struct SheetManager {
    windows: RefCell<Vec<RetainedWindow>>,
    pub extra: Rc<ExtraSheets>,
}

impl SheetManager {
    pub fn new() -> Self {
        Self {
            windows: RefCell::new(Vec::new()),
            extra: Rc::new(ExtraSheets::new()),
        }
    }

    pub fn close_all(&self) {
        self.extra.close_all();
        let old: Vec<RetainedWindow> = self.windows.borrow_mut().drain(..).collect();
        for rw in old {
            rw.window.close();
        }
    }

    fn present_window(&self, key: &str, window: Retained<NSWindow>, bag: RetainBag) {
        {
            let mut list = self.windows.borrow_mut();
            // Sweep any previously closed windows and replace any window sharing `key`.
            let mut kept = Vec::with_capacity(list.len() + 1);
            for rw in list.drain(..) {
                if rw.key == key {
                    rw.window.close();
                } else if rw.window.isVisible() {
                    kept.push(rw);
                }
            }
            kept.push(RetainedWindow {
                key: key.to_string(),
                window: window.clone(),
                _bag: bag,
            });
            *list = kept;
        }
        window.center();
        window.makeKeyAndOrderFront(None);
    }

    // -----------------------------------------------------------------------
    // 1. New / Duplicate / Restore Bottle Window
    // -----------------------------------------------------------------------

    pub fn show_new_bottle_window(
        &self,
        mtm: MainThreadMarker,
        mode: BottleDialogMode,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let (title, primary_label, height) = match &mode {
            BottleDialogMode::New => ("Create a Bottle", "Create", 275.0),
            BottleDialogMode::Duplicate(_) => ("Duplicate Bottle", "Duplicate", 210.0),
            BottleDialogMode::RestoreArchive(_) => ("Restore Bottle Archive", "Restore", 230.0),
        };

        let window = make_dialog_window(mtm, title, 470.0, height);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 18.0, 20.0));

        let existing_names: Rc<Vec<String>> =
            Rc::new(state.bottles.iter().map(|b| b.name.clone()).collect());
        let primary_btn_slot: Rc<RefCell<Option<Retained<NSButton>>>> = Rc::new(RefCell::new(None));

        // Name row
        let initial_name = match &mode {
            BottleDialogMode::New => String::new(),
            BottleDialogMode::Duplicate(src) => format!("{} Copy", src),
            BottleDialogMode::RestoreArchive(Some(p)) => p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .trim_end_matches(".tar")
                .to_string(),
            BottleDialogMode::RestoreArchive(None) => String::new(),
        };

        let name_field = make_editable_field(mtm, &initial_name, "e.g. Steam, Windows 10 Apps");
        let name_row = make_form_row(mtm, "New Bottle Name:", 135.0, &name_field);
        root.addArrangedSubview(&name_row);
        stretch_to_parent(&name_row, &root);

        let error_label = make_label(mtm, "", 11.0, weight_regular(), &color_system_red());
        error_label.setHidden(true);
        let error_row = make_indented_row(mtm, 143.0, &error_label);
        root.addArrangedSubview(&error_row);
        stretch_to_parent(&error_row, &root);

        // Mode-specific controls
        let templates = BottleTemplate::available(state.prefs.enable_32bit_bottles);
        let template_popup: Option<Retained<NSPopUpButton>>;
        let desc_field: Option<Retained<NSTextField>>;
        let archive_path_rc: Rc<RefCell<Option<PathBuf>>>;

        match &mode {
            BottleDialogMode::New => {
                let popup = make_popup(mtm);
                let mut default_idx: isize = 0;
                for (idx, tmpl) in templates.iter().enumerate() {
                    popup.addItemWithTitle(&ns_str(tmpl.display_name()));
                    if *tmpl == BottleTemplate::Win10_64 {
                        default_idx = idx as isize;
                    }
                }
                if !templates.is_empty() {
                    popup.selectItemAtIndex(default_idx);
                }
                let type_row = make_form_row(mtm, "New Bottle Type:", 135.0, &popup);
                root.addArrangedSubview(&type_row);
                stretch_to_parent(&type_row, &root);

                let desc = make_editable_field(mtm, "", "Optional description");
                let desc_row = make_form_row(mtm, "Description:", 135.0, &desc);
                root.addArrangedSubview(&desc_row);
                stretch_to_parent(&desc_row, &root);

                template_popup = Some(popup);
                desc_field = Some(desc);
                archive_path_rc = Rc::new(RefCell::new(None));
            }
            BottleDialogMode::Duplicate(src) => {
                let src_label = make_label(mtm, src, 13.0, weight_semibold(), &color_label());
                let src_row = make_form_row(mtm, "Copying bottle:", 135.0, &src_label);
                root.addArrangedSubview(&src_row);
                stretch_to_parent(&src_row, &root);

                template_popup = None;
                desc_field = None;
                archive_path_rc = Rc::new(RefCell::new(None));
            }
            BottleDialogMode::RestoreArchive(initial_path) => {
                let path_rc = Rc::new(RefCell::new(initial_path.clone()));
                let initial_display = initial_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "No archive selected".to_string());
                let path_label =
                    make_label(mtm, &initial_display, 12.0, weight_regular(), &color_secondary_label());

                let picker_row = make_horizontal_stack(mtm, 8.0);
                picker_row.addArrangedSubview(&path_label);

                let path_rc_btn = Rc::clone(&path_rc);
                let path_label_btn = path_label.clone();
                let name_field_btn = name_field.clone();
                let err_btn = error_label.clone();
                let existing_btn = Rc::clone(&existing_names);
                let primary_slot_btn = Rc::clone(&primary_btn_slot);
                let browse_btn = make_push_button(mtm, "Browse…", &bag, move || {
                    if let Some(chosen) = pick_open_file(
                        mtm,
                        "Select Bottle Archive",
                        &["cxarchive", "tgz", "gz", "bz2", "tar"],
                        false,
                    ) {
                        path_label_btn.setStringValue(&ns_str(&chosen.display().to_string()));
                        if name_field_btn.stringValue().to_string().trim().is_empty() {
                            if let Some(stem) = chosen.file_stem().and_then(|s| s.to_str()) {
                                let cleaned = stem.trim_end_matches(".tar");
                                name_field_btn.setStringValue(&ns_str(cleaned));
                                let valid = validate_bottle_name(cleaned).is_ok()
                                    && !existing_btn.iter().any(|n| n.eq_ignore_ascii_case(cleaned));
                                if valid {
                                    err_btn.setHidden(true);
                                    if let Some(ref btn) = *primary_slot_btn.borrow() {
                                        btn.setEnabled(true);
                                    }
                                }
                            }
                        }
                        *path_rc_btn.borrow_mut() = Some(chosen);
                    }
                });
                set_fixed_width(&browse_btn, 84.0);
                picker_row.addArrangedSubview(&browse_btn);

                let archive_row = make_form_row(mtm, "Restoring from archive:", 135.0, &picker_row);
                root.addArrangedSubview(&archive_row);
                stretch_to_parent(&archive_row, &root);

                template_popup = None;
                desc_field = None;
                archive_path_rc = path_rc;
            }
        }

        let spacer = make_flexible_spacer(mtm);
        root.addArrangedSubview(&spacer);

        let sep = make_separator(mtm);
        root.addArrangedSubview(&sep);
        stretch_to_parent(&sep, &root);

        // Footer buttons
        let footer = make_horizontal_stack(mtm, 10.0);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_cancel = window.clone();
        let cancel_btn = make_push_button(mtm, "Cancel", &bag, move || {
            win_cancel.close();
        });
        cancel_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&cancel_btn);

        let primary_btn = make_push_button(mtm, primary_label, &bag, || {});
        primary_btn.setKeyEquivalent(&ns_str("\r"));
        primary_btn.setBezelColor(Some(&color_control_accent()));
        *primary_btn_slot.borrow_mut() = Some(primary_btn.clone());
        footer.addArrangedSubview(&primary_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        // Live validation helper
        let validate_and_update = {
            let existing = Rc::clone(&existing_names);
            let err_lbl = error_label.clone();
            let submit_btn = primary_btn.clone();
            move |text: &str| -> bool {
                let trimmed = text.trim();
                let validation = validate_bottle_name(trimmed).and_then(|()| {
                    if existing.iter().any(|n| n.eq_ignore_ascii_case(trimmed)) {
                        Err(format!("A bottle named '{}' already exists.", trimmed))
                    } else {
                        Ok(())
                    }
                });
                match validation {
                    Ok(()) => {
                        err_lbl.setStringValue(&ns_str(""));
                        err_lbl.setHidden(true);
                        submit_btn.setEnabled(true);
                        true
                    }
                    Err(msg) => {
                        if trimmed.is_empty() {
                            err_lbl.setStringValue(&ns_str(""));
                            err_lbl.setHidden(true);
                        } else {
                            err_lbl.setStringValue(&ns_str(&msg));
                            err_lbl.setHidden(false);
                        }
                        submit_btn.setEnabled(false);
                        false
                    }
                }
            }
        };

        validate_and_update(&initial_name);

        let validate_cb = validate_and_update;
        let name_delegate = CxTextFieldDelegate::on_change(mtm, move |text| {
            validate_cb(&text);
        });
        name_delegate.attach_to_text_field(&name_field);
        bag.push(name_delegate);

        // Primary action handler
        let dispatch_submit = Rc::clone(dispatch);
        let win_submit = window.clone();
        let name_field_submit = name_field.clone();
        let err_submit = error_label.clone();
        let existing_submit = Rc::clone(&existing_names);
        let mode_submit = mode.clone();
        let templates_submit = templates;
        let popup_submit = template_popup;
        let desc_submit = desc_field;
        let archive_submit = archive_path_rc;

        bag.bind_button(&primary_btn, move || {
            let raw_name = name_field_submit.stringValue().to_string();
            let trimmed = raw_name.trim().to_string();
            if let Err(msg) = validate_bottle_name(&trimmed) {
                err_submit.setStringValue(&ns_str(&msg));
                err_submit.setHidden(false);
                return;
            }
            if existing_submit
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&trimmed))
            {
                err_submit.setStringValue(&ns_str(&format!(
                    "A bottle named '{}' already exists.",
                    trimmed
                )));
                err_submit.setHidden(false);
                return;
            }

            match &mode_submit {
                BottleDialogMode::New => {
                    let idx = popup_submit
                        .as_ref()
                        .map(|p| p.indexOfSelectedItem())
                        .unwrap_or(0);
                    let template = templates_submit
                        .get(idx as usize)
                        .copied()
                        .unwrap_or(BottleTemplate::Win10_64);
                    let description = desc_submit
                        .as_ref()
                        .map(|d| d.stringValue().to_string().trim().to_string())
                        .unwrap_or_default();
                    dispatch_submit(UiAction::CreateBottle {
                        name: trimmed,
                        template,
                        description,
                    });
                    win_submit.close();
                }
                BottleDialogMode::Duplicate(src) => {
                    dispatch_submit(UiAction::DuplicateBottle {
                        source: src.clone(),
                        new_name: trimmed,
                    });
                    win_submit.close();
                }
                BottleDialogMode::RestoreArchive(_) => {
                    let Some(archive_path) = archive_submit.borrow().clone() else {
                        err_submit.setStringValue(&ns_str("Please choose a bottle archive file."));
                        err_submit.setHidden(false);
                        return;
                    };
                    dispatch_submit(UiAction::RestoreArchive {
                        archive_path,
                        bottle_name: trimmed,
                    });
                    win_submit.close();
                }
            }
        });

        self.present_window("new_bottle", window, bag);
    }

    // -----------------------------------------------------------------------
    // 2. Run Command / Run with Options Window (540 x 470)
    // -----------------------------------------------------------------------

    pub fn show_run_command_window(
        &self,
        mtm: MainThreadMarker,
        bottle_name: Option<&str>,
        launcher: Option<&LauncherEntry>,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let title = if launcher.is_some() {
            "Run with Options"
        } else {
            "Run Command"
        };
        let window = make_dialog_window(mtm, title, 540.0, 470.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 10.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(16.0, 20.0, 16.0, 20.0));

        let bottle_names: Vec<String> = state.bottles.iter().map(|b| b.name.clone()).collect();
        let initial_bottle = launcher
            .map(|l| l.bottle_name.clone())
            .or_else(|| bottle_name.map(ToString::to_string))
            .or_else(|| state.default_or_first_bottle().map(|b| b.name.clone()))
            .unwrap_or_else(|| "default".to_string());

        let bottle_popup_opt: Option<Retained<NSPopUpButton>>;
        let command_field_opt: Option<Retained<NSTextField>>;
        let options_field_opt: Option<Retained<NSTextField>>;

        if let Some(entry) = launcher {
            // Launcher mode header
            let hdr_row = make_horizontal_stack(mtm, 12.0);
            let icon_view = NSImageView::initWithFrame(
                NSImageView::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(40.0, 40.0)),
            );
            icon_view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            let icon_img = entry
                .icon_path
                .as_deref()
                .and_then(load_image)
                .or_else(|| load_exe_icon(state.engine_paths.as_ref()));
            if let Some(img) = icon_img {
                icon_view.setImage(Some(&img));
            }
            set_fixed_size(&icon_view, 40.0, 40.0);
            hdr_row.addArrangedSubview(&icon_view);

            let hdr_text = make_vertical_stack(mtm, 2.0);
            hdr_text.addArrangedSubview(&make_label(
                mtm,
                &entry.name,
                15.0,
                weight_bold(),
                &color_label(),
            ));
            hdr_text.addArrangedSubview(&make_label(
                mtm,
                &format!("Bottle: {}", entry.bottle_name),
                12.0,
                weight_regular(),
                &color_secondary_label(),
            ));
            hdr_row.addArrangedSubview(&hdr_text);
            root.addArrangedSubview(&hdr_row);
            stretch_to_parent(&hdr_row, &root);

            let opts_field = make_editable_field(mtm, &entry.args, "Optional arguments");
            let opts_row = make_form_row(mtm, "Command-Line Options:", 150.0, &opts_field);
            root.addArrangedSubview(&opts_row);
            stretch_to_parent(&opts_row, &root);

            bottle_popup_opt = None;
            command_field_opt = None;
            options_field_opt = Some(opts_field);
        } else {
            // Non-launcher mode
            let popup = make_popup(mtm);
            let mut sel_idx: isize = 0;
            if bottle_names.is_empty() {
                popup.addItemWithTitle(&ns_str("No Bottles Available"));
                popup.setEnabled(false);
            } else {
                for (i, b) in bottle_names.iter().enumerate() {
                    popup.addItemWithTitle(&ns_str(b));
                    if b == &initial_bottle {
                        sel_idx = i as isize;
                    }
                }
                popup.selectItemAtIndex(sel_idx);
            }
            let bottle_row = make_form_row(mtm, "Use Bottle:", 150.0, &popup);
            root.addArrangedSubview(&bottle_row);
            stretch_to_parent(&bottle_row, &root);

            let cmd_field = make_editable_field(mtm, "", "Command or path to .exe / .msi");
            let cmd_hbox = make_horizontal_stack(mtm, 8.0);
            cmd_hbox.addArrangedSubview(&cmd_field);

            let cmd_field_browse = cmd_field.clone();
            let browse_btn = make_push_button(mtm, "Browse…", &bag, move || {
                if let Some(p) = pick_open_file(
                    mtm,
                    "Choose Command to Run",
                    &["exe", "msi", "bat", "lnk"],
                    false,
                ) {
                    cmd_field_browse.setStringValue(&ns_str(&p.display().to_string()));
                }
            });
            set_fixed_width(&browse_btn, 84.0);
            cmd_hbox.addArrangedSubview(&browse_btn);

            let cmd_row = make_form_row(mtm, "Command:", 150.0, &cmd_hbox);
            root.addArrangedSubview(&cmd_row);
            stretch_to_parent(&cmd_row, &root);

            // Save Command as a Launcher button
            let dispatch_save = Rc::clone(dispatch);
            let popup_save = popup.clone();
            let cmd_save = cmd_field.clone();
            let bottle_names_save = bottle_names.clone();
            let save_btn = make_push_button(mtm, "Save Command as a Launcher", &bag, move || {
                let raw_cmd = cmd_save.stringValue().to_string();
                let trimmed = raw_cmd.trim();
                if trimmed.is_empty() {
                    show_alert(
                        mtm,
                        "No Command Entered",
                        "Enter a command or browse to an executable before saving a launcher.",
                        false,
                    );
                    return;
                }
                let bottle = bottle_names_save
                    .get(popup_save.indexOfSelectedItem() as usize)
                    .cloned()
                    .unwrap_or_default();
                if bottle.is_empty() {
                    show_alert(mtm, "No Bottle Selected", "Create a bottle first.", true);
                    return;
                }
                let (exe, args) = split_command_and_args(trimmed);
                let name = Path::new(&exe)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Custom Launcher")
                    .to_string();
                dispatch_save(UiAction::SaveCommandAsLauncher {
                    bottle,
                    name,
                    command: exe,
                    args,
                });
            });
            let save_row = make_indented_row(mtm, 158.0, &save_btn);
            root.addArrangedSubview(&save_row);
            stretch_to_parent(&save_row, &root);

            bottle_popup_opt = Some(popup);
            command_field_opt = Some(cmd_field);
            options_field_opt = None;
        }

        let sep1 = make_separator(mtm);
        root.addArrangedSubview(&sep1);
        stretch_to_parent(&sep1, &root);

        // Shared Environment Variables section
        let env_field = make_editable_field(mtm, "", "KEY=VALUE ...");
        let env_row = make_form_row(mtm, "Environment variables:", 150.0, &env_field);
        root.addArrangedSubview(&env_row);
        stretch_to_parent(&env_row, &root);

        let env_preset_popup = make_env_presets_popup(mtm, &env_field, &bag);
        let env_preset_row = make_indented_row(mtm, 158.0, &env_preset_popup);
        root.addArrangedSubview(&env_preset_row);
        stretch_to_parent(&env_preset_row, &root);

        let sep2 = make_separator(mtm);
        root.addArrangedSubview(&sep2);
        stretch_to_parent(&sep2, &root);

        // Shared Logging Options section
        let log_default_path = default_log_path(&state.user_paths.logs_dir, &initial_bottle);
        let log_controls = build_logging_options_section(
            mtm,
            &root,
            false,
            "",
            log_default_path,
            &state.prefs.recent_logging_options,
            &env_field,
            &bag,
        );

        let spacer = make_flexible_spacer(mtm);
        root.addArrangedSubview(&spacer);

        let sep3 = make_separator(mtm);
        root.addArrangedSubview(&sep3);
        stretch_to_parent(&sep3, &root);

        // Footer: Cancel + Run
        let footer = make_horizontal_stack(mtm, 10.0);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_cancel = window.clone();
        let cancel_btn = make_push_button(mtm, "Cancel", &bag, move || {
            win_cancel.close();
        });
        cancel_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&cancel_btn);

        let dispatch_run = Rc::clone(dispatch);
        let win_run = window.clone();
        let launcher_run = launcher.cloned();
        let bottle_names_run = bottle_names;
        let bottle_popup_run = bottle_popup_opt;
        let cmd_field_run = command_field_opt;
        let opts_field_run = options_field_opt;
        let env_field_run = env_field;
        let log_check_run = log_controls.create_log_check;
        let log_channels_run = log_controls.channels_field;
        let log_path_run = log_controls.log_path;

        let run_btn = make_push_button(mtm, "Run", &bag, move || {
            let env_vars = parse_env_string(&env_field_run.stringValue().to_string());
            let create_log_file = log_check_run.state() == NSControlStateValueOn;
            let log_channels = log_channels_run
                .stringValue()
                .to_string()
                .trim()
                .to_string();
            let log_file_path = if create_log_file {
                Some(log_path_run.borrow().clone())
            } else {
                None
            };

            let run_opts = if let Some(ref entry) = launcher_run {
                let extra_raw = opts_field_run
                    .as_ref()
                    .map(|f| f.stringValue().to_string())
                    .unwrap_or_default();
                let extra_args = split_shell_args(&extra_raw);
                RunOptions {
                    bottle: entry.bottle_name.clone(),
                    command: if !entry.shortcut_path.is_empty() {
                        entry.shortcut_path.clone()
                    } else {
                        entry.command.clone()
                    },
                    extra_args,
                    workdir: if entry.workdir.is_empty() {
                        None
                    } else {
                        Some(entry.workdir.clone())
                    },
                    env_vars,
                    create_log_file,
                    log_channels,
                    log_file_path,
                    use_start: false,
                    new_console: false,
                }
            } else {
                let bottle = bottle_popup_run
                    .as_ref()
                    .and_then(|p| bottle_names_run.get(p.indexOfSelectedItem() as usize))
                    .cloned()
                    .unwrap_or_default();
                if bottle.is_empty() {
                    show_alert(mtm, "No Bottle Selected", "Create a bottle before running a command.", true);
                    return;
                }
                let raw_cmd = cmd_field_run
                    .as_ref()
                    .map(|f| f.stringValue().to_string())
                    .unwrap_or_default();
                let trimmed = raw_cmd.trim();
                if trimmed.is_empty() {
                    show_alert(mtm, "No Command Entered", "Please enter a command to run.", false);
                    return;
                }
                let (exe, args_str) = split_command_and_args(trimmed);
                RunOptions {
                    bottle,
                    command: exe,
                    extra_args: split_shell_args(&args_str),
                    workdir: None,
                    env_vars,
                    create_log_file,
                    log_channels,
                    log_file_path,
                    use_start: false,
                    new_console: false,
                }
            };

            dispatch_run(UiAction::ExecuteRunCommand(run_opts));
            win_run.close();
        });
        run_btn.setKeyEquivalent(&ns_str("\r"));
        run_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&run_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        self.present_window("run_command", window, bag);
    }

    // -----------------------------------------------------------------------
    // 3. Select a Bottle Window
    // -----------------------------------------------------------------------

    pub fn show_select_bottle_window(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let window = make_dialog_window(mtm, "Select a Bottle", 460.0, 265.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 18.0, 20.0));

        #[derive(Clone)]
        enum BottleChoice {
            NewBottle,
            Existing(String),
        }

        let popup = make_popup(mtm);
        popup.setAutoenablesItems(false);
        let mut choice_map: Vec<Option<BottleChoice>> = Vec::new();

        // Group 0: New Bottle…
        popup.addItemWithTitle(&ns_str("New Bottle…"));
        choice_map.push(Some(BottleChoice::NewBottle));

        // Classify bottles using catalog if available
        let (rec_names, comp_names, incomp_names): (Vec<String>, Vec<String>, Vec<String>) =
            match (&state.catalog, &state.install_state.selected_app) {
                (Some(cat), Some(app)) => {
                    let c = cat.classify_bottles(app, &state.bottles);
                    (
                        c.recommended.into_iter().map(|b| b.name.clone()).collect(),
                        c.compatible.into_iter().map(|b| b.name.clone()).collect(),
                        c.incompatible.into_iter().map(|b| b.name.clone()).collect(),
                    )
                }
                _ => (
                    state.bottles.iter().map(|b| b.name.clone()).collect(),
                    Vec::new(),
                    Vec::new(),
                ),
            };

        let mut add_group = |header: &str, items: &[String]| {
            if items.is_empty() {
                return;
            }
            if let Some(menu) = popup.menu() {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
                choice_map.push(None);

                let hdr_item = make_disabled_header_item(mtm, header);
                menu.addItem(&hdr_item);
                choice_map.push(None);

                for name in items {
                    popup.addItemWithTitle(&ns_str(name));
                    choice_map.push(Some(BottleChoice::Existing(name.clone())));
                }
            }
        };

        add_group("Recommended Bottles", &rec_names);
        add_group("Compatible Bottles", &comp_names);
        add_group("Incompatible Bottles", &incomp_names);

        // Determine initial selection
        let mut initial_popup_idx: usize = 0;
        let mut initial_new_name = state
            .install_state
            .selected_app
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_else(|| "New Bottle".to_string());
        let mut initial_template = state
            .install_state
            .selected_app
            .as_ref()
            .map(|a| a.preferred_template(state.prefs.enable_32bit_bottles))
            .unwrap_or(BottleTemplate::Win10_64);

        match &state.install_state.target_bottle {
            Some(InstallTargetBottle::Existing(existing_name)) => {
                if let Some(pos) = choice_map.iter().position(|c| {
                    matches!(c, Some(BottleChoice::Existing(n)) if n == existing_name)
                }) {
                    initial_popup_idx = pos;
                }
            }
            Some(InstallTargetBottle::New { name, template }) => {
                initial_popup_idx = 0;
                if !name.is_empty() {
                    initial_new_name = name.clone();
                }
                initial_template = *template;
            }
            None => {}
        }
        popup.selectItemAtIndex(initial_popup_idx as isize);

        let bottle_row = make_form_row(mtm, "Install into Bottle:", 135.0, &popup);
        root.addArrangedSubview(&bottle_row);
        stretch_to_parent(&bottle_row, &root);

        // New Bottle sub-container
        let new_box = make_vertical_stack(mtm, 10.0);
        let name_field = make_editable_field(mtm, &initial_new_name, "Bottle name");
        let name_row = make_form_row(mtm, "New Bottle Name:", 135.0, &name_field);
        new_box.addArrangedSubview(&name_row);
        stretch_to_parent(&name_row, &new_box);

        let err_label = make_label(mtm, "", 11.0, weight_regular(), &color_system_red());
        err_label.setHidden(true);
        let err_row = make_indented_row(mtm, 143.0, &err_label);
        new_box.addArrangedSubview(&err_row);
        stretch_to_parent(&err_row, &new_box);

        let templates = BottleTemplate::available(state.prefs.enable_32bit_bottles);
        let type_popup = make_popup(mtm);
        let mut sel_tmpl_idx: isize = 0;
        for (i, tmpl) in templates.iter().enumerate() {
            type_popup.addItemWithTitle(&ns_str(tmpl.display_name()));
            if *tmpl == initial_template {
                sel_tmpl_idx = i as isize;
            }
        }
        if !templates.is_empty() {
            type_popup.selectItemAtIndex(sel_tmpl_idx);
        }
        let type_row = make_form_row(mtm, "New Bottle Type:", 135.0, &type_popup);
        new_box.addArrangedSubview(&type_row);
        stretch_to_parent(&type_row, &new_box);

        let is_new_initially = matches!(
            choice_map.get(initial_popup_idx),
            Some(Some(BottleChoice::NewBottle))
        );
        new_box.setHidden(!is_new_initially);
        root.addArrangedSubview(&new_box);
        stretch_to_parent(&new_box, &root);

        let spacer = make_flexible_spacer(mtm);
        root.addArrangedSubview(&spacer);

        let sep = make_separator(mtm);
        root.addArrangedSubview(&sep);
        stretch_to_parent(&sep, &root);

        // Footer
        let footer = make_horizontal_stack(mtm, 10.0);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_cancel = window.clone();
        let cancel_btn = make_push_button(mtm, "Cancel", &bag, move || {
            win_cancel.close();
        });
        cancel_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&cancel_btn);

        let done_btn = make_push_button(mtm, "Done", &bag, || {});
        done_btn.setKeyEquivalent(&ns_str("\r"));
        done_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&done_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        // Toggle visibility of new bottle fields on popup change
        let choice_map_rc = Rc::new(choice_map);
        let choice_map_pop = Rc::clone(&choice_map_rc);
        let new_box_pop = new_box.clone();
        let err_pop = err_label.clone();
        bag.bind_popup(&popup, move |idx| {
            let is_new = matches!(
                choice_map_pop.get(idx as usize),
                Some(Some(BottleChoice::NewBottle))
            );
            new_box_pop.setHidden(!is_new);
            if !is_new {
                err_pop.setHidden(true);
            }
        });

        let dispatch_done = Rc::clone(dispatch);
        let win_done = window.clone();
        let popup_done = popup.clone();
        let choice_map_done = choice_map_rc;
        let name_field_done = name_field;
        let type_popup_done = type_popup;
        let err_done = err_label;

        bag.bind_button(&done_btn, move || {
            let idx = popup_done.indexOfSelectedItem() as usize;
            match choice_map_done.get(idx).and_then(|c| c.as_ref()) {
                Some(BottleChoice::Existing(name)) => {
                    dispatch_done(UiAction::SetInstallTargetBottle(
                        InstallTargetBottle::Existing(name.clone()),
                    ));
                    win_done.close();
                }
                _ => {
                    let raw = name_field_done.stringValue().to_string();
                    let trimmed = raw.trim().to_string();
                    if let Err(msg) = validate_bottle_name(&trimmed) {
                        err_done.setStringValue(&ns_str(&msg));
                        err_done.setHidden(false);
                        return;
                    }
                    let tmpl_idx = type_popup_done.indexOfSelectedItem() as usize;
                    let template = templates
                        .get(tmpl_idx)
                        .copied()
                        .unwrap_or(BottleTemplate::Win10_64);
                    dispatch_done(UiAction::SetInstallTargetBottle(
                        InstallTargetBottle::New {
                            name: trimmed,
                            template,
                        },
                    ));
                    win_done.close();
                }
            }
        });

        self.present_window("select_bottle", window, bag);
    }

    // -----------------------------------------------------------------------
    // 4. Advanced Install Options Window
    // -----------------------------------------------------------------------

    pub fn show_install_options_window(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let window = make_dialog_window(mtm, "Advanced Installation Options", 540.0, 560.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 10.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(16.0, 20.0, 16.0, 20.0));

        // Environment variables
        let env_field =
            make_editable_field(mtm, &state.install_state.extra_env, "KEY=VALUE ...");
        let env_row = make_form_row(mtm, "Environment variables:", 150.0, &env_field);
        root.addArrangedSubview(&env_row);
        stretch_to_parent(&env_row, &root);

        let env_preset_popup = make_env_presets_popup(mtm, &env_field, &bag);
        let env_preset_row = make_indented_row(mtm, 158.0, &env_preset_popup);
        root.addArrangedSubview(&env_preset_row);
        stretch_to_parent(&env_preset_row, &root);

        // Application language
        const LANGUAGES: &[&str] = &[
            "System Default",
            "English",
            "Japanese",
            "German",
            "French",
            "Spanish",
            "Chinese (Simplified)",
            "Korean",
        ];
        let lang_popup = make_popup(mtm);
        let mut lang_idx: isize = 0;
        for (i, lang) in LANGUAGES.iter().enumerate() {
            lang_popup.addItemWithTitle(&ns_str(lang));
            if *lang == state.install_state.language {
                lang_idx = i as isize;
            }
        }
        lang_popup.selectItemAtIndex(lang_idx);
        let lang_row = make_form_row(mtm, "Application language:", 150.0, &lang_popup);
        root.addArrangedSubview(&lang_row);
        stretch_to_parent(&lang_row, &root);

        // Items to install section with Revert + Add (+) popover + per-dependency remove/restore
        let sep1 = make_separator(mtm);
        root.addArrangedSubview(&sep1);
        stretch_to_parent(&sep1, &root);

        let items_hdr = make_horizontal_stack(mtm, 8.0);
        items_hdr.addArrangedSubview(&make_section_header(mtm, "Items to install:"));
        items_hdr.addArrangedSubview(&make_flexible_spacer(mtm));

        let revert_btn = make_push_button(mtm, "Revert", &bag, || {});
        items_hdr.addArrangedSubview(&revert_btn);

        let plus_btn = NSButton::initWithFrame(
            NSButton::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(28.0, 24.0)),
        );
        plus_btn.setButtonType(NSButtonType::MomentaryPushIn);
        plus_btn.setBezelStyle(NSBezelStyle::Push);
        plus_btn.setTitle(&ns_str(""));
        if let Some(img) = sf_symbol("plus", 12.0, weight_semibold()) {
            plus_btn.setImage(Some(&img));
        }
        plus_btn.setToolTip(Some(&ns_str("Add dependency…")));
        plus_btn.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_size(&plus_btn, 28.0, 24.0);
        items_hdr.addArrangedSubview(&plus_btn);

        root.addArrangedSubview(&items_hdr);
        stretch_to_parent(&items_hdr, &root);

        let items_card = CxFlippedView::new(mtm);
        items_card.set_background_color(Some(color_text_background()));
        items_card.set_corner_radius(6.0);
        set_fixed_height(&items_card, 140.0);

        let items_doc = CxFlippedView::new(mtm);
        let items_stack = make_vertical_stack(mtm, 4.0);
        items_doc.addSubview(&items_stack);
        pin_edges(&items_stack, &items_doc, edge_insets(6.0, 8.0, 6.0, 8.0));

        let items_scroll = make_scroll_view(mtm, &items_doc);
        items_card.addSubview(&items_scroll);
        pin_edges(&items_scroll, &items_card, edge_insets(0.0, 0.0, 0.0, 0.0));
        root.addArrangedSubview(&items_card);
        stretch_to_parent(&items_card, &root);

        // Snapshot AppState for the transient AddDependenciesPopover (which reads `state.catalog`)
        let (dummy_tx, dummy_rx) = std::sync::mpsc::channel();
        let popover_state = Rc::new(AppState {
            prefs: state.prefs.clone(),
            host: state.host.clone(),
            engine_paths: state.engine_paths.clone(),
            user_paths: state.user_paths.clone(),
            route: state.route.clone(),
            bottles: Vec::new(),
            missing_deps_by_bottle: HashMap::new(),
            selected_launcher_id: None,
            catalog: state.catalog.clone(),
            catalog_loading: state.catalog_loading,
            app_icons: HashMap::new(),
            install_state: state.install_state.clone(),
            bg_tx: dummy_tx,
            bg_rx: dummy_rx,
        });

        let selected_app_name: Option<String> = state
            .install_state
            .selected_app
            .as_ref()
            .map(|a| a.name.clone());
        let auto_deps: Rc<Vec<(String, String)>> = Rc::new(
            state
                .install_state
                .selected_app
                .as_ref()
                .and_then(|app| {
                    state.catalog.as_ref().map(|cat| {
                        cat.resolve_dependencies(&app.appid)
                            .into_iter()
                            .map(|d| (d.appid.clone(), d.name.clone()))
                            .collect()
                    })
                })
                .unwrap_or_default(),
        );
        let manual_added: Rc<RefCell<Vec<String>>> =
            Rc::new(RefCell::new(state.install_state.manual_added_deps.clone()));
        let manual_removed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(
            state.install_state.manual_removed_deps.clone(),
        ));
        let items_bag = Rc::new(RetainBag::new());
        let rebuild_weak: Rc<RefCell<Option<Weak<dyn Fn()>>>> = Rc::new(RefCell::new(None));

        let rebuild_items: Rc<dyn Fn()> = {
            let items_stack = items_stack.clone();
            let items_bag = Rc::clone(&items_bag);
            let revert_btn = revert_btn.clone();
            let auto_deps = Rc::clone(&auto_deps);
            let manual_added = Rc::clone(&manual_added);
            let manual_removed = Rc::clone(&manual_removed);
            let popover_state = Rc::clone(&popover_state);
            let selected_app_name = selected_app_name.clone();
            let dispatch_row = Rc::clone(dispatch);
            let rebuild_weak = Rc::clone(&rebuild_weak);

            Rc::new(move || {
                items_bag.clear();
                let old_views: Vec<Retained<NSView>> = items_stack.arrangedSubviews().to_vec();
                for v in old_views {
                    items_stack.removeArrangedSubview(&v);
                    v.removeFromSuperview();
                }

                let added_snap = manual_added.borrow().clone();
                let removed_snap = manual_removed.borrow().clone();
                revert_btn.setEnabled(!added_snap.is_empty() || !removed_snap.is_empty());

                let app_label_for_reason = selected_app_name
                    .as_deref()
                    .unwrap_or("application");

                if selected_app_name.is_none() && added_snap.is_empty() {
                    items_stack.addArrangedSubview(&make_label(
                        mtm,
                        "No application selected",
                        12.0,
                        weight_regular(),
                        &color_secondary_label(),
                    ));
                    return;
                }

                // 1. Auto-resolved dependencies (active or manually removed)
                for (dep_id, dep_name) in auto_deps.iter() {
                    let is_removed = removed_snap.contains(dep_id);
                    let reason = if is_removed {
                        "Manually removed".to_string()
                    } else {
                        format!("Required by {}", app_label_for_reason)
                    };
                    let name_color = if is_removed {
                        color_secondary_label()
                    } else {
                        color_label()
                    };

                    let row = make_horizontal_stack(mtm, 8.0);
                    let text_col = make_vertical_stack(mtm, 1.0);
                    text_col.addArrangedSubview(&make_label(
                        mtm,
                        dep_name,
                        12.0,
                        weight_medium(),
                        &name_color,
                    ));
                    text_col.addArrangedSubview(&make_label(
                        mtm,
                        &reason,
                        10.5,
                        weight_regular(),
                        &color_secondary_label(),
                    ));
                    row.addArrangedSubview(&text_col);
                    row.addArrangedSubview(&make_flexible_spacer(mtm));

                    let toggle_btn = NSButton::initWithFrame(
                        NSButton::alloc(mtm),
                        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(22.0, 22.0)),
                    );
                    toggle_btn.setButtonType(NSButtonType::MomentaryPushIn);
                    toggle_btn.setBordered(false);
                    toggle_btn.setTitle(&ns_str(""));
                    set_fixed_size(&toggle_btn, 22.0, 22.0);

                    if is_removed {
                        if let Some(img) = sf_symbol_or_fallback(
                            "arrow.uturn.backward.circle",
                            "plus.circle",
                            14.0,
                            weight_medium(),
                        ) {
                            toggle_btn.setImage(Some(&img));
                        }
                        toggle_btn.setContentTintColor(Some(&color_control_accent()));
                        toggle_btn.setToolTip(Some(&ns_str("Restore dependency")));

                        let dep_id_cb = dep_id.clone();
                        let rem_cb = Rc::clone(&manual_removed);
                        let d_cb = Rc::clone(&dispatch_row);
                        let rw_cb = Rc::clone(&rebuild_weak);
                        items_bag.bind_button(&toggle_btn, move || {
                            rem_cb.borrow_mut().retain(|id| id != &dep_id_cb);
                            d_cb(UiAction::AddInstallDependency(dep_id_cb.clone()));
                            let cb = rw_cb.borrow().as_ref().and_then(Weak::upgrade);
                            if let Some(f) = cb {
                                f();
                            }
                        });
                    } else {
                        if let Some(img) = sf_symbol("minus.circle", 14.0, weight_medium()) {
                            toggle_btn.setImage(Some(&img));
                        }
                        toggle_btn.setContentTintColor(Some(&color_system_red()));
                        toggle_btn.setToolTip(Some(&ns_str("Remove dependency")));

                        let dep_id_cb = dep_id.clone();
                        let rem_cb = Rc::clone(&manual_removed);
                        let d_cb = Rc::clone(&dispatch_row);
                        let rw_cb = Rc::clone(&rebuild_weak);
                        items_bag.bind_button(&toggle_btn, move || {
                            let mut rem = rem_cb.borrow_mut();
                            if !rem.contains(&dep_id_cb) {
                                rem.push(dep_id_cb.clone());
                            }
                            drop(rem);
                            d_cb(UiAction::RemoveInstallDependency(dep_id_cb.clone()));
                            let cb = rw_cb.borrow().as_ref().and_then(Weak::upgrade);
                            if let Some(f) = cb {
                                f();
                            }
                        });
                    }

                    row.addArrangedSubview(&toggle_btn);
                    items_stack.addArrangedSubview(&row);
                    stretch_to_parent(&row, &items_stack);
                }

                // 2. Manually added dependencies
                for added_id in &added_snap {
                    if auto_deps.iter().any(|(id, _)| id == added_id) {
                        continue;
                    }
                    let display_name = popover_state
                        .catalog
                        .as_ref()
                        .and_then(|c| c.get_by_appid(added_id))
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| added_id.clone());

                    let row = make_horizontal_stack(mtm, 8.0);
                    let text_col = make_vertical_stack(mtm, 1.0);
                    text_col.addArrangedSubview(&make_label(
                        mtm,
                        &display_name,
                        12.0,
                        weight_medium(),
                        &color_label(),
                    ));
                    text_col.addArrangedSubview(&make_label(
                        mtm,
                        "Manually added",
                        10.5,
                        weight_regular(),
                        &color_control_accent(),
                    ));
                    row.addArrangedSubview(&text_col);
                    row.addArrangedSubview(&make_flexible_spacer(mtm));

                    let remove_btn = NSButton::initWithFrame(
                        NSButton::alloc(mtm),
                        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(22.0, 22.0)),
                    );
                    remove_btn.setButtonType(NSButtonType::MomentaryPushIn);
                    remove_btn.setBordered(false);
                    remove_btn.setTitle(&ns_str(""));
                    if let Some(img) = sf_symbol("minus.circle", 14.0, weight_medium()) {
                        remove_btn.setImage(Some(&img));
                    }
                    remove_btn.setContentTintColor(Some(&color_system_red()));
                    remove_btn.setToolTip(Some(&ns_str("Remove dependency")));
                    set_fixed_size(&remove_btn, 22.0, 22.0);

                    let added_id_cb = added_id.clone();
                    let add_cb = Rc::clone(&manual_added);
                    let d_cb = Rc::clone(&dispatch_row);
                    let rw_cb = Rc::clone(&rebuild_weak);
                    items_bag.bind_button(&remove_btn, move || {
                        add_cb.borrow_mut().retain(|id| id != &added_id_cb);
                        d_cb(UiAction::RemoveInstallDependency(added_id_cb.clone()));
                        let cb = rw_cb.borrow().as_ref().and_then(Weak::upgrade);
                        if let Some(f) = cb {
                            f();
                        }
                    });

                    row.addArrangedSubview(&remove_btn);
                    items_stack.addArrangedSubview(&row);
                    stretch_to_parent(&row, &items_stack);
                }

                // 3. Selected primary application
                if let Some(ref app_name) = selected_app_name {
                    let row = make_horizontal_stack(mtm, 8.0);
                    let text_col = make_vertical_stack(mtm, 1.0);
                    text_col.addArrangedSubview(&make_label(
                        mtm,
                        app_name,
                        12.0,
                        weight_semibold(),
                        &color_label(),
                    ));
                    text_col.addArrangedSubview(&make_label(
                        mtm,
                        "Selected application",
                        10.5,
                        weight_regular(),
                        &color_secondary_label(),
                    ));
                    row.addArrangedSubview(&text_col);
                    row.addArrangedSubview(&make_flexible_spacer(mtm));
                    items_stack.addArrangedSubview(&row);
                    stretch_to_parent(&row, &items_stack);
                }
            })
        };

        *rebuild_weak.borrow_mut() = Some(Rc::downgrade(&rebuild_items));
        rebuild_items();

        // Bind Revert button
        {
            let add_rev = Rc::clone(&manual_added);
            let rem_rev = Rc::clone(&manual_removed);
            let d_rev = Rc::clone(dispatch);
            let rebuild_rev = Rc::clone(&rebuild_items);
            bag.bind_button(&revert_btn, move || {
                add_rev.borrow_mut().clear();
                rem_rev.borrow_mut().clear();
                d_rev(UiAction::RevertInstallDependencies);
                rebuild_rev();
            });
        }

        // Bind + button to open AddDependenciesPopover anchored to `plus_btn`
        {
            let extra_cb = Rc::clone(&self.extra);
            let plus_anchor = plus_btn.clone();
            let popover_state_cb = Rc::clone(&popover_state);
            let auto_deps_cb = Rc::clone(&auto_deps);
            let add_cb = Rc::clone(&manual_added);
            let rem_cb = Rc::clone(&manual_removed);
            let d_orig = Rc::clone(dispatch);
            let rebuild_plus = Rc::clone(&rebuild_items);
            bag.bind_button(&plus_btn, move || {
                let auto_inner = Rc::clone(&auto_deps_cb);
                let add_inner = Rc::clone(&add_cb);
                let rem_inner = Rc::clone(&rem_cb);
                let d_inner = Rc::clone(&d_orig);
                let rebuild_inner = Rc::clone(&rebuild_plus);
                let wrapped_dispatch: ActionDispatcher = Rc::new(move |action| {
                    if let UiAction::AddInstallDependency(ref appid) = action {
                        rem_inner.borrow_mut().retain(|id| id != appid);
                        if !auto_inner.iter().any(|(id, _)| id == appid) {
                            let mut added = add_inner.borrow_mut();
                            if !added.contains(appid) {
                                added.push(appid.clone());
                            }
                        }
                        rebuild_inner();
                    }
                    d_inner(action);
                });
                extra_cb.show_add_dependencies_popover(
                    mtm,
                    &plus_anchor,
                    &popover_state_cb,
                    &wrapped_dispatch,
                );
            });
        }

        let sep2 = make_separator(mtm);
        root.addArrangedSubview(&sep2);
        stretch_to_parent(&sep2, &root);

        // Logging Options
        let bottle_label = match &state.install_state.target_bottle {
            Some(InstallTargetBottle::Existing(b)) => b.as_str(),
            Some(InstallTargetBottle::New { name, .. }) => name.as_str(),
            None => "install",
        };
        let initial_log = state
            .install_state
            .log_file_path
            .clone()
            .unwrap_or_else(|| default_log_path(&state.user_paths.logs_dir, bottle_label));

        let log_controls = build_logging_options_section(
            mtm,
            &root,
            state.install_state.create_log_file,
            &state.install_state.log_channels,
            initial_log,
            &state.prefs.recent_logging_options,
            &env_field,
            &bag,
        );

        let spacer = make_flexible_spacer(mtm);
        root.addArrangedSubview(&spacer);

        let sep3 = make_separator(mtm);
        root.addArrangedSubview(&sep3);
        stretch_to_parent(&sep3, &root);

        // Footer
        let footer = make_horizontal_stack(mtm, 10.0);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_cancel = window.clone();
        let cancel_btn = make_push_button(mtm, "Cancel", &bag, move || {
            win_cancel.close();
        });
        cancel_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&cancel_btn);

        let dispatch_done = Rc::clone(dispatch);
        let win_done = window.clone();
        let env_done = env_field;
        let lang_done = lang_popup;
        let check_done = log_controls.create_log_check;
        let channels_done = log_controls.channels_field;
        let path_done = log_controls.log_path;

        let done_btn = make_push_button(mtm, "Done", &bag, move || {
            let extra_env = env_done.stringValue().to_string().trim().to_string();
            let lang_i = lang_done.indexOfSelectedItem() as usize;
            let language = LANGUAGES
                .get(lang_i)
                .copied()
                .unwrap_or("System Default")
                .to_string();
            let create_log_file = check_done.state() == NSControlStateValueOn;
            let log_channels = channels_done.stringValue().to_string().trim().to_string();
            let log_file_path = if create_log_file {
                Some(path_done.borrow().clone())
            } else {
                None
            };
            dispatch_done(UiAction::UpdateInstallOptions {
                extra_env,
                language,
                create_log_file,
                log_channels,
                log_file_path,
            });
            win_done.close();
        });
        done_btn.setKeyEquivalent(&ns_str("\r"));
        done_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&done_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        self.present_window("install_options", window, bag);
    }

    // -----------------------------------------------------------------------
    // 5. Preferences Window (3 Tabs)
    // -----------------------------------------------------------------------

    pub fn show_preferences_window(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let window = make_dialog_window(mtm, "CrossOver Preferences", 570.0, 420.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let prefs_rc = Rc::new(RefCell::new(state.prefs.clone()));
        let tab_view = NSTabView::initWithFrame(
            NSTabView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(530.0, 380.0)),
        );
        tab_view.setTranslatesAutoresizingMaskIntoConstraints(false);
        content.addSubview(&tab_view);
        pin_edges(&tab_view, &content, edge_insets(14.0, 16.0, 16.0, 16.0));

        // ---- Tab 1: Online Integration ----
        {
            let tab_item = unsafe {
                NSTabViewItem::initWithIdentifier(
                    NSTabViewItem::alloc(),
                    Some(&ns_str("online")),
                )
            };
            tab_item.setLabel(&ns_str("Online Integration"));

            let pane = CxFlippedView::new(mtm);
            let stack = make_vertical_stack(mtm, 14.0);
            pane.addSubview(&stack);
            pin_edges(&stack, &pane, edge_insets(20.0, 22.0, 20.0, 22.0));

            let p1 = Rc::clone(&prefs_rc);
            let d1 = Rc::clone(dispatch);
            let upd_cb = make_checkbox(
                mtm,
                "Check for CrossOver Updates",
                state.prefs.check_for_updates,
                &bag,
                move |checked| {
                    p1.borrow_mut().check_for_updates = checked;
                    d1(UiAction::SavePreferences(p1.borrow().clone()));
                },
            );
            stack.addArrangedSubview(&upd_cb);
            let upd_cap = make_wrapping_label(
                mtm,
                "Automatically check whether a newer version of CrossOver is available.",
                11.5,
                weight_regular(),
                &color_secondary_label(),
            );
            let upd_cap_row = make_indented_row(mtm, 22.0, &upd_cap);
            stack.addArrangedSubview(&upd_cap_row);
            stretch_to_parent(&upd_cap_row, &stack);

            let p2 = Rc::clone(&prefs_rc);
            let d2 = Rc::clone(dispatch);
            let rate_cb = make_checkbox(
                mtm,
                "Remind about submitting ratings",
                state.prefs.ask_for_ratings,
                &bag,
                move |checked| {
                    p2.borrow_mut().ask_for_ratings = checked;
                    d2(UiAction::SavePreferences(p2.borrow().clone()));
                },
            );
            stack.addArrangedSubview(&rate_cb);
            let rate_cap = make_wrapping_label(
                mtm,
                "Prompt you to share compatibility ratings after installing and running Windows applications.",
                11.5,
                weight_regular(),
                &color_secondary_label(),
            );
            let rate_cap_row = make_indented_row(mtm, 22.0, &rate_cap);
            stack.addArrangedSubview(&rate_cap_row);
            stretch_to_parent(&rate_cap_row, &stack);

            tab_item.setView(Some(&pane));
            tab_view.addTabViewItem(&tab_item);
        }

        // ---- Tab 2: System Integration ----
        {
            let tab_item = unsafe {
                NSTabViewItem::initWithIdentifier(
                    NSTabViewItem::alloc(),
                    Some(&ns_str("system")),
                )
            };
            tab_item.setLabel(&ns_str("System Integration"));

            let pane = CxFlippedView::new(mtm);
            let stack = make_vertical_stack(mtm, 16.0);
            pane.addSubview(&stack);
            pin_edges(&stack, &pane, edge_insets(20.0, 22.0, 20.0, 22.0));

            let default_bottles = state
                .user_paths
                .cx_home
                .join("Bottles")
                .display()
                .to_string();
            let default_programs = state
                .user_paths
                .home
                .join("Applications/CrossOver")
                .display()
                .to_string();

            // Bottle Folder
            {
                let lbl = make_label(
                    mtm,
                    &state.user_paths.bottles_dir.display().to_string(),
                    12.0,
                    weight_regular(),
                    &color_secondary_label(),
                );
                let p_choose = Rc::clone(&prefs_rc);
                let d_choose = Rc::clone(dispatch);
                let lbl_choose = lbl.clone();
                let choose_btn = make_push_button(mtm, "Choose…", &bag, move || {
                    if let Some(dir) = pick_open_file(mtm, "Choose Bottle Folder", &[], true) {
                        lbl_choose.setStringValue(&ns_str(&dir.display().to_string()));
                        p_choose.borrow_mut().bottle_dir = Some(dir);
                        d_choose(UiAction::SavePreferences(p_choose.borrow().clone()));
                    }
                });
                let p_reset = Rc::clone(&prefs_rc);
                let d_reset = Rc::clone(dispatch);
                let lbl_reset = lbl.clone();
                let reset_btn = make_push_button(mtm, "Reset", &bag, move || {
                    lbl_reset.setStringValue(&ns_str(&default_bottles));
                    p_reset.borrow_mut().bottle_dir = None;
                    d_reset(UiAction::SavePreferences(p_reset.borrow().clone()));
                });
                add_path_pref_block(mtm, &stack, "Bottle Folder:", &lbl, &choose_btn, &reset_btn);
            }

            // Programs Folder
            {
                let lbl = make_label(
                    mtm,
                    &state.user_paths.programs_dir.display().to_string(),
                    12.0,
                    weight_regular(),
                    &color_secondary_label(),
                );
                let p_choose = Rc::clone(&prefs_rc);
                let d_choose = Rc::clone(dispatch);
                let lbl_choose = lbl.clone();
                let choose_btn = make_push_button(mtm, "Choose…", &bag, move || {
                    if let Some(dir) = pick_open_file(mtm, "Choose Programs Folder", &[], true) {
                        lbl_choose.setStringValue(&ns_str(&dir.display().to_string()));
                        p_choose.borrow_mut().programs_dir = Some(dir);
                        d_choose(UiAction::SavePreferences(p_choose.borrow().clone()));
                    }
                });
                let p_reset = Rc::clone(&prefs_rc);
                let d_reset = Rc::clone(dispatch);
                let lbl_reset = lbl.clone();
                let reset_btn = make_push_button(mtm, "Reset", &bag, move || {
                    lbl_reset.setStringValue(&ns_str(&default_programs));
                    p_reset.borrow_mut().programs_dir = None;
                    d_reset(UiAction::SavePreferences(p_reset.borrow().clone()));
                });
                add_path_pref_block(mtm, &stack, "Programs Folder:", &lbl, &choose_btn, &reset_btn);
            }

            // Wine Engine Root ($CX_ROOT)
            {
                let engine_text = state
                    .prefs
                    .engine_root
                    .as_ref()
                    .or_else(|| state.engine_paths.as_ref().map(|e| &e.cx_root))
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "Not detected".to_string());
                let lbl = make_label(
                    mtm,
                    &engine_text,
                    12.0,
                    weight_regular(),
                    &color_secondary_label(),
                );
                let p_choose = Rc::clone(&prefs_rc);
                let d_choose = Rc::clone(dispatch);
                let lbl_choose = lbl.clone();
                let choose_btn = make_push_button(mtm, "Choose…", &bag, move || {
                    if let Some(dir) =
                        pick_open_file(mtm, "Choose Wine Engine Root ($CX_ROOT)", &[], true)
                    {
                        lbl_choose.setStringValue(&ns_str(&dir.display().to_string()));
                        p_choose.borrow_mut().engine_root = Some(dir);
                        d_choose(UiAction::SavePreferences(p_choose.borrow().clone()));
                    }
                });
                let p_auto = Rc::clone(&prefs_rc);
                let d_auto = Rc::clone(dispatch);
                let lbl_auto = lbl.clone();
                let auto_btn = make_push_button(mtm, "Auto-Detect", &bag, move || {
                    p_auto.borrow_mut().engine_root = None;
                    let detected = EnginePaths::discover(None)
                        .map(|e| e.cx_root.display().to_string())
                        .unwrap_or_else(|| "Not detected".to_string());
                    lbl_auto.setStringValue(&ns_str(&detected));
                    d_auto(UiAction::SavePreferences(p_auto.borrow().clone()));
                });
                add_path_pref_block(
                    mtm,
                    &stack,
                    "Wine Engine Root ($CX_ROOT):",
                    &lbl,
                    &choose_btn,
                    &auto_btn,
                );
            }

            tab_item.setView(Some(&pane));
            tab_view.addTabViewItem(&tab_item);
        }

        // ---- Tab 3: Installer Assistant ----
        {
            let tab_item = unsafe {
                NSTabViewItem::initWithIdentifier(
                    NSTabViewItem::alloc(),
                    Some(&ns_str("installer")),
                )
            };
            tab_item.setLabel(&ns_str("Installer Assistant"));

            let pane = CxFlippedView::new(mtm);
            let stack = make_vertical_stack(mtm, 11.0);
            pane.addSubview(&stack);
            pin_edges(&stack, &pane, edge_insets(18.0, 22.0, 18.0, 22.0));

            let p1 = Rc::clone(&prefs_rc);
            let d1 = Rc::clone(dispatch);
            let exe_cb = make_checkbox(
                mtm,
                "Launch Installer Assistant when CrossOver opens a .exe file",
                state.prefs.install_exe_files,
                &bag,
                move |checked| {
                    p1.borrow_mut().install_exe_files = checked;
                    d1(UiAction::SavePreferences(p1.borrow().clone()));
                },
            );
            stack.addArrangedSubview(&exe_cb);

            let p2 = Rc::clone(&prefs_rc);
            let d2 = Rc::clone(dispatch);
            let bit32_cb = make_checkbox(
                mtm,
                "Enable deprecated 32-bit bottles",
                state.prefs.enable_32bit_bottles,
                &bag,
                move |checked| {
                    p2.borrow_mut().enable_32bit_bottles = checked;
                    d2(UiAction::SavePreferences(p2.borrow().clone()));
                },
            );
            stack.addArrangedSubview(&bit32_cb);

            let dep_warn = make_wrapping_label(
                mtm,
                "32-bit bottles are deprecated and will be removed in CrossOver 27. Use 64-bit bottles for new installations.",
                11.0,
                weight_medium(),
                &color_system_orange(),
            );
            let dep_warn_row = make_indented_row(mtm, 22.0, &dep_warn);
            stack.addArrangedSubview(&dep_warn_row);
            stretch_to_parent(&dep_warn_row, &stack);

            let p3 = Rc::clone(&prefs_rc);
            let d3 = Rc::clone(dispatch);
            let recipes_cb = make_checkbox(
                mtm,
                "Automatically download new installation recipes",
                state.prefs.auto_update_crossties,
                &bag,
                move |checked| {
                    p3.borrow_mut().auto_update_crossties = checked;
                    d3(UiAction::SavePreferences(p3.borrow().clone()));
                },
            );
            stack.addArrangedSubview(&recipes_cb);

            let p4 = Rc::clone(&prefs_rc);
            let d4 = Rc::clone(dispatch);
            let hide_cb = make_checkbox(
                mtm,
                "Hide entries for untested and known-not-to-work software",
                state.prefs.hide_untested_apps,
                &bag,
                move |checked| {
                    p4.borrow_mut().hide_untested_apps = checked;
                    d4(UiAction::SavePreferences(p4.borrow().clone()));
                },
            );
            stack.addArrangedSubview(&hide_cb);

            let sep = make_separator(mtm);
            stack.addArrangedSubview(&sep);
            stretch_to_parent(&sep, &stack);

            let cache_bytes = dir_size_bytes(&state.user_paths.installer_cache_dir);
            let cache_title = make_label(
                mtm,
                "Cache of downloaded installers:",
                13.0,
                weight_medium(),
                &color_label(),
            );
            stack.addArrangedSubview(&cache_title);

            let cache_row = make_horizontal_stack(mtm, 8.0);
            let cache_size_lbl = make_label(
                mtm,
                &format_bytes(cache_bytes),
                12.0,
                weight_regular(),
                &color_secondary_label(),
            );
            cache_row.addArrangedSubview(&cache_size_lbl);
            cache_row.addArrangedSubview(&make_flexible_spacer(mtm));

            let d_clear = Rc::clone(dispatch);
            let lbl_clear = cache_size_lbl.clone();
            let clear_btn = make_push_button(mtm, "Clear", &bag, move || {
                d_clear(UiAction::ClearInstallerCache);
                lbl_clear.setStringValue(&ns_str("0 B"));
            });
            cache_row.addArrangedSubview(&clear_btn);

            let d_open = Rc::clone(dispatch);
            let open_btn = make_push_button(mtm, "Open in Finder", &bag, move || {
                d_open(UiAction::OpenInstallerCacheInFinder);
            });
            cache_row.addArrangedSubview(&open_btn);

            stack.addArrangedSubview(&cache_row);
            stretch_to_parent(&cache_row, &stack);

            tab_item.setView(Some(&pane));
            tab_view.addTabViewItem(&tab_item);
        }

        self.present_window("preferences", window, bag);
    }

    // -----------------------------------------------------------------------
    // 6. Submit Compatibility Rating Window
    // -----------------------------------------------------------------------

    pub fn show_submit_rating_window(&self, mtm: MainThreadMarker, app_name: &str) {
        let window = make_dialog_window(mtm, "Submit Compatibility Rating", 440.0, 310.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 18.0, 20.0));

        root.addArrangedSubview(&make_label(
            mtm,
            &format!("Rate {}", app_name),
            16.0,
            weight_bold(),
            &color_label(),
        ));

        let rating_cell = Rc::new(Cell::new(5u8));
        let stars_row = make_horizontal_stack(mtm, 6.0);
        let mut star_buttons: Vec<Retained<NSButton>> = Vec::with_capacity(5);
        for _ in 0..5 {
            let btn = NSButton::initWithFrame(
                NSButton::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(26.0, 26.0)),
            );
            btn.setButtonType(NSButtonType::MomentaryPushIn);
            btn.setBordered(false);
            btn.setTitle(&ns_str(""));
            set_fixed_size(&btn, 26.0, 26.0);
            stars_row.addArrangedSubview(&btn);
            star_buttons.push(btn);
        }

        let desc_label = make_label(mtm, "Runs Great", 13.0, weight_semibold(), &color_label());
        stars_row.addArrangedSubview(&desc_label);
        root.addArrangedSubview(&stars_row);

        let update_stars = Rc::new({
            let buttons = star_buttons.clone();
            let desc = desc_label.clone();
            move |rating: u8| {
                let filled = sf_symbol("star.fill", 18.0, weight_regular());
                let empty = sf_symbol("star", 18.0, weight_regular());
                let yellow = color_system_yellow();
                let muted = color_tertiary_label();
                for (idx, b) in buttons.iter().enumerate() {
                    if (idx as u8) < rating {
                        if let Some(ref img) = filled {
                            b.setImage(Some(img));
                        }
                        b.setContentTintColor(Some(&yellow));
                    } else {
                        if let Some(ref img) = empty {
                            b.setImage(Some(img));
                        }
                        b.setContentTintColor(Some(&muted));
                    }
                }
                desc.setStringValue(&ns_str(rating_description(rating)));
            }
        });
        update_stars(5);

        for (idx, btn) in star_buttons.iter().enumerate() {
            let star_val = (idx + 1) as u8;
            let rc = Rc::clone(&rating_cell);
            let upd = Rc::clone(&update_stars);
            bag.bind_button(btn, move || {
                rc.set(star_val);
                upd(star_val);
            });
        }

        // Notes field (280-char limit with counter)
        let notes_header = make_horizontal_stack(mtm, 8.0);
        notes_header.addArrangedSubview(&make_label(
            mtm,
            "Notes (optional):",
            12.0,
            weight_medium(),
            &color_secondary_label(),
        ));
        notes_header.addArrangedSubview(&make_flexible_spacer(mtm));
        let counter_label = make_label(
            mtm,
            "0 / 280",
            11.0,
            weight_regular(),
            &color_secondary_label(),
        );
        notes_header.addArrangedSubview(&counter_label);
        root.addArrangedSubview(&notes_header);
        stretch_to_parent(&notes_header, &root);

        let notes_field = NSTextField::initWithFrame(
            NSTextField::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 86.0)),
        );
        notes_field.setEditable(true);
        notes_field.setSelectable(true);
        notes_field.setBezeled(true);
        notes_field.setFont(Some(&font_system(12.5)));
        notes_field.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        notes_field.setMaximumNumberOfLines(0);
        notes_field.setPlaceholderString(Some(&ns_str(
            "Share tips, graphics settings, or issues you encountered…",
        )));
        notes_field.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&notes_field, 86.0);
        root.addArrangedSubview(&notes_field);
        stretch_to_parent(&notes_field, &root);

        let counter_cb = counter_label.clone();
        let notes_cb = notes_field.clone();
        let notes_delegate = CxTextFieldDelegate::on_change(mtm, move |text| {
            let count = text.chars().count();
            if count > 280 {
                let truncated: String = text.chars().take(280).collect();
                notes_cb.setStringValue(&ns_str(&truncated));
                counter_cb.setStringValue(&ns_str("280 / 280"));
            } else {
                counter_cb.setStringValue(&ns_str(&format!("{} / 280", count)));
            }
        });
        notes_delegate.attach_to_text_field(&notes_field);
        bag.push(notes_delegate);

        let spacer = make_flexible_spacer(mtm);
        root.addArrangedSubview(&spacer);

        let sep = make_separator(mtm);
        root.addArrangedSubview(&sep);
        stretch_to_parent(&sep, &root);

        // Footer
        let footer = make_horizontal_stack(mtm, 10.0);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_cancel = window.clone();
        let cancel_btn = make_push_button(mtm, "Cancel", &bag, move || {
            win_cancel.close();
        });
        cancel_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&cancel_btn);

        let win_submit = window.clone();
        let app_owned = app_name.to_string();
        let rating_submit = rating_cell;
        let submit_btn = make_push_button(mtm, "Submit Rating", &bag, move || {
            let r = rating_submit.get();
            win_submit.close();
            show_alert(
                mtm,
                "Rating Saved",
                &format!(
                    "Thank you for rating {} ({} / 5 — {}).",
                    app_owned,
                    r,
                    rating_description(r)
                ),
                false,
            );
        });
        submit_btn.setKeyEquivalent(&ns_str("\r"));
        submit_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&submit_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        self.present_window("submit_rating", window, bag);
    }

    // -----------------------------------------------------------------------
    // 8a. About Window
    // -----------------------------------------------------------------------

    pub fn show_about_window(&self, mtm: MainThreadMarker, engine: Option<&EnginePaths>) {
        let window = make_dialog_window(mtm, "About CrossOver", 380.0, 290.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 8.0);
        root.setAlignment(NSLayoutAttribute::CenterX);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(22.0, 24.0, 20.0, 24.0));

        let icon = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(72.0, 72.0)),
        );
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        if let Some(img) = load_crossover_icon(engine) {
            icon.setImage(Some(&img));
        }
        set_fixed_size(&icon, 72.0, 72.0);
        root.addArrangedSubview(&icon);

        root.addArrangedSubview(&make_label(
            mtm,
            "CrossOver",
            20.0,
            weight_bold(),
            &color_label(),
        ));

        let ver = engine
            .map(|e| e.product_version())
            .unwrap_or_else(|| "26.3.0".to_string());
        let build = engine
            .map(|e| e.build_timestamp())
            .unwrap_or_else(|| "Rust/AppKit".to_string());
        root.addArrangedSubview(&make_label(
            mtm,
            &format!("Version {} ({})", ver, build),
            12.0,
            weight_regular(),
            &color_secondary_label(),
        ));

        let engine_str = engine
            .map(|e| format!("Engine: {}", e.cx_root.display()))
            .unwrap_or_else(|| "Engine: Not configured".to_string());
        let eng_lbl = make_wrapping_label(
            mtm,
            &engine_str,
            11.0,
            weight_regular(),
            &color_secondary_label(),
        );
        root.addArrangedSubview(&eng_lbl);

        root.addArrangedSubview(&make_wrapping_label(
            mtm,
            "Native Rust & AppKit remake compatible with CrossOver 26.3 bottles and CrossTie recipes.",
            11.0,
            weight_regular(),
            &color_tertiary_label(),
        ));

        self.present_window("about", window, bag);
    }

    // -----------------------------------------------------------------------
    // 8b. License Window
    // -----------------------------------------------------------------------

    pub fn show_license_window(&self, mtm: MainThreadMarker, engine: Option<&EnginePaths>) {
        let window = make_dialog_window(mtm, "CrossOver License & Open Source Notices", 580.0, 440.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(16.0, 18.0, 16.0, 18.0));

        let license_text = engine
            .and_then(|e| std::fs::read_to_string(e.license_txt()).ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                "CrossOver-RS — Native macOS AppKit frontend for Wine / CrossOver bottles.\n\n\
                 Wine is licensed under the GNU Lesser General Public License (LGPL-2.1+).\n\
                 DXVK, DXMT, MoltenVK, and other bundled translation layers retain their respective open-source licenses.\n\n\
                 No license.txt was found at the configured engine root."
                    .to_string()
            });

        let scroll = make_readonly_text_scroll(mtm, &license_text, 11.5);
        root.addArrangedSubview(&scroll);
        stretch_to_parent(&scroll, &root);

        let footer = make_horizontal_stack(mtm, 10.0);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));
        let win_close = window.clone();
        let close_btn = make_push_button(mtm, "Close", &bag, move || {
            win_close.close();
        });
        close_btn.setKeyEquivalent(&ns_str("\r"));
        footer.addArrangedSubview(&close_btn);
        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        self.present_window("license", window, bag);
    }
}

// ---------------------------------------------------------------------------
// 7. Shutdown Dialog & 8. Native File Pickers / Alerts
// ---------------------------------------------------------------------------

pub fn show_shutdown_dialog(mtm: MainThreadMarker, running_bottles: &[String]) -> ShutdownChoice {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&ns_str("Windows applications are still running"));
    let list = if running_bottles.is_empty() {
        "One or more bottles have active Windows processes.".to_string()
    } else {
        format!(
            "The following bottles are still running: {}.\n\nWaiting allows Windows applications to save data before exiting.",
            running_bottles.join(", ")
        )
    };
    alert.setInformativeText(&ns_str(&list));
    alert.addButtonWithTitle(&ns_str("Wait and Quit"));
    let force_btn = alert.addButtonWithTitle(&ns_str("Force Quit"));
    force_btn.setHasDestructiveAction(true);
    alert.addButtonWithTitle(&ns_str("Cancel"));

    let resp = alert.runModal();
    if resp == NSAlertFirstButtonReturn {
        ShutdownChoice::WaitAndQuit
    } else if resp == NSAlertSecondButtonReturn {
        ShutdownChoice::ForceQuit
    } else {
        ShutdownChoice::Cancel
    }
}

pub fn pick_open_file(
    mtm: MainThreadMarker,
    title: &str,
    allowed_exts: &[&str],
    can_choose_dirs: bool,
) -> Option<PathBuf> {
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setTitle(Some(&ns_str(title)));
    panel.setCanChooseFiles(!can_choose_dirs);
    panel.setCanChooseDirectories(can_choose_dirs);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(can_choose_dirs);

    if !allowed_exts.is_empty() && !can_choose_dirs {
        let ns_exts: Vec<Retained<NSString>> = allowed_exts.iter().map(|e| ns_str(e)).collect();
        let arr = NSArray::from_retained_slice(&ns_exts);
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&arr));
    }

    if panel.runModal() == NSModalResponseOK {
        panel
            .URL()
            .and_then(|u| u.path())
            .map(|p| PathBuf::from(p.to_string()))
    } else {
        None
    }
}

pub fn pick_save_file(mtm: MainThreadMarker, title: &str, default_name: &str) -> Option<PathBuf> {
    let panel = NSSavePanel::savePanel(mtm);
    panel.setTitle(Some(&ns_str(title)));
    panel.setNameFieldStringValue(&ns_str(default_name));
    panel.setCanCreateDirectories(true);

    if panel.runModal() == NSModalResponseOK {
        panel
            .URL()
            .and_then(|u| u.path())
            .map(|p| PathBuf::from(p.to_string()))
    } else {
        None
    }
}

pub fn show_alert(mtm: MainThreadMarker, title: &str, message: &str, is_error: bool) {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(if is_error {
        NSAlertStyle::Critical
    } else {
        NSAlertStyle::Informational
    });
    alert.setMessageText(&ns_str(title));
    alert.setInformativeText(&ns_str(message));
    alert.addButtonWithTitle(&ns_str("OK"));
    let _ = alert.runModal();
}

pub fn show_confirm_alert(
    mtm: MainThreadMarker,
    title: &str,
    message: &str,
    confirm_label: &str,
    destructive: bool,
) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(if destructive {
        NSAlertStyle::Critical
    } else {
        NSAlertStyle::Warning
    });
    alert.setMessageText(&ns_str(title));
    alert.setInformativeText(&ns_str(message));
    let confirm_btn = alert.addButtonWithTitle(&ns_str(confirm_label));
    if destructive {
        confirm_btn.setHasDestructiveAction(true);
    }
    alert.addButtonWithTitle(&ns_str("Cancel"));
    alert.runModal() == NSAlertFirstButtonReturn
}

// ---------------------------------------------------------------------------
// Internal UI Builders & Helpers
// ---------------------------------------------------------------------------

fn make_dialog_window(mtm: MainThreadMarker, title: &str, width: f64, height: f64) -> Retained<NSWindow> {
    let mask = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable;
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect,
            mask,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // Prevent AppKit from over-releasing when closed while Retained<NSWindow> holds a reference.
    unsafe {
        window.setReleasedWhenClosed(false);
    }
    window.setTitle(&ns_str(title));
    window
}

fn make_editable_field(mtm: MainThreadMarker, initial: &str, placeholder: &str) -> Retained<NSTextField> {
    let field = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(260.0, 24.0)),
    );
    field.setEditable(true);
    field.setSelectable(true);
    field.setBezeled(true);
    field.setFont(Some(&font_system(13.0)));
    field.setStringValue(&ns_str(initial));
    field.setPlaceholderString(Some(&ns_str(placeholder)));
    field.setTranslatesAutoresizingMaskIntoConstraints(false);
    field
}

fn make_popup(mtm: MainThreadMarker) -> Retained<NSPopUpButton> {
    let popup = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(240.0, 26.0)),
        false,
    );
    popup.setTranslatesAutoresizingMaskIntoConstraints(false);
    popup
}

fn make_disabled_header_item(mtm: MainThreadMarker, title: &str) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &ns_str(title),
            None,
            &ns_str(""),
        )
    };
    item.setEnabled(false);
    item
}

fn make_form_row(
    mtm: MainThreadMarker,
    label_text: &str,
    label_width: f64,
    control: &NSView,
) -> Retained<objc2_app_kit::NSStackView> {
    let row = make_horizontal_stack(mtm, 8.0);
    let label = make_label(mtm, label_text, 13.0, weight_regular(), &color_label());
    label.setAlignment(objc2_app_kit::NSTextAlignment::Right);
    set_fixed_width(&label, label_width);
    row.addArrangedSubview(&label);
    row.addArrangedSubview(control);
    row
}

fn make_indented_row(
    mtm: MainThreadMarker,
    indent: f64,
    view: &NSView,
) -> Retained<objc2_app_kit::NSStackView> {
    let row = make_horizontal_stack(mtm, 0.0);
    let pad = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(indent, 1.0)),
    );
    set_fixed_width(&pad, indent);
    row.addArrangedSubview(&pad);
    row.addArrangedSubview(view);
    row
}

fn make_flexible_spacer(mtm: MainThreadMarker) -> Retained<NSView> {
    let v = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0)),
    );
    v.setTranslatesAutoresizingMaskIntoConstraints(false);
    v.setContentHuggingPriority_forOrientation(
        1.0,
        objc2_app_kit::NSLayoutConstraintOrientation::Horizontal,
    );
    v.setContentHuggingPriority_forOrientation(
        1.0,
        objc2_app_kit::NSLayoutConstraintOrientation::Vertical,
    );
    v
}

fn stretch_to_parent(child: &NSView, parent: &NSView) {
    let c1 = child
        .leadingAnchor()
        .constraintEqualToAnchor(&parent.leadingAnchor());
    let c2 = child
        .trailingAnchor()
        .constraintEqualToAnchor(&parent.trailingAnchor());
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[c1, c2]));
}

fn make_env_presets_popup(
    mtm: MainThreadMarker,
    env_field: &Retained<NSTextField>,
    bag: &RetainBag,
) -> Retained<NSPopUpButton> {
    let popup = make_popup(mtm);
    popup.addItemWithTitle(&ns_str("Add Environment Variable…"));
    for (label, _) in ENV_PRESETS {
        popup.addItemWithTitle(&ns_str(label));
    }
    popup.selectItemAtIndex(0);

    let field_cb = env_field.clone();
    let popup_cb = popup.clone();
    bag.bind_popup(&popup, move |idx| {
        if idx > 0 {
            if let Some((_, kv)) = ENV_PRESETS.get((idx - 1) as usize) {
                append_env_entry(&field_cb, kv);
            }
            popup_cb.selectItemAtIndex(0);
        }
    });
    popup
}

struct LoggingControls {
    create_log_check: Retained<NSButton>,
    channels_field: Retained<NSTextField>,
    log_path: Rc<RefCell<PathBuf>>,
}

#[allow(clippy::too_many_arguments)]
fn build_logging_options_section(
    mtm: MainThreadMarker,
    parent: &objc2_app_kit::NSStackView,
    initial_enabled: bool,
    initial_channels: &str,
    initial_log_path: PathBuf,
    recent_channels: &[String],
    env_field: &Retained<NSTextField>,
    bag: &RetainBag,
) -> LoggingControls {
    parent.addArrangedSubview(&make_section_header(mtm, "Logging Options"));

    let check = make_checkbox(mtm, "Create log file", initial_enabled, bag, |_| {});
    let check_row = make_indented_row(mtm, 158.0, &check);
    parent.addArrangedSubview(&check_row);
    stretch_to_parent(&check_row, parent);

    let channels_field = make_editable_field(mtm, initial_channels, "+relay,+msi");
    let ch_row = make_form_row(mtm, "Wine logging channels:", 150.0, &channels_field);
    parent.addArrangedSubview(&ch_row);
    stretch_to_parent(&ch_row, parent);

    // Presets popup
    #[derive(Clone)]
    enum LogMenuEntry {
        None,
        Clear,
        Preset(usize),
        Recent(String),
    }
    let preset_popup = make_popup(mtm);
    preset_popup.setAutoenablesItems(false);
    let mut entries: Vec<LogMenuEntry> = Vec::new();

    preset_popup.addItemWithTitle(&ns_str("Add Logging Channels to Diagnose…"));
    entries.push(LogMenuEntry::None);

    preset_popup.addItemWithTitle(&ns_str("Clear Logging Channels"));
    entries.push(LogMenuEntry::Clear);

    if let Some(menu) = preset_popup.menu() {
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        entries.push(LogMenuEntry::None);
    }

    for (i, preset) in LOGGING_PRESETS.iter().enumerate() {
        preset_popup.addItemWithTitle(&ns_str(preset.name));
        entries.push(LogMenuEntry::Preset(i));
    }

    if !recent_channels.is_empty() {
        if let Some(menu) = preset_popup.menu() {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            entries.push(LogMenuEntry::None);

            menu.addItem(&make_disabled_header_item(mtm, "Recent Channels"));
            entries.push(LogMenuEntry::None);

            for recent in recent_channels {
                preset_popup.addItemWithTitle(&ns_str(recent));
                entries.push(LogMenuEntry::Recent(recent.clone()));
            }
        }
    }
    preset_popup.selectItemAtIndex(0);

    let ch_cb = channels_field.clone();
    let env_cb = env_field.clone();
    let check_cb = check.clone();
    let pop_cb = preset_popup.clone();
    bag.bind_popup(&preset_popup, move |idx| {
        if let Some(entry) = entries.get(idx as usize) {
            match entry {
                LogMenuEntry::None => {}
                LogMenuEntry::Clear => {
                    ch_cb.setStringValue(&ns_str(""));
                }
                LogMenuEntry::Preset(p_idx) => {
                    if let Some(preset) = LOGGING_PRESETS.get(*p_idx) {
                        append_channels(&ch_cb, preset.channels);
                        for (k, v) in preset.extra_env {
                            append_env_entry(&env_cb, &format!("{}={}", k, v));
                        }
                        check_cb.setState(NSControlStateValueOn);
                    }
                }
                LogMenuEntry::Recent(chan) => {
                    append_channels(&ch_cb, chan);
                    check_cb.setState(NSControlStateValueOn);
                }
            }
        }
        pop_cb.selectItemAtIndex(0);
    });

    let preset_row = make_indented_row(mtm, 158.0, &preset_popup);
    parent.addArrangedSubview(&preset_row);
    stretch_to_parent(&preset_row, parent);

    // Log file path row
    let log_path_rc = Rc::new(RefCell::new(initial_log_path.clone()));
    let path_label = make_label(
        mtm,
        &initial_log_path.display().to_string(),
        11.5,
        weight_regular(),
        &color_secondary_label(),
    );
    let path_hbox = make_horizontal_stack(mtm, 8.0);
    path_hbox.addArrangedSubview(&path_label);

    let path_rc_btn = Rc::clone(&log_path_rc);
    let path_lbl_btn = path_label.clone();
    let change_btn = make_push_button(mtm, "Change…", bag, move || {
        let def_name = path_rc_btn
            .borrow()
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("CrossOver.cxlog")
            .to_string();
        if let Some(mut chosen) = pick_save_file(mtm, "Save Wine Log File", &def_name) {
            if chosen.extension().is_none() {
                chosen.set_extension("cxlog");
            }
            path_lbl_btn.setStringValue(&ns_str(&chosen.display().to_string()));
            *path_rc_btn.borrow_mut() = chosen;
        }
    });
    set_fixed_width(&change_btn, 84.0);
    path_hbox.addArrangedSubview(&change_btn);

    let log_row = make_form_row(mtm, "Log file:", 150.0, &path_hbox);
    parent.addArrangedSubview(&log_row);
    stretch_to_parent(&log_row, parent);

    LoggingControls {
        create_log_check: check,
        channels_field,
        log_path: log_path_rc,
    }
}

fn add_path_pref_block(
    mtm: MainThreadMarker,
    stack: &objc2_app_kit::NSStackView,
    title: &str,
    path_label: &NSTextField,
    choose_btn: &NSButton,
    reset_btn: &NSButton,
) {
    let block = make_vertical_stack(mtm, 4.0);
    block.addArrangedSubview(&make_label(mtm, title, 13.0, weight_medium(), &color_label()));

    let row = make_horizontal_stack(mtm, 8.0);
    row.addArrangedSubview(path_label);
    row.addArrangedSubview(&make_flexible_spacer(mtm));
    row.addArrangedSubview(choose_btn);
    row.addArrangedSubview(reset_btn);
    block.addArrangedSubview(&row);
    stretch_to_parent(&row, &block);

    stack.addArrangedSubview(&block);
    stretch_to_parent(&block, stack);
}

fn make_readonly_text_scroll(mtm: MainThreadMarker, text: &str, font_size: f64) -> Retained<NSScrollView> {
    let scroll = NSScrollView::initWithFrame(
        NSScrollView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(500.0, 320.0)),
    );
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(false);
    scroll.setAutohidesScrollers(true);
    scroll.setTranslatesAutoresizingMaskIntoConstraints(false);

    let tv = NSTextView::initWithFrame(
        NSTextView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(500.0, 320.0)),
    );
    tv.setEditable(false);
    tv.setSelectable(true);
    tv.setFont(Some(&font_mono(font_size)));
    tv.setString(&ns_str(text));
    tv.setVerticallyResizable(true);
    tv.setHorizontallyResizable(false);
    tv.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);

    scroll.setDocumentView(Some(&tv));
    scroll
}

fn append_env_entry(field: &NSTextField, entry: &str) {
    let cur = field.stringValue().to_string();
    let trimmed = cur.trim();
    if trimmed.split_whitespace().any(|tok| tok == entry) {
        return;
    }
    let next = if trimmed.is_empty() {
        entry.to_string()
    } else {
        format!("{} {}", trimmed, entry)
    };
    field.setStringValue(&ns_str(&next));
}

fn append_channels(field: &NSTextField, channels: &str) {
    let cur = field.stringValue().to_string();
    let mut existing: Vec<String> = cur
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    for ch in channels.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !existing.iter().any(|e| e == ch) {
            existing.push(ch.to_string());
        }
    }
    field.setStringValue(&ns_str(&existing.join(",")));
}

fn rating_description(rating: u8) -> &'static str {
    match rating {
        5 => "Runs Great",
        4 => "Runs Well",
        3 => "Limited Functionality",
        2 => "Installs, Will Not Run",
        1 => "Will Not Install",
        _ => "Untested",
    }
}

fn split_command_and_args(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') {
        if let Some(end) = trimmed[1..].find('"') {
            let exe = trimmed[1..1 + end].to_string();
            let rest = trimmed[2 + end..].trim().to_string();
            return (exe, rest);
        }
    }
    if Path::new(trimmed).exists() {
        return (trimmed.to_string(), String::new());
    }
    match trimmed.split_once(char::is_whitespace) {
        Some((exe, rest)) => (exe.to_string(), rest.trim().to_string()),
        None => (trimmed.to_string(), String::new()),
    }
}

fn split_shell_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut chars = raw.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut token = String::new();
        let mut quote: Option<char> = None;
        while let Some(ch) = chars.next() {
            if let Some(q) = quote {
                if ch == q {
                    quote = None;
                } else {
                    token.push(ch);
                }
            } else if ch == '"' || ch == '\'' {
                quote = Some(ch);
            } else if ch.is_whitespace() {
                break;
            } else {
                token.push(ch);
            }
        }
        if !token.is_empty() {
            args.push(token);
        }
    }
    args
}

fn dir_size_bytes(path: &Path) -> u64 {
    if !path.exists() {
        return 0;
    }
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            } else if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if bytes == 0 {
        "0 B".to_string()
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}
