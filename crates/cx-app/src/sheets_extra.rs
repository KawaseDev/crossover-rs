#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;

use cx_core::{
    validate_bottle_name, AppPreferences, BottleInfo, BottleTemplate, FrameGenMode, Fsr4Mode,
    OptiScalerConfig, ProxyDllName,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{sel, AnyThread, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertSecondButtonReturn, NSAlertStyle, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSBezelStyle, NSBorderType, NSButton, NSButtonType, NSControlStateValueOff,
    NSControlStateValueOn, NSImageScaling, NSImageView, NSLayoutAttribute, NSLayoutConstraint,
    NSLayoutConstraintOrientation, NSLineBreakMode, NSModalResponseOK, NSOpenPanel, NSPopUpButton,
    NSPopover, NSPopoverBehavior, NSProgressIndicator, NSProgressIndicatorStyle, NSScrollView,
    NSSearchField, NSSecureTextField, NSStackView, NSTextAlignment, NSTextField, NSTextView,
    NSView, NSViewController, NSWindow, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSDictionary, NSPoint, NSRange, NSRect,
    NSRectEdge, NSSize, NSTimer, NSURL,
};

use crate::sheets::pick_open_file;
use crate::state::{ActionDispatcher, AppState, UiAction};
use crate::theme::{
    color_control_accent, color_label, color_link, color_secondary_label, color_selection_pill,
    color_system_green, color_system_orange, color_system_red, color_system_yellow,
    color_tertiary_label, color_text_background, edge_insets, font_mono, font_system,
    load_crossover_icon, load_exe_icon, make_horizontal_stack, make_label, make_separator,
    make_vertical_stack, make_wrapping_label, ns_str, pin_edges, set_fixed_height, set_fixed_size,
    set_fixed_width, sf_symbol, weight_bold, weight_medium, weight_regular, weight_semibold,
};
use crate::widgets::{
    make_checkbox, make_push_button, make_scroll_view, CxActionTarget, CxClickableView,
    CxFlippedView, CxTextFieldDelegate, RetainBag,
};

const PUBLISHED_BOTTLES_DIR: &str = "/Library/Application Support/CrossOver/Bottles";
const FORGOT_PASSWORD_URL: &str = "https://www.codeweavers.com/account/reset-password";
const APPLE_SLA_URL: &str = "https://www.apple.com/legal/sla/";
const MAX_RATING_NOTES_CHARS: usize = 280;
const MAX_DEPENDENCY_RESULTS: usize = 80;

// ---------------------------------------------------------------------------
// ExtraSheets Manager
// ---------------------------------------------------------------------------

struct RetainedWindow {
    key: String,
    window: Retained<NSWindow>,
    _bag: RetainBag,
}

struct RetainedPopover {
    popover: Retained<NSPopover>,
    _bag: RetainBag,
}

/// Manages CrossOver 26.3 auxiliary `NSWindow`s and `NSPopover`s along with their
/// `RetainBag`s on the main thread. All managed windows disable `releasedWhenClosed`
/// so closing them never over-releases an active `Retained<NSWindow>`.
#[derive(Default)]
pub struct ExtraSheets {
    windows: RefCell<Vec<RetainedWindow>>,
    popover: RefCell<Option<RetainedPopover>>,
}

impl ExtraSheets {
    pub fn new() -> Self {
        Self {
            windows: RefCell::new(Vec::new()),
            popover: RefCell::new(None),
        }
    }

    /// Close all open auxiliary windows and any active popover.
    pub fn close_all(&self) {
        self.close_popover();
        let old: Vec<RetainedWindow> = self.windows.borrow_mut().drain(..).collect();
        for rw in old {
            rw.window.close();
        }
    }

    /// Close a specific auxiliary window by key, if currently open.
    pub fn close_window(&self, key: &str) {
        let mut list = self.windows.borrow_mut();
        let mut kept = Vec::with_capacity(list.len());
        for rw in list.drain(..) {
            if rw.key == key {
                rw.window.close();
            } else if rw.window.isVisible() {
                kept.push(rw);
            }
        }
        *list = kept;
    }

    /// Close the currently displayed popover, if any.
    pub fn close_popover(&self) {
        if let Some(rp) = self.popover.borrow_mut().take() {
            rp.popover.close();
        }
    }

    fn present_window(&self, key: &str, window: Retained<NSWindow>, bag: RetainBag) {
        {
            let mut list = self.windows.borrow_mut();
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
    // 1. NoBottle.nib — Create a Bottle and Run Executable
    // -----------------------------------------------------------------------

    pub fn show_no_bottle_window(
        &self,
        mtm: MainThreadMarker,
        run_path: &Path,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let window = make_dialog_window(mtm, "Create a Bottle", 490.0, 315.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 18.0, 20.0));

        // Running: <filename> & path
        let file_name = run_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Application.exe");
        let full_path_str = run_path.display().to_string();

        let running_info = make_horizontal_stack(mtm, 8.0);
        let exe_icon = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(24.0, 24.0)),
        );
        exe_icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        if let Some(img) = load_exe_icon(state.engine_paths.as_ref()) {
            exe_icon.setImage(Some(&img));
        }
        set_fixed_size(&exe_icon, 24.0, 24.0);
        running_info.addArrangedSubview(&exe_icon);

        let running_text = make_vertical_stack(mtm, 1.0);
        running_text.addArrangedSubview(&make_label(
            mtm,
            file_name,
            13.0,
            weight_semibold(),
            &color_label(),
        ));
        let path_lbl = make_label(
            mtm,
            &full_path_str,
            11.0,
            weight_regular(),
            &color_secondary_label(),
        );
        path_lbl.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        running_text.addArrangedSubview(&path_lbl);
        running_info.addArrangedSubview(&running_text);

        let running_row = make_form_row(mtm, "Running:", 130.0, &running_info);
        root.addArrangedSubview(&running_row);
        stretch_to_parent(&running_row, &root);

        // Explanation text
        let explanation = make_wrapping_label(
            mtm,
            "CrossOver needs to create a bottle to run this application. This bottle will become your default bottle.",
            12.5,
            weight_regular(),
            &color_secondary_label(),
        );
        root.addArrangedSubview(&explanation);
        stretch_to_parent(&explanation, &root);

        // New Bottle Name
        let existing_names: Rc<Vec<String>> =
            Rc::new(state.bottles.iter().map(|b| b.name.clone()).collect());
        let initial_name = run_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("New Bottle")
            .to_string();

        let name_field = make_editable_field(mtm, &initial_name, "e.g. My Application");
        let name_row = make_form_row(mtm, "New Bottle Name:", 130.0, &name_field);
        root.addArrangedSubview(&name_row);
        stretch_to_parent(&name_row, &root);

        let error_label = make_label(mtm, "", 11.0, weight_regular(), &color_system_red());
        error_label.setHidden(true);
        let error_row = make_indented_row(mtm, 138.0, &error_label);
        root.addArrangedSubview(&error_row);
        stretch_to_parent(&error_row, &root);

        // New Bottle Type popup
        let templates = BottleTemplate::available(state.prefs.enable_32bit_bottles);
        let type_popup = make_popup(mtm);
        let mut default_idx: isize = 0;
        for (idx, tmpl) in templates.iter().enumerate() {
            type_popup.addItemWithTitle(&ns_str(tmpl.display_name()));
            if *tmpl == BottleTemplate::Win10_64 {
                default_idx = idx as isize;
            }
        }
        if !templates.is_empty() {
            type_popup.selectItemAtIndex(default_idx);
        }
        let type_row = make_form_row(mtm, "New Bottle Type:", 130.0, &type_popup);
        root.addArrangedSubview(&type_row);
        stretch_to_parent(&type_row, &root);

        root.addArrangedSubview(&make_flexible_spacer(mtm));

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

        let create_btn = make_push_button(mtm, "Create Bottle and Run", &bag, || {});
        create_btn.setKeyEquivalent(&ns_str("\r"));
        create_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&create_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        // Live validation
        let validate_and_update = {
            let existing = Rc::clone(&existing_names);
            let err_lbl = error_label.clone();
            let submit_btn = create_btn.clone();
            move |text: &str| {
                let trimmed = text.trim();
                let res = validate_bottle_name(trimmed).and_then(|()| {
                    if existing.iter().any(|n| n.eq_ignore_ascii_case(trimmed)) {
                        Err(format!("A bottle named '{}' already exists.", trimmed))
                    } else {
                        Ok(())
                    }
                });
                match res {
                    Ok(()) => {
                        err_lbl.setStringValue(&ns_str(""));
                        err_lbl.setHidden(true);
                        submit_btn.setEnabled(true);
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
                    }
                }
            }
        };

        validate_and_update(&initial_name);

        let name_delegate = CxTextFieldDelegate::on_change(mtm, move |text| {
            validate_and_update(&text);
        });
        name_delegate.attach_to_text_field(&name_field);
        bag.push(name_delegate);

        // Submit handler
        let dispatch_submit = Rc::clone(dispatch);
        let win_submit = window.clone();
        let name_field_submit = name_field;
        let err_submit = error_label;
        let existing_submit = existing_names;
        let popup_submit = type_popup;
        let run_path_owned = run_path.to_path_buf();

        bag.bind_button(&create_btn, move || {
            let raw = name_field_submit.stringValue().to_string();
            let trimmed = raw.trim().to_string();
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
            let idx = popup_submit.indexOfSelectedItem() as usize;
            let template = templates
                .get(idx)
                .copied()
                .unwrap_or(BottleTemplate::Win10_64);
            dispatch_submit(UiAction::CreateBottleAndRun {
                name: trimmed,
                template,
                run_path: run_path_owned.clone(),
            });
            win_submit.close();
        });

        self.present_window("no_bottle", window, bag);
    }

    // -----------------------------------------------------------------------
    // 2. RosettaInstallation.nib — Install Rosetta 2 with Live Output Pane
    // -----------------------------------------------------------------------

    pub fn show_rosetta_window(&self, mtm: MainThreadMarker) {
        const COLLAPSED_HEIGHT: f64 = 250.0;
        const DETAILS_HEIGHT: f64 = 155.0;

        let window = make_dialog_window(mtm, "Install Rosetta", 510.0, COLLAPSED_HEIGHT);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 16.0, 20.0));

        // Top header: App Icon + Explanation + Apple SLA note
        let header = make_horizontal_stack(mtm, 16.0);
        header.setAlignment(NSLayoutAttribute::Top);

        let icon = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(64.0, 64.0)),
        );
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        if let Some(img) = load_crossover_icon(None) {
            icon.setImage(Some(&img));
        }
        set_fixed_size(&icon, 64.0, 64.0);
        header.addArrangedSubview(&icon);

        let text_col = make_vertical_stack(mtm, 8.0);
        let title_lbl = make_wrapping_label(
            mtm,
            "CrossOver requires Rosetta 2 to run Windows applications on Apple Silicon Macs.",
            13.5,
            weight_bold(),
            &color_label(),
        );
        text_col.addArrangedSubview(&title_lbl);
        stretch_to_parent(&title_lbl, &text_col);

        let body_lbl = make_wrapping_label(
            mtm,
            "Rosetta is an Apple technology that enables Intel-based software to run on Apple Silicon Macs. An internet connection is required for installation.",
            12.0,
            weight_regular(),
            &color_secondary_label(),
        );
        text_col.addArrangedSubview(&body_lbl);
        stretch_to_parent(&body_lbl, &text_col);

        let sla_lbl = make_wrapping_label(
            mtm,
            "Use of Rosetta is subject to the macOS Software License Agreement. By installing it you agree to the Apple Software License Agreement:",
            11.0,
            weight_regular(),
            &color_secondary_label(),
        );
        text_col.addArrangedSubview(&sla_lbl);
        stretch_to_parent(&sla_lbl, &text_col);

        let sla_link = make_link_button(mtm, APPLE_SLA_URL, &bag, || {
            open_external_url(APPLE_SLA_URL);
        });
        text_col.addArrangedSubview(&sla_link);

        header.addArrangedSubview(&text_col);
        root.addArrangedSubview(&header);
        stretch_to_parent(&header, &root);

        // Progress indicator + status label
        let progress_col = make_vertical_stack(mtm, 4.0);
        let progress_bar = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(460.0, 14.0)),
        );
        progress_bar.setStyle(NSProgressIndicatorStyle::Bar);
        progress_bar.setIndeterminate(true);
        progress_bar.setDisplayedWhenStopped(true);
        progress_bar.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&progress_bar, 14.0);
        progress_col.addArrangedSubview(&progress_bar);
        stretch_to_parent(&progress_bar, &progress_col);

        let status_label = make_label(
            mtm,
            "Ready to install Rosetta 2.",
            11.5,
            weight_regular(),
            &color_secondary_label(),
        );
        progress_col.addArrangedSubview(&status_label);
        root.addArrangedSubview(&progress_col);
        stretch_to_parent(&progress_col, &root);

        // Collapsible monospaced scrollable NSTextView live output pane
        let (details_scroll, details_tv) = make_mono_log_view(mtm, 11.0);
        set_fixed_height(&details_scroll, DETAILS_HEIGHT);
        details_scroll.setHidden(true);
        root.addArrangedSubview(&details_scroll);
        stretch_to_parent(&details_scroll, &root);

        let sep = make_separator(mtm);
        root.addArrangedSubview(&sep);
        stretch_to_parent(&sep, &root);

        // Active timer handle so Close / completion can always invalidate cleanly
        let active_timer: Rc<RefCell<Option<Retained<NSTimer>>>> = Rc::new(RefCell::new(None));
        let details_shown = Rc::new(Cell::new(false));
        let installing = Rc::new(Cell::new(false));

        // Footer: "Show Details" / "Hide Details" on left, "Close" & "Install" on right
        let footer = make_horizontal_stack(mtm, 10.0);

        let details_btn = make_push_button(mtm, "Show Details", &bag, || {});
        footer.addArrangedSubview(&details_btn);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_close = window.clone();
        let timer_close = Rc::clone(&active_timer);
        let close_btn = make_push_button(mtm, "Close", &bag, move || {
            if let Some(t) = timer_close.borrow_mut().take() {
                t.invalidate();
            }
            win_close.close();
        });
        close_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&close_btn);

        let install_btn = make_push_button(mtm, "Install", &bag, || {});
        install_btn.setKeyEquivalent(&ns_str("\r"));
        install_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&install_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        // Show / Hide Details toggle handler
        {
            let shown_cb = Rc::clone(&details_shown);
            let scroll_cb = details_scroll.clone();
            let btn_cb = details_btn.clone();
            let win_cb = window.clone();
            bag.bind_button(&details_btn, move || {
                let next = !shown_cb.get();
                shown_cb.set(next);
                scroll_cb.setHidden(!next);
                btn_cb.setTitle(&ns_str(if next {
                    "Hide Details"
                } else {
                    "Show Details"
                }));

                let mut frame = win_cb.frame();
                let delta = if next {
                    DETAILS_HEIGHT + 12.0
                } else {
                    -(DETAILS_HEIGHT + 12.0)
                };
                frame.origin.y -= delta;
                frame.size.height += delta;
                win_cb.setFrame_display_animate(frame, true, true);
            });
        }

        // Install button handler: spawns `/usr/sbin/softwareupdate --install-rosetta --agree-to-license`
        {
            enum RosettaMsg {
                Line(String),
                Done(Result<i32, String>),
            }

            let installing_cb = Rc::clone(&installing);
            let timer_slot = Rc::clone(&active_timer);
            let install_btn_cb = install_btn.clone();
            let bar_cb = progress_bar;
            let status_cb = status_label;
            let tv_cb = details_tv;
            let win_cb = window.clone();
            let timer_target_slot: Rc<RefCell<Option<Retained<CxActionTarget>>>> =
                Rc::new(RefCell::new(None));

            bag.bind_button(&install_btn, move || {
                if installing_cb.get() {
                    return;
                }
                installing_cb.set(true);
                install_btn_cb.setEnabled(false);
                status_cb.setTextColor(Some(&color_secondary_label()));
                status_cb.setStringValue(&ns_str("Installing Rosetta 2…"));
                tv_cb.setString(&ns_str(
                    "$ /usr/sbin/softwareupdate --install-rosetta --agree-to-license\n",
                ));
                unsafe {
                    bar_cb.startAnimation(None);
                }

                let (tx, rx) = mpsc::channel::<RosettaMsg>();

                std::thread::spawn(move || {
                    let spawn_res = Command::new("/usr/sbin/softwareupdate")
                        .args(["--install-rosetta", "--agree-to-license"])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn();

                    match spawn_res {
                        Ok(mut child) => {
                            let stderr_handle = child.stderr.take().map(|stderr| {
                                let tx_err = tx.clone();
                                std::thread::spawn(move || {
                                    let reader = BufReader::new(stderr);
                                    for line in reader.lines().map_while(Result::ok) {
                                        if !line.trim().is_empty() {
                                            let _ = tx_err.send(RosettaMsg::Line(line));
                                        }
                                    }
                                })
                            });

                            if let Some(stdout) = child.stdout.take() {
                                let reader = BufReader::new(stdout);
                                for line in reader.lines().map_while(Result::ok) {
                                    if !line.trim().is_empty() {
                                        let _ = tx.send(RosettaMsg::Line(line));
                                    }
                                }
                            }

                            if let Some(h) = stderr_handle {
                                let _ = h.join();
                            }

                            match child.wait() {
                                Ok(status) => {
                                    let code = status.code().unwrap_or(-1);
                                    let _ = tx.send(RosettaMsg::Done(Ok(code)));
                                }
                                Err(e) => {
                                    let _ = tx.send(RosettaMsg::Done(Err(format!(
                                        "Failed waiting for softwareupdate: {}",
                                        e
                                    ))));
                                }
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(RosettaMsg::Done(Err(format!(
                                "Failed to launch /usr/sbin/softwareupdate: {}",
                                e
                            ))));
                        }
                    }
                });

                // Poll background output stream cleanly on the main thread
                let rx_rc = Rc::new(RefCell::new(rx));
                let bar_tick = bar_cb.clone();
                let status_tick = status_cb.clone();
                let tv_tick = tv_cb.clone();
                let btn_tick = install_btn_cb.clone();
                let win_tick = win_cb.clone();
                let installing_tick = Rc::clone(&installing_cb);
                let timer_tick = Rc::clone(&timer_slot);
                let target_tick = Rc::clone(&timer_target_slot);

                let target = CxActionTarget::new(mtm, move || {
                    if !win_tick.isVisible() {
                        if let Some(t) = timer_tick.borrow_mut().take() {
                            t.invalidate();
                        }
                        let _ = target_tick.borrow_mut().take();
                        installing_tick.set(false);
                        return;
                    }

                    let mut appended = String::new();
                    let mut finished: Option<Result<i32, String>> = None;

                    if let Ok(rx_guard) = rx_rc.try_borrow() {
                        while let Ok(msg) = rx_guard.try_recv() {
                            match msg {
                                RosettaMsg::Line(line) => {
                                    appended.push_str(&line);
                                    appended.push('\n');
                                }
                                RosettaMsg::Done(res) => {
                                    finished = Some(res);
                                }
                            }
                        }
                    }

                    if !appended.is_empty() {
                        append_text_view(&tv_tick, &appended);
                    }

                    if let Some(res) = finished {
                        unsafe {
                            bar_tick.stopAnimation(None);
                        }
                        installing_tick.set(false);
                        if let Some(t) = timer_tick.borrow_mut().take() {
                            t.invalidate();
                        }
                        let _ = target_tick.borrow_mut().take();
                        match res {
                            Ok(0) => {
                                append_text_view(
                                    &tv_tick,
                                    "\nRosetta 2 installation completed successfully.\n",
                                );
                                status_tick.setTextColor(Some(&color_system_green()));
                                status_tick
                                    .setStringValue(&ns_str("Rosetta 2 installed successfully."));
                                btn_tick.setTitle(&ns_str("Installed"));
                                btn_tick.setEnabled(false);
                            }
                            Ok(code) => {
                                append_text_view(
                                    &tv_tick,
                                    &format!("\nsoftwareupdate exited with code {}.\n", code),
                                );
                                status_tick.setTextColor(Some(&color_system_red()));
                                status_tick.setStringValue(&ns_str(&format!(
                                    "Installation failed (exit code {}).",
                                    code
                                )));
                                btn_tick.setEnabled(true);
                            }
                            Err(err) => {
                                append_text_view(&tv_tick, &format!("\nError: {}\n", err));
                                status_tick.setTextColor(Some(&color_system_red()));
                                status_tick.setStringValue(&ns_str(&err));
                                btn_tick.setEnabled(true);
                            }
                        }
                    }
                });

                if let Some(old_t) = timer_slot.borrow_mut().take() {
                    old_t.invalidate();
                }
                let timer = unsafe {
                    NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                        0.08,
                        &target,
                        sel!(invoke:),
                        None,
                        true,
                    )
                };
                *timer_target_slot.borrow_mut() = Some(target);
                *timer_slot.borrow_mut() = Some(timer);
            });
        }

        self.present_window("rosetta", window, bag);
    }

    // -----------------------------------------------------------------------
    // 3. Publish.nib — Publish Bottle System-Wide
    // -----------------------------------------------------------------------

    pub fn show_publish_bottle_window(
        &self,
        mtm: MainThreadMarker,
        source_bottle: &str,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let window = make_dialog_window(mtm, "Publish Bottle", 490.0, 275.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 18.0, 20.0));

        // Warning explanation card
        let warning_row = make_horizontal_stack(mtm, 10.0);
        warning_row.setAlignment(NSLayoutAttribute::Top);

        let warn_icon = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(28.0, 28.0)),
        );
        warn_icon.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        if let Some(img) = sf_symbol("exclamationmark.triangle.fill", 22.0, weight_semibold()) {
            warn_icon.setImage(Some(&img));
        }
        warn_icon.setContentTintColor(Some(&color_system_yellow()));
        set_fixed_size(&warn_icon, 28.0, 28.0);
        warning_row.addArrangedSubview(&warn_icon);

        let warn_text = make_wrapping_label(
            mtm,
            "Publishing makes a read-only copy of this bottle available to all users on this computer. Any passwords, licenses, or personal data in this bottle will be visible to all users.",
            12.5,
            weight_regular(),
            &color_label(),
        );
        warning_row.addArrangedSubview(&warn_text);
        root.addArrangedSubview(&warning_row);
        stretch_to_parent(&warning_row, &root);

        // Source bottle info
        let source_lbl = make_label(mtm, source_bottle, 13.0, weight_semibold(), &color_label());
        let source_row = make_form_row(mtm, "Source Bottle:", 110.0, &source_lbl);
        root.addArrangedSubview(&source_row);
        stretch_to_parent(&source_row, &root);

        // Publish as: text field
        let name_field = make_editable_field(mtm, source_bottle, "Published bottle name");
        let name_row = make_form_row(mtm, "Publish as:", 110.0, &name_field);
        root.addArrangedSubview(&name_row);
        stretch_to_parent(&name_row, &root);

        // Validation error / yellow collision caution row
        let status_row = make_horizontal_stack(mtm, 6.0);
        let status_icon = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(14.0, 14.0)),
        );
        status_icon.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        if let Some(img) = sf_symbol("exclamationmark.triangle.fill", 12.0, weight_semibold()) {
            status_icon.setImage(Some(&img));
        }
        status_icon.setContentTintColor(Some(&color_system_orange()));
        set_fixed_size(&status_icon, 14.0, 14.0);
        status_row.addArrangedSubview(&status_icon);

        let status_label = make_label(mtm, "", 11.5, weight_regular(), &color_system_orange());
        status_row.addArrangedSubview(&status_label);
        status_row.setHidden(true);

        let indented_status = make_indented_row(mtm, 118.0, &status_row);
        root.addArrangedSubview(&indented_status);
        stretch_to_parent(&indented_status, &root);

        root.addArrangedSubview(&make_flexible_spacer(mtm));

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

        let publish_btn = make_push_button(mtm, "Publish", &bag, || {});
        publish_btn.setKeyEquivalent(&ns_str("\r"));
        publish_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&publish_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        // Collect known published bottle names from state & managed dirs on disk
        let existing_published = Rc::new(collect_published_bottle_names(state));

        let validate_and_check = {
            let published_names = Rc::clone(&existing_published);
            let row_cb = status_row.clone();
            let icon_cb = status_icon;
            let lbl_cb = status_label.clone();
            let btn_cb = publish_btn.clone();

            move |text: &str| {
                let trimmed = text.trim();
                match validate_bottle_name(trimmed) {
                    Err(msg) => {
                        if trimmed.is_empty() {
                            row_cb.setHidden(true);
                        } else {
                            if let Some(img) =
                                sf_symbol("xmark.circle.fill", 12.0, weight_semibold())
                            {
                                icon_cb.setImage(Some(&img));
                            }
                            icon_cb.setContentTintColor(Some(&color_system_red()));
                            lbl_cb.setTextColor(Some(&color_system_red()));
                            lbl_cb.setStringValue(&ns_str(&msg));
                            row_cb.setHidden(false);
                        }
                        btn_cb.setEnabled(false);
                    }
                    Ok(()) => {
                        let collides = published_names
                            .iter()
                            .any(|n| n.eq_ignore_ascii_case(trimmed))
                            || Path::new(PUBLISHED_BOTTLES_DIR).join(trimmed).exists();
                        if collides {
                            if let Some(img) =
                                sf_symbol("exclamationmark.triangle.fill", 12.0, weight_semibold())
                            {
                                icon_cb.setImage(Some(&img));
                            }
                            icon_cb.setContentTintColor(Some(&color_system_yellow()));
                            lbl_cb.setTextColor(Some(&color_system_orange()));
                            lbl_cb.setStringValue(&ns_str("A bottle with this name already exists."));
                            row_cb.setHidden(false);
                        } else {
                            row_cb.setHidden(true);
                        }
                        btn_cb.setEnabled(true);
                    }
                }
            }
        };

        validate_and_check(source_bottle);

        let name_delegate = CxTextFieldDelegate::on_change(mtm, move |text| {
            validate_and_check(&text);
        });
        name_delegate.attach_to_text_field(&name_field);
        bag.push(name_delegate);

        // Publish click handler
        let dispatch_pub = Rc::clone(dispatch);
        let win_pub = window.clone();
        let field_pub = name_field;
        let row_pub = status_row;
        let lbl_pub = status_label;
        let source_owned = source_bottle.to_string();

        bag.bind_button(&publish_btn, move || {
            let raw = field_pub.stringValue().to_string();
            let trimmed = raw.trim().to_string();
            if let Err(msg) = validate_bottle_name(&trimmed) {
                lbl_pub.setTextColor(Some(&color_system_red()));
                lbl_pub.setStringValue(&ns_str(&msg));
                row_pub.setHidden(false);
                return;
            }
            dispatch_pub(UiAction::PublishBottle {
                source: source_owned.clone(),
                publish_name: trimmed,
            });
            win_pub.close();
        });

        self.present_window("publish_bottle", window, bag);
    }

    // -----------------------------------------------------------------------
    // 4. Update.nib — Upgrade Published Bottles
    // -----------------------------------------------------------------------

    pub fn show_update_published_window(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let window = make_dialog_window(mtm, "Upgrade Needed", 500.0, 340.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 18.0, 20.0));

        // Explanation
        let explanation = make_wrapping_label(
            mtm,
            "The following published bottles need to be upgraded for this version of CrossOver.",
            13.0,
            weight_semibold(),
            &color_label(),
        );
        root.addArrangedSubview(&explanation);
        stretch_to_parent(&explanation, &root);

        let detail_note = make_wrapping_label(
            mtm,
            "This process may require administrator authentication and should not be interrupted. If you select \"Upgrade Later\", un-upgraded published bottles may not function properly.",
            11.5,
            weight_regular(),
            &color_secondary_label(),
        );
        root.addArrangedSubview(&detail_note);
        stretch_to_parent(&detail_note, &root);

        // Gather published bottles needing upgrade, or all published bottles if triggered manually
        let mut target_bottles: Vec<(String, String, bool)> = state
            .bottles
            .iter()
            .filter(|b| b.is_published && b.needs_upgrade)
            .map(|b| {
                let status = if b.status.trim().is_empty() {
                    "Needs Upgrade".to_string()
                } else {
                    b.status.clone()
                };
                (b.name.clone(), status, true)
            })
            .collect();

        if target_bottles.is_empty() {
            target_bottles = state
                .bottles
                .iter()
                .filter(|b| b.is_published)
                .map(|b| {
                    let status = if b.status.trim().is_empty() {
                        "Ready to Upgrade".to_string()
                    } else {
                        b.status.clone()
                    };
                    (b.name.clone(), status, b.needs_upgrade)
                })
                .collect();
        }

        // 2-column scrollable table container (`Bottle Name` | `Status`)
        let table_box = CxFlippedView::new(mtm);
        table_box.set_background_color(Some(color_text_background()));
        table_box.set_corner_radius(6.0);

        let table_outer = make_vertical_stack(mtm, 0.0);

        // Column header bar
        let header_bg = CxFlippedView::new(mtm);
        header_bg.set_background_color(Some(color_label().colorWithAlphaComponent(0.05)));
        set_fixed_height(&header_bg, 24.0);

        let header_row = make_horizontal_stack(mtm, 8.0);
        let col_name = make_label(
            mtm,
            "Bottle Name",
            11.5,
            weight_semibold(),
            &color_secondary_label(),
        );
        let col_status = make_label(
            mtm,
            "Status",
            11.5,
            weight_semibold(),
            &color_secondary_label(),
        );
        col_status.setAlignment(NSTextAlignment::Right);
        set_fixed_width(&col_status, 140.0);

        header_row.addArrangedSubview(&col_name);
        header_row.addArrangedSubview(&make_flexible_spacer(mtm));
        header_row.addArrangedSubview(&col_status);
        header_bg.addSubview(&header_row);
        pin_edges(&header_row, &header_bg, edge_insets(0.0, 10.0, 0.0, 10.0));

        table_outer.addArrangedSubview(&header_bg);
        stretch_to_parent(&header_bg, &table_outer);

        let hdr_sep = make_separator(mtm);
        table_outer.addArrangedSubview(&hdr_sep);
        stretch_to_parent(&hdr_sep, &table_outer);

        // Scrollable rows
        let rows_doc = CxFlippedView::new(mtm);
        let rows_stack = make_vertical_stack(mtm, 0.0);
        rows_doc.addSubview(&rows_stack);
        pin_edges(&rows_stack, &rows_doc, edge_insets(2.0, 0.0, 2.0, 0.0));

        if target_bottles.is_empty() {
            let empty_row = make_horizontal_stack(mtm, 8.0);
            let empty_lbl = make_label(
                mtm,
                "No published bottles require upgrading.",
                12.0,
                weight_regular(),
                &color_secondary_label(),
            );
            empty_row.addArrangedSubview(&empty_lbl);
            let empty_wrap = CxFlippedView::new(mtm);
            empty_wrap.addSubview(&empty_row);
            pin_edges(&empty_row, &empty_wrap, edge_insets(10.0, 10.0, 10.0, 10.0));
            rows_stack.addArrangedSubview(&empty_wrap);
            stretch_to_parent(&empty_wrap, &rows_stack);
        } else {
            for (idx, (name, status, needs_upg)) in target_bottles.iter().enumerate() {
                let row_bg = CxFlippedView::new(mtm);
                if idx % 2 == 1 {
                    row_bg.set_background_color(Some(color_label().colorWithAlphaComponent(0.03)));
                }
                set_fixed_height(&row_bg, 28.0);

                let row_hstack = make_horizontal_stack(mtm, 8.0);
                let name_lbl = make_label(mtm, name, 12.5, weight_medium(), &color_label());
                let status_color = if *needs_upg {
                    color_system_orange()
                } else {
                    color_secondary_label()
                };
                let status_lbl = make_label(mtm, status, 12.0, weight_regular(), &status_color);
                status_lbl.setAlignment(NSTextAlignment::Right);
                set_fixed_width(&status_lbl, 140.0);

                row_hstack.addArrangedSubview(&name_lbl);
                row_hstack.addArrangedSubview(&make_flexible_spacer(mtm));
                row_hstack.addArrangedSubview(&status_lbl);
                row_bg.addSubview(&row_hstack);
                pin_edges(&row_hstack, &row_bg, edge_insets(0.0, 10.0, 0.0, 10.0));

                rows_stack.addArrangedSubview(&row_bg);
                stretch_to_parent(&row_bg, &rows_stack);
            }
        }

        let scroll = make_scroll_view(mtm, &rows_doc);
        set_fixed_height(&scroll, 130.0);
        table_outer.addArrangedSubview(&scroll);
        stretch_to_parent(&scroll, &table_outer);

        table_box.addSubview(&table_outer);
        pin_edges(&table_outer, &table_box, edge_insets(0.0, 0.0, 0.0, 0.0));
        root.addArrangedSubview(&table_box);
        stretch_to_parent(&table_box, &root);

        root.addArrangedSubview(&make_flexible_spacer(mtm));

        let sep = make_separator(mtm);
        root.addArrangedSubview(&sep);
        stretch_to_parent(&sep, &root);

        // Footer buttons
        let footer = make_horizontal_stack(mtm, 10.0);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_later = window.clone();
        let later_btn = make_push_button(mtm, "Upgrade Later", &bag, move || {
            win_later.close();
        });
        later_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&later_btn);

        let upgrade_names: Vec<String> = target_bottles.into_iter().map(|(n, _, _)| n).collect();
        let has_targets = !upgrade_names.is_empty();

        let dispatch_upg = Rc::clone(dispatch);
        let win_upg = window.clone();
        let upgrade_btn = make_push_button(mtm, "Upgrade", &bag, move || {
            if !upgrade_names.is_empty() {
                dispatch_upg(UiAction::UpdatePublishedBottles(upgrade_names.clone()));
            }
            win_upg.close();
        });
        upgrade_btn.setKeyEquivalent(&ns_str("\r"));
        upgrade_btn.setBezelColor(Some(&color_control_accent()));
        upgrade_btn.setEnabled(has_targets);
        footer.addArrangedSubview(&upgrade_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        self.present_window("update_published", window, bag);
    }

    // -----------------------------------------------------------------------
    // 5. AddDependenciesView.nib — Transient NSPopover for Adding Dependencies
    // -----------------------------------------------------------------------

    pub fn show_add_dependencies_popover(
        &self,
        mtm: MainThreadMarker,
        anchor: &NSView,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        self.close_popover();

        let popover = NSPopover::init(NSPopover::alloc(mtm));
        popover.setBehavior(NSPopoverBehavior::Transient);
        popover.setAnimates(true);
        let pop_size = NSSize::new(350.0, 380.0);
        popover.setContentSize(pop_size);

        let bag = RetainBag::new();
        let root_view = CxFlippedView::with_frame(mtm, NSRect::new(NSPoint::new(0.0, 0.0), pop_size));
        root_view.setTranslatesAutoresizingMaskIntoConstraints(true);

        let root_stack = make_vertical_stack(mtm, 8.0);
        root_view.addSubview(&root_stack);
        pin_edges(&root_stack, &root_view, edge_insets(12.0, 12.0, 12.0, 12.0));

        root_stack.addArrangedSubview(&make_label(
            mtm,
            "Select items to add to the install:",
            12.5,
            weight_medium(),
            &color_label(),
        ));

        // Search field
        let search_field = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(320.0, 24.0)),
        );
        search_field.setPlaceholderString(Some(&ns_str("Search packages and dependencies…")));
        search_field.setTranslatesAutoresizingMaskIntoConstraints(false);
        root_stack.addArrangedSubview(&search_field);
        stretch_to_parent(&search_field, &root_stack);

        // Snapshot searchable catalog items (both components and applications)
        #[derive(Clone)]
        struct DepCandidate {
            appid: String,
            name: String,
            name_lower: String,
            subtitle: String,
            is_component: bool,
        }

        let mut candidates: Vec<DepCandidate> = Vec::new();
        if let Some(ref catalog) = state.catalog {
            for app in catalog.all_apps() {
                if app.is_unknown_app || app.name.trim().is_empty() {
                    continue;
                }
                let is_component = !app.is_application();
                let subtitle = if is_component {
                    "Component / Runtime".to_string()
                } else if let Some(cat) = app.categories.first() {
                    cat.clone()
                } else {
                    "Application".to_string()
                };
                candidates.push(DepCandidate {
                    appid: app.appid.clone(),
                    name: app.name.clone(),
                    name_lower: app.name.to_lowercase(),
                    subtitle,
                    is_component,
                });
            }
            candidates.sort_by(|a, b| {
                b.is_component
                    .cmp(&a.is_component)
                    .then_with(|| a.name_lower.cmp(&b.name_lower))
            });
        }
        let candidates = Rc::new(candidates);

        // Scrollable package list
        let list_box = CxFlippedView::new(mtm);
        list_box.set_background_color(Some(color_text_background()));
        list_box.set_corner_radius(6.0);

        let list_doc = CxFlippedView::new(mtm);
        let list_stack = make_vertical_stack(mtm, 1.0);
        list_doc.addSubview(&list_stack);
        pin_edges(&list_stack, &list_doc, edge_insets(4.0, 4.0, 4.0, 4.0));

        let scroll = make_scroll_view(mtm, &list_doc);
        list_box.addSubview(&scroll);
        pin_edges(&scroll, &list_box, edge_insets(0.0, 0.0, 0.0, 0.0));
        list_box.setContentHuggingPriority_forOrientation(
            1.0,
            NSLayoutConstraintOrientation::Vertical,
        );
        root_stack.addArrangedSubview(&list_box);
        stretch_to_parent(&list_box, &root_stack);

        // Footer with Add button
        let footer = make_horizontal_stack(mtm, 8.0);
        let count_label = make_label(mtm, "", 11.0, weight_regular(), &color_secondary_label());
        footer.addArrangedSubview(&count_label);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let selected_appid: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let dispatch_add = Rc::clone(dispatch);
        let pop_add = popover.clone();
        let sel_add = Rc::clone(&selected_appid);

        let add_btn = make_push_button(mtm, "Add", &bag, move || {
            if let Some(appid) = sel_add.borrow().clone() {
                dispatch_add(UiAction::AddInstallDependency(appid));
                pop_add.close();
            }
        });
        add_btn.setKeyEquivalent(&ns_str("\r"));
        add_btn.setBezelColor(Some(&color_control_accent()));
        add_btn.setEnabled(false);
        footer.addArrangedSubview(&add_btn);

        root_stack.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root_stack);

        // Helper closure to populate/filter visible rows cleanly
        type DepRowList = Rc<RefCell<Vec<(String, Retained<CxClickableView>)>>>;
        let list_rows_ref: DepRowList = Rc::new(RefCell::new(Vec::new()));

        let rebuild_list: Rc<dyn Fn(&str)> = {
            let candidates = Rc::clone(&candidates);
            let list_stack = list_stack.clone();
            let selected_appid = Rc::clone(&selected_appid);
            let add_btn = add_btn.clone();
            let count_label = count_label.clone();
            let list_rows_ref = Rc::clone(&list_rows_ref);
            let dispatch_dbl = Rc::clone(dispatch);
            let pop_dbl = popover.clone();

            Rc::new(move |query: &str| {
                // Remove old rows
                let existing_views: Vec<Retained<NSView>> =
                    list_stack.arrangedSubviews().to_vec();
                for v in existing_views {
                    list_stack.removeArrangedSubview(&v);
                    v.removeFromSuperview();
                }
                list_rows_ref.borrow_mut().clear();

                let trimmed = query.trim().to_lowercase();
                let tokens: Vec<&str> = trimmed.split_whitespace().collect();

                let mut matches: Vec<(u8, &DepCandidate)> = Vec::new();
                for cand in candidates.iter() {
                    if tokens.is_empty() {
                        matches.push((if cand.is_component { 0 } else { 1 }, cand));
                    } else if tokens.iter().all(|t| {
                        cand.name_lower.contains(t)
                            || cand.appid.to_lowercase().contains(t)
                            || cand.subtitle.to_lowercase().contains(t)
                    }) {
                        let rank = if cand.name_lower == trimmed {
                            0
                        } else if cand.name_lower.starts_with(&trimmed) {
                            1
                        } else if cand.is_component {
                            2
                        } else {
                            3
                        };
                        matches.push((rank, cand));
                    }
                }

                matches.sort_by(|(ra, a), (rb, b)| {
                    ra.cmp(rb)
                        .then_with(|| a.name.len().cmp(&b.name.len()))
                        .then_with(|| a.name_lower.cmp(&b.name_lower))
                });

                let total_matches = matches.len();
                matches.truncate(MAX_DEPENDENCY_RESULTS);

                if candidates.is_empty() {
                    count_label.setStringValue(&ns_str("Catalog loading…"));
                    let empty = make_label(
                        mtm,
                        "Software catalog is not loaded yet.",
                        12.0,
                        weight_regular(),
                        &color_secondary_label(),
                    );
                    list_stack.addArrangedSubview(&empty);
                    *selected_appid.borrow_mut() = None;
                    add_btn.setEnabled(false);
                    return;
                }

                if matches.is_empty() {
                    count_label.setStringValue(&ns_str("0 matches"));
                    let empty = make_label(
                        mtm,
                        "No matching packages found.",
                        12.0,
                        weight_regular(),
                        &color_secondary_label(),
                    );
                    list_stack.addArrangedSubview(&empty);
                    *selected_appid.borrow_mut() = None;
                    add_btn.setEnabled(false);
                    return;
                }

                if total_matches > matches.len() {
                    count_label.setStringValue(&ns_str(&format!(
                        "Showing {} of {} items",
                        matches.len(),
                        total_matches
                    )));
                } else {
                    count_label.setStringValue(&ns_str(&format!("{} items", total_matches)));
                }

                let current_sel = selected_appid.borrow().clone();
                let mut still_visible = false;

                for (_, cand) in matches {
                    let row = CxClickableView::new(mtm);
                    row.set_corner_radius(5.0);
                    row.set_selection_color(Some(color_selection_pill()));
                    set_fixed_height(&row, 34.0);

                    let is_sel = current_sel.as_deref() == Some(cand.appid.as_str());
                    if is_sel {
                        row.set_selected(true);
                        still_visible = true;
                    }

                    let col = make_vertical_stack(mtm, 0.5);
                    col.addArrangedSubview(&make_label(
                        mtm,
                        &cand.name,
                        12.0,
                        weight_medium(),
                        &color_label(),
                    ));
                    col.addArrangedSubview(&make_label(
                        mtm,
                        &cand.subtitle,
                        10.5,
                        weight_regular(),
                        &color_secondary_label(),
                    ));
                    row.addSubview(&col);
                    pin_edges(&col, &row, edge_insets(3.0, 8.0, 3.0, 8.0));

                    // Single click selects row
                    let appid_click = cand.appid.clone();
                    let sel_click = Rc::clone(&selected_appid);
                    let rows_click = Rc::clone(&list_rows_ref);
                    let add_btn_click = add_btn.clone();
                    row.set_on_click(move || {
                        *sel_click.borrow_mut() = Some(appid_click.clone());
                        for (id, r) in rows_click.borrow().iter() {
                            r.set_selected(id == &appid_click);
                        }
                        add_btn_click.setEnabled(true);
                    });

                    // Double click adds dependency immediately & closes popover
                    let appid_dbl = cand.appid.clone();
                    let dispatch_row = Rc::clone(&dispatch_dbl);
                    let pop_row = pop_dbl.clone();
                    row.set_on_double_click(move || {
                        dispatch_row(UiAction::AddInstallDependency(appid_dbl.clone()));
                        pop_row.close();
                    });

                    list_stack.addArrangedSubview(&row);
                    stretch_to_parent(&row, &list_stack);
                    list_rows_ref.borrow_mut().push((cand.appid.clone(), row));
                }

                if !still_visible {
                    *selected_appid.borrow_mut() = None;
                    add_btn.setEnabled(false);
                }
            })
        };

        rebuild_list("");

        let rebuild_cb = Rc::clone(&rebuild_list);
        let search_delegate = CxTextFieldDelegate::on_change(mtm, move |text| {
            rebuild_cb(&text);
        });
        search_delegate.attach_to_search_field(&search_field);
        bag.push(search_delegate);

        let vc = NSViewController::init(NSViewController::alloc(mtm));
        vc.setView(&root_view);
        popover.setContentViewController(Some(&vc));
        popover.showRelativeToRect_ofView_preferredEdge(anchor.bounds(), anchor, NSRectEdge::MaxY);

        *self.popover.borrow_mut() = Some(RetainedPopover { popover, _bag: bag });
    }

    // -----------------------------------------------------------------------
    // 7. SubmitRating.nib (1-to-1) — Full Online Compatibility Rating Window
    // -----------------------------------------------------------------------

    pub fn show_full_submit_rating_window(
        &self,
        mtm: MainThreadMarker,
        app_name: &str,
        appid: &str,
        dispatch: &ActionDispatcher,
    ) {
        let dialog_title = format!("Submit a Rating for '{}'", app_name);
        let window = make_dialog_window(mtm, &dialog_title, 490.0, 535.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 10.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 18.0, 20.0));

        // Title & description matching SubmitRating.nib
        let title_lbl = make_wrapping_label(
            mtm,
            &dialog_title,
            15.5,
            weight_bold(),
            &color_label(),
        );
        root.addArrangedSubview(&title_lbl);
        stretch_to_parent(&title_lbl, &root);

        let subtitle = make_wrapping_label(
            mtm,
            &format!(
                "Please leave a rating in order to help us better target our improvements to CrossOver and to inform other users on how well '{}' works with CrossOver.",
                app_name
            ),
            12.0,
            weight_regular(),
            &color_secondary_label(),
        );
        root.addArrangedSubview(&subtitle);
        stretch_to_parent(&subtitle, &root);

        // Interactive 5-star rating selector + live rating label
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

        let rating_desc_lbl =
            make_label(mtm, "Runs Great", 13.0, weight_semibold(), &color_label());
        stars_row.addArrangedSubview(&rating_desc_lbl);
        root.addArrangedSubview(&stars_row);

        let update_stars = Rc::new({
            let buttons = star_buttons.clone();
            let desc = rating_desc_lbl;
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

        // Additional notes (optional) + live 0 / 280 character counter
        let notes_hdr = make_horizontal_stack(mtm, 8.0);
        notes_hdr.addArrangedSubview(&make_label(
            mtm,
            "Additional notes (optional)",
            12.0,
            weight_medium(),
            &color_secondary_label(),
        ));
        notes_hdr.addArrangedSubview(&make_flexible_spacer(mtm));
        let counter_label = make_label(
            mtm,
            "0 / 280",
            11.0,
            weight_regular(),
            &color_secondary_label(),
        );
        notes_hdr.addArrangedSubview(&counter_label);
        root.addArrangedSubview(&notes_hdr);
        stretch_to_parent(&notes_hdr, &root);

        let notes_field = NSTextField::initWithFrame(
            NSTextField::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(450.0, 74.0)),
        );
        notes_field.setEditable(true);
        notes_field.setSelectable(true);
        notes_field.setBezeled(true);
        notes_field.setFont(Some(&font_system(12.5)));
        notes_field.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        notes_field.setMaximumNumberOfLines(0);
        notes_field.setPlaceholderString(Some(&ns_str("Additional notes (optional)")));
        notes_field.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&notes_field, 74.0);
        root.addArrangedSubview(&notes_field);
        stretch_to_parent(&notes_field, &root);

        {
            let counter_cb = counter_label;
            let notes_cb = notes_field.clone();
            let notes_delegate = CxTextFieldDelegate::on_change(mtm, move |text| {
                let count = text.chars().count();
                if count > MAX_RATING_NOTES_CHARS {
                    let truncated: String = text.chars().take(MAX_RATING_NOTES_CHARS).collect();
                    notes_cb.setStringValue(&ns_str(&truncated));
                    counter_cb.setStringValue(&ns_str(&format!(
                        "{} / {}",
                        MAX_RATING_NOTES_CHARS, MAX_RATING_NOTES_CHARS
                    )));
                } else {
                    counter_cb.setStringValue(&ns_str(&format!(
                        "{} / {}",
                        count, MAX_RATING_NOTES_CHARS
                    )));
                }
            });
            notes_delegate.attach_to_text_field(&notes_field);
            bag.push(notes_delegate);
        }

        let sep1 = make_separator(mtm);
        root.addArrangedSubview(&sep1);
        stretch_to_parent(&sep1, &root);

        // CodeWeavers Account Box
        let acct_card = CxFlippedView::new(mtm);
        acct_card.set_background_color(Some(color_label().colorWithAlphaComponent(0.04)));
        acct_card.set_corner_radius(8.0);

        let acct_stack = make_vertical_stack(mtm, 8.0);
        let acct_intro = make_wrapping_label(
            mtm,
            "In order to submit a rating, you must provide the login credentials to your account on the CodeWeavers website:",
            11.5,
            weight_regular(),
            &color_secondary_label(),
        );
        acct_stack.addArrangedSubview(&acct_intro);
        stretch_to_parent(&acct_intro, &acct_stack);

        let email_field = make_editable_field(mtm, "", "name@example.com");
        let email_row = make_form_row(mtm, "Email Address:", 108.0, &email_field);
        acct_stack.addArrangedSubview(&email_row);
        stretch_to_parent(&email_row, &acct_stack);

        let password_field = make_secure_field(mtm, "CodeWeavers password");
        let password_row = make_form_row(mtm, "Password:", 108.0, &password_field);
        acct_stack.addArrangedSubview(&password_row);
        stretch_to_parent(&password_row, &acct_stack);

        let dispatch_forgot = Rc::clone(dispatch);
        let forgot_btn = make_link_button(mtm, "Forgot Password?", &bag, move || {
            dispatch_forgot(UiAction::OpenUrl(FORGOT_PASSWORD_URL.to_string()));
        });
        let forgot_row = make_indented_row(mtm, 116.0, &forgot_btn);
        acct_stack.addArrangedSubview(&forgot_row);
        stretch_to_parent(&forgot_row, &acct_stack);

        acct_card.addSubview(&acct_stack);
        pin_edges(&acct_stack, &acct_card, edge_insets(10.0, 12.0, 10.0, 12.0));
        root.addArrangedSubview(&acct_card);
        stretch_to_parent(&acct_card, &root);

        // "Don't ask again for other applications" checkbox
        let initial_dont_ask = !AppPreferences::load().ask_for_ratings;
        let dispatch_pref = Rc::clone(dispatch);
        let dont_ask_cb = make_checkbox(
            mtm,
            "Don't ask again for other applications",
            initial_dont_ask,
            &bag,
            move |checked| {
                let mut prefs = AppPreferences::load();
                prefs.ask_for_ratings = !checked;
                dispatch_pref(UiAction::SavePreferences(prefs));
            },
        );
        dont_ask_cb.setState(if initial_dont_ask {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        root.addArrangedSubview(&dont_ask_cb);

        let error_label = make_label(mtm, "", 11.5, weight_regular(), &color_system_red());
        error_label.setHidden(true);
        root.addArrangedSubview(&error_label);

        root.addArrangedSubview(&make_flexible_spacer(mtm));

        let sep2 = make_separator(mtm);
        root.addArrangedSubview(&sep2);
        stretch_to_parent(&sep2, &root);

        // Footer buttons
        let footer = make_horizontal_stack(mtm, 10.0);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_cancel = window.clone();
        let cancel_btn = make_push_button(mtm, "Cancel", &bag, move || {
            win_cancel.close();
        });
        cancel_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&cancel_btn);

        let submit_btn = make_push_button(mtm, "Submit Rating", &bag, || {});
        submit_btn.setKeyEquivalent(&ns_str("\r"));
        submit_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&submit_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        // Live credential validation to enable/disable Submit Rating
        let update_can_submit = Rc::new({
            let email_f = email_field.clone();
            let pass_f = password_field.clone();
            let btn = submit_btn.clone();
            let err = error_label.clone();
            move || {
                let has_email = !email_f.stringValue().to_string().trim().is_empty();
                let has_pass = !pass_f.stringValue().to_string().is_empty();
                btn.setEnabled(has_email && has_pass);
                if has_email && has_pass {
                    err.setHidden(true);
                }
            }
        });
        update_can_submit();

        {
            let upd = Rc::clone(&update_can_submit);
            let email_del = CxTextFieldDelegate::on_change(mtm, move |_| upd());
            email_del.attach_to_text_field(&email_field);
            bag.push(email_del);
        }
        {
            let upd = Rc::clone(&update_can_submit);
            let pass_del = CxTextFieldDelegate::on_change(mtm, move |_| upd());
            pass_del.attach_to_text_field(&password_field);
            bag.push(pass_del);
        }

        // Submit handler
        let dispatch_submit = Rc::clone(dispatch);
        let win_submit = window.clone();
        let appid_owned = appid.to_string();
        let notes_submit = notes_field;
        let email_submit = email_field;
        let pass_submit = password_field;
        let err_submit = error_label;

        bag.bind_button(&submit_btn, move || {
            let email = email_submit.stringValue().to_string().trim().to_string();
            let password = pass_submit.stringValue().to_string();
            if email.is_empty() || password.is_empty() {
                err_submit.setStringValue(&ns_str(
                    "Please enter your CodeWeavers email address and password.",
                ));
                err_submit.setHidden(false);
                return;
            }
            let notes: String = notes_submit
                .stringValue()
                .to_string()
                .trim()
                .chars()
                .take(MAX_RATING_NOTES_CHARS)
                .collect();
            let rating = rating_cell.get();

            dispatch_submit(UiAction::SubmitRatingOnline {
                appid: appid_owned.clone(),
                rating,
                notes,
                email,
                password,
            });
            win_submit.close();
        });

        self.present_window("submit_rating_full", window, bag);
    }

    // -----------------------------------------------------------------------
    // 8. LoadingCrossTieSheet.nib — Indeterminate CrossTie Loading Sheet
    // -----------------------------------------------------------------------

    pub fn show_loading_crosstie_sheet(&self, mtm: MainThreadMarker, filename: &str) {
        let window = make_dialog_window(mtm, "", 360.0, 96.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let row = make_horizontal_stack(mtm, 12.0);
        content.addSubview(&row);
        pin_edges(&row, &content, edge_insets(20.0, 22.0, 20.0, 22.0));

        let spinner = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(24.0, 24.0)),
        );
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setIndeterminate(true);
        spinner.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_size(&spinner, 24.0, 24.0);
        unsafe {
            spinner.startAnimation(None);
        }
        row.addArrangedSubview(&spinner);

        let label = make_label(
            mtm,
            &format!("Loading {}…", filename),
            13.0,
            weight_medium(),
            &color_label(),
        );
        row.addArrangedSubview(&label);

        self.present_window("loading_crosstie", window, bag);
    }

    pub fn hide_loading_crosstie_sheet(&self) {
        self.close_window("loading_crosstie");
    }

    // -----------------------------------------------------------------------
    // 9. GitHub Releases Auto-Updater Window (Sparkle-style native dialog)
    // -----------------------------------------------------------------------

    pub fn show_update_available_window(
        &self,
        mtm: MainThreadMarker,
        release: &cx_core::ReleaseInfo,
        engine: Option<&cx_core::EnginePaths>,
        dispatch: &ActionDispatcher,
    ) {
        let window = make_dialog_window(mtm, "Software Update", 520.0, 380.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(20.0, 22.0, 18.0, 22.0));

        // Top header: icon + title + version summary
        let hdr = make_horizontal_stack(mtm, 14.0);
        let icon_view = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(56.0, 56.0)),
        );
        icon_view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        if let Some(img) = load_crossover_icon(engine) {
            icon_view.setImage(Some(&img));
        }
        set_fixed_size(&icon_view, 56.0, 56.0);
        hdr.addArrangedSubview(&icon_view);

        let hdr_text = make_vertical_stack(mtm, 4.0);
        let title = make_label(
            mtm,
            "A new version of CrossOver-RS is available!",
            15.0,
            weight_bold(),
            &color_label(),
        );
        let subtitle = make_wrapping_label(
            mtm,
            &format!(
                "{} is now available (you have v{}). Would you like to download and install it from GitHub?",
                release.name,
                cx_core::CURRENT_VERSION
            ),
            12.0,
            weight_regular(),
            &color_secondary_label(),
        );
        hdr_text.addArrangedSubview(&title);
        hdr_text.addArrangedSubview(&subtitle);
        hdr.addArrangedSubview(&hdr_text);
        root.addArrangedSubview(&hdr);
        stretch_to_parent(&hdr, &root);

        // Release notes label + scrollable NSTextView
        let notes_hdr = make_label(mtm, "Release Notes:", 12.0, weight_semibold(), &color_label());
        root.addArrangedSubview(&notes_hdr);

        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(476.0, 175.0)),
        );
        scroll.setHasVerticalScroller(true);
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&scroll, 175.0);

        let tv = NSTextView::initWithFrame(
            NSTextView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(460.0, 170.0)),
        );
        tv.setEditable(false);
        tv.setFont(Some(&font_system(12.0)));
        let notes_text = if release.body.trim().is_empty() {
            format!("See full release details at {}", release.html_url)
        } else {
            release.body.clone()
        };
        tv.setString(&ns_str(&notes_text));
        scroll.setDocumentView(Some(&tv));
        root.addArrangedSubview(&scroll);
        stretch_to_parent(&scroll, &root);

        let sep = make_separator(mtm);
        root.addArrangedSubview(&sep);
        stretch_to_parent(&sep, &root);

        // Footer buttons
        let footer = make_horizontal_stack(mtm, 10.0);

        let d_gh = dispatch.clone();
        let url_gh = release.html_url.clone();
        let gh_btn = make_push_button(mtm, "View on GitHub", &bag, move || {
            d_gh(UiAction::OpenUrl(url_gh.clone()));
        });
        footer.addArrangedSubview(&gh_btn);
        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_later = window.clone();
        let later_btn = make_push_button(mtm, "Later", &bag, move || {
            win_later.close();
        });
        later_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&later_btn);

        let win_install = window.clone();
        let d_install = dispatch.clone();
        let rel_clone = release.clone();
        let install_btn = make_push_button(mtm, "Download & Install", &bag, move || {
            d_install(UiAction::InstallUpdate(rel_clone.clone()));
            win_install.close();
        });
        install_btn.setKeyEquivalent(&ns_str("\r"));
        install_btn.setBezelColor(Some(&color_control_accent()));
        install_btn.setEnabled(release.asset_url.is_some());
        footer.addArrangedSubview(&install_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        self.present_window("github_update", window, bag);
    }

    // -----------------------------------------------------------------------
    // 10. FSR 4.1 & OptiScaler Manager Window
    // -----------------------------------------------------------------------

    pub fn show_optiscaler_window(
        &self,
        mtm: MainThreadMarker,
        bottle: &BottleInfo,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let title = format!("FSR 4.1 & OptiScaler — {}", bottle.name);
        let window = make_dialog_window(mtm, &title, 610.0, 700.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 11.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 16.0, 20.0));

        // Intro header
        let hdr = make_wrapping_label(
            mtm,
            "Inject OptiScaler (optiscaler/OptiScaler) into any Windows game in this bottle to unlock FSR 4.1 (INT8 any-GPU or Native FP8), FSR 3.1, XeSS, DLSS→MetalFX, Frame Generation, and the in-game ImGui overlay.",
            12.0,
            weight_regular(),
            &color_secondary_label(),
        );
        root.addArrangedSubview(&hdr);
        stretch_to_parent(&hdr, &root);

        // --- Section 1: OptiScaler Runtime Cache ---
        let engine_opt = state.make_engine();
        let installed = engine_opt.as_ref().and_then(|e| e.installed_optiscaler());
        let detected_games = engine_opt
            .as_ref()
            .map(|e| e.scan_bottle_games(bottle))
            .unwrap_or_default();

        let runtime_hdr = make_label(
            mtm,
            "OptiScaler Runtime",
            12.5,
            weight_semibold(),
            &color_label(),
        );
        root.addArrangedSubview(&runtime_hdr);

        let (rt_text, rt_color) = match &installed {
            Some((tag, dir)) => (
                format!("Installed: {}  ({})", tag, dir.display()),
                color_system_green(),
            ),
            None => (
                "Not downloaded yet (will auto-download Stable on Inject, or download below)."
                    .to_string(),
                color_system_orange(),
            ),
        };
        let rt_status = make_label(mtm, &rt_text, 11.5, weight_medium(), &rt_color);
        rt_status.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        root.addArrangedSubview(&rt_status);
        stretch_to_parent(&rt_status, &root);

        let dl_row = make_horizontal_stack(mtm, 8.0);
        let stable_btn = make_push_button(mtm, "Download Stable (v0.9.5)", &bag, || {});
        dl_row.addArrangedSubview(&stable_btn);

        let nightly_btn = make_push_button(mtm, "Download Nightly (Opti v10)", &bag, || {});
        dl_row.addArrangedSubview(&nightly_btn);

        let cache_dir = state.user_paths.optiscaler_dir();
        let open_cache_btn = make_push_button(mtm, "Open Cache", &bag, move || {
            let _ = std::fs::create_dir_all(&cache_dir);
            let _ = Command::new("open").arg(&cache_dir).spawn();
        });
        dl_row.addArrangedSubview(&open_cache_btn);
        dl_row.addArrangedSubview(&make_flexible_spacer(mtm));
        root.addArrangedSubview(&dl_row);
        stretch_to_parent(&dl_row, &root);

        // Live download / extraction / injection progress bar
        let progress_col = make_vertical_stack(mtm, 4.0);
        let progress_bar = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(560.0, 12.0)),
        );
        progress_bar.setStyle(NSProgressIndicatorStyle::Bar);
        progress_bar.setIndeterminate(false);
        progress_bar.setMinValue(0.0);
        progress_bar.setMaxValue(100.0);
        progress_bar.setDoubleValue(0.0);
        progress_bar.setDisplayedWhenStopped(true);
        progress_bar.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&progress_bar, 12.0);
        progress_col.addArrangedSubview(&progress_bar);
        stretch_to_parent(&progress_bar, &progress_col);

        let progress_label = make_label(
            mtm,
            "Ready.",
            11.0,
            weight_regular(),
            &color_secondary_label(),
        );
        progress_label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        progress_col.addArrangedSubview(&progress_label);
        stretch_to_parent(&progress_label, &progress_col);
        progress_col.setHidden(true);
        root.addArrangedSubview(&progress_col);
        stretch_to_parent(&progress_col, &root);

        let sep1 = make_separator(mtm);
        root.addArrangedSubview(&sep1);
        stretch_to_parent(&sep1, &root);

        // --- Section 2: Target Game Directory ---
        let game_hdr = make_label(
            mtm,
            "Target Game",
            12.5,
            weight_semibold(),
            &color_label(),
        );
        root.addArrangedSubview(&game_hdr);

        let games_rc = Rc::new(detected_games);
        let initial_dir = games_rc
            .first()
            .map(|g| g.game_dir.display().to_string())
            .unwrap_or_default();

        let game_popup = make_popup(mtm);
        if games_rc.is_empty() {
            game_popup.addItemWithTitle(&ns_str(
                "No Steam / Epic / GOG games detected — click Browse… below",
            ));
            game_popup.setEnabled(false);
        } else {
            for g in games_rc.iter() {
                let badge = match &g.optiscaler_proxy {
                    Some(proxy) => format!(" [Injected: {}]", proxy),
                    None => " [Not injected]".to_string(),
                };
                game_popup.addItemWithTitle(&ns_str(&format!("{}{}", g.name, badge)));
            }
            game_popup.selectItemAtIndex(0);
        }
        let game_row = make_form_row(mtm, "Detected Game:", 120.0, &game_popup);
        root.addArrangedSubview(&game_row);
        stretch_to_parent(&game_row, &root);

        let dir_hbox = make_horizontal_stack(mtm, 8.0);
        let dir_field = make_editable_field(
            mtm,
            &initial_dir,
            "Game executable folder (e.g. .../Binaries/Win64)",
        );
        dir_hbox.addArrangedSubview(&dir_field);

        let dir_field_browse = dir_field.clone();
        let browse_game_btn = make_push_button(mtm, "Browse…", &bag, move || {
            if let Some(p) = pick_open_file(
                mtm,
                "Choose Game Executable Folder (where the main .exe lives)",
                &[],
                true,
            ) {
                dir_field_browse.setStringValue(&ns_str(&p.display().to_string()));
            }
        });
        set_fixed_width(&browse_game_btn, 84.0);
        dir_hbox.addArrangedSubview(&browse_game_btn);

        let dir_row = make_form_row(mtm, "Game Folder:", 120.0, &dir_hbox);
        root.addArrangedSubview(&dir_row);
        stretch_to_parent(&dir_row, &root);

        // Sync popup selection -> dir_field
        {
            let games_cb = Rc::clone(&games_rc);
            let dir_cb = dir_field.clone();
            bag.bind_popup(&game_popup, move |idx| {
                if idx >= 0 {
                    if let Some(g) = games_cb.get(idx as usize) {
                        dir_cb.setStringValue(&ns_str(&g.game_dir.display().to_string()));
                    }
                }
            });
        }

        let sep2 = make_separator(mtm);
        root.addArrangedSubview(&sep2);
        stretch_to_parent(&sep2, &root);

        // --- Section 3: OptiScaler & FSR 4.1 Configuration ---
        let cfg = &bottle.settings.optiscaler;

        let cfg_hdr = make_label(
            mtm,
            "Upscaler & Overlay Configuration",
            12.5,
            weight_semibold(),
            &color_label(),
        );
        root.addArrangedSubview(&cfg_hdr);

        let proxy_popup = make_popup(mtm);
        let mut proxy_sel: isize = 0;
        for (i, p) in ProxyDllName::ALL.iter().enumerate() {
            proxy_popup.addItemWithTitle(&ns_str(p.display_label()));
            if *p == cfg.proxy_dll {
                proxy_sel = i as isize;
            }
        }
        proxy_popup.selectItemAtIndex(proxy_sel);
        let proxy_row = make_form_row(mtm, "Proxy DLL:", 120.0, &proxy_popup);
        root.addArrangedSubview(&proxy_row);
        stretch_to_parent(&proxy_row, &root);

        let mode_popup = make_popup(mtm);
        let mut mode_sel: isize = 0;
        for (i, m) in Fsr4Mode::ALL.iter().enumerate() {
            mode_popup.addItemWithTitle(&ns_str(m.display_label()));
            if *m == cfg.fsr4_mode {
                mode_sel = i as isize;
            }
        }
        mode_popup.selectItemAtIndex(mode_sel);
        let mode_row = make_form_row(mtm, "Upscaler Mode:", 120.0, &mode_popup);
        root.addArrangedSubview(&mode_row);
        stretch_to_parent(&mode_row, &root);

        let preset_popup = make_popup(mtm);
        let presets = [
            "Preset 0 — Default (Balanced)",
            "Preset 1 — Quality",
            "Preset 2 — Sharp",
            "Preset 3 — Stability",
            "Preset 4 — Performance",
            "Preset 5 — Ultra Performance",
        ];
        for label in presets {
            preset_popup.addItemWithTitle(&ns_str(label));
        }
        preset_popup.selectItemAtIndex((cfg.fsr4_preset.min(5)) as isize);
        let preset_row = make_form_row(mtm, "FSR 4 Preset:", 120.0, &preset_popup);
        root.addArrangedSubview(&preset_row);
        stretch_to_parent(&preset_row, &root);

        let fg_popup = make_popup(mtm);
        let mut fg_sel: isize = 0;
        for (i, f) in FrameGenMode::ALL.iter().enumerate() {
            fg_popup.addItemWithTitle(&ns_str(f.display_label()));
            if *f == cfg.frame_gen {
                fg_sel = i as isize;
            }
        }
        fg_popup.selectItemAtIndex(fg_sel);
        let fg_row = make_form_row(mtm, "Frame Gen:", 120.0, &fg_popup);
        root.addArrangedSubview(&fg_row);
        stretch_to_parent(&fg_row, &root);

        let hotkey_popup = make_popup(mtm);
        let mut hk_sel: isize = 0;
        for (i, (vk, label)) in cx_core::MENU_HOTKEY_PRESETS.iter().enumerate() {
            hotkey_popup.addItemWithTitle(&ns_str(label));
            if *vk == cfg.shortcut_vk {
                hk_sel = i as isize;
            }
        }
        hotkey_popup.selectItemAtIndex(hk_sel);
        let hk_row = make_form_row(mtm, "Menu Hotkey:", 120.0, &hotkey_popup);
        root.addArrangedSubview(&hk_row);
        stretch_to_parent(&hk_row, &root);

        let overlay_cb = make_checkbox(
            mtm,
            "Enable In-Game Overlay GUI",
            cfg.enable_overlay,
            &bag,
            |_| {},
        );
        let overlay_row = make_indented_row(mtm, 128.0, &overlay_cb);
        root.addArrangedSubview(&overlay_row);
        stretch_to_parent(&overlay_row, &root);

        let spoof_cb = make_checkbox(
            mtm,
            "Spoof GPU (DXGI & Streamline — unlock upscaler options in any game)",
            cfg.spoof_dxgi,
            &bag,
            |_| {},
        );
        let spoof_row = make_indented_row(mtm, 128.0, &spoof_cb);
        root.addArrangedSubview(&spoof_row);
        stretch_to_parent(&spoof_row, &root);

        let env_cb = make_checkbox(
            mtm,
            "Export PROTON_FSR4_UPGRADE=1 & FSR4_UPGRADE=1 in bottle",
            cfg.enable_fsr4_upgrade_env,
            &bag,
            |_| {},
        );
        let env_row = make_indented_row(mtm, 128.0, &env_cb);
        root.addArrangedSubview(&env_row);
        stretch_to_parent(&env_row, &root);

        let watermark_cb = make_checkbox(
            mtm,
            "Show FSR 4 debug watermark",
            cfg.fsr4_watermark,
            &bag,
            |_| {},
        );
        let wm_row = make_indented_row(mtm, 128.0, &watermark_cb);
        root.addArrangedSubview(&wm_row);
        stretch_to_parent(&wm_row, &root);

        // Optional custom FSR 4 DLL row
        let dll_hbox = make_horizontal_stack(mtm, 6.0);
        let custom_dll_initial = cfg
            .custom_fsr4_dll
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let dll_field = make_editable_field(
            mtm,
            &custom_dll_initial,
            "Optional amdxcffx64.dll or amd_fidelityfx_upscaler_dx12.dll",
        );
        dll_hbox.addArrangedSubview(&dll_field);

        let dll_field_browse = dll_field.clone();
        let browse_dll_btn = make_push_button(mtm, "Browse…", &bag, move || {
            if let Some(p) = pick_open_file(mtm, "Select Custom FSR 4 DLL", &["dll"], false) {
                dll_field_browse.setStringValue(&ns_str(&p.display().to_string()));
            }
        });
        set_fixed_width(&browse_dll_btn, 78.0);
        dll_hbox.addArrangedSubview(&browse_dll_btn);

        let dll_row = make_form_row(mtm, "Custom FSR4 DLL:", 120.0, &dll_hbox);
        root.addArrangedSubview(&dll_row);
        stretch_to_parent(&dll_row, &root);

        root.addArrangedSubview(&make_flexible_spacer(mtm));

        let sep3 = make_separator(mtm);
        root.addArrangedSubview(&sep3);
        stretch_to_parent(&sep3, &root);

        // Helper closure to snapshot current form -> OptiScalerConfig
        let read_config = {
            let proxy_p = proxy_popup.clone();
            let mode_p = mode_popup.clone();
            let preset_p = preset_popup.clone();
            let fg_p = fg_popup.clone();
            let hk_p = hotkey_popup.clone();
            let ov_c = overlay_cb.clone();
            let sp_c = spoof_cb.clone();
            let en_c = env_cb.clone();
            let wm_c = watermark_cb.clone();
            let dll_f = dll_field.clone();
            Rc::new(move |enabled: bool| -> OptiScalerConfig {
                let proxy = ProxyDllName::ALL
                    .get(proxy_p.indexOfSelectedItem().max(0) as usize)
                    .copied()
                    .unwrap_or(ProxyDllName::Version);
                let mode = Fsr4Mode::ALL
                    .get(mode_p.indexOfSelectedItem().max(0) as usize)
                    .copied()
                    .unwrap_or(Fsr4Mode::Fsr41Int8);
                let preset = preset_p.indexOfSelectedItem().clamp(0, 5) as u8;
                let fg = FrameGenMode::ALL
                    .get(fg_p.indexOfSelectedItem().max(0) as usize)
                    .copied()
                    .unwrap_or(FrameGenMode::Disabled);
                let shortcut_vk = cx_core::MENU_HOTKEY_PRESETS
                    .get(hk_p.indexOfSelectedItem().max(0) as usize)
                    .map(|(vk, _)| *vk)
                    .unwrap_or(0xDD);
                let dll_str = dll_f.stringValue().to_string();
                let custom_fsr4_dll = if dll_str.trim().is_empty() {
                    None
                } else {
                    Some(PathBuf::from(dll_str.trim()))
                };
                OptiScalerConfig {
                    enabled,
                    proxy_dll: proxy,
                    fsr4_mode: mode,
                    fsr4_preset: preset,
                    enable_overlay: ov_c.state() == NSControlStateValueOn,
                    shortcut_vk,
                    frame_gen: fg,
                    spoof_dxgi: sp_c.state() == NSControlStateValueOn,
                    enable_fsr4_upgrade_env: en_c.state() == NSControlStateValueOn,
                    fsr4_watermark: wm_c.state() == NSControlStateValueOn,
                    custom_fsr4_dll,
                }
            })
        };

        // Footer buttons
        let footer = make_horizontal_stack(mtm, 8.0);

        let d_rm = dispatch.clone();
        let bname_rm = bottle.name.clone();
        let dir_rm = dir_field.clone();
        let rm_btn = make_push_button(mtm, "Remove from Game", &bag, move || {
            let p = dir_rm.stringValue().to_string();
            if !p.trim().is_empty() {
                d_rm(UiAction::RemoveOptiScaler {
                    bottle: bname_rm.clone(),
                    game_dir: PathBuf::from(p.trim()),
                });
            }
        });
        footer.addArrangedSubview(&rm_btn);

        let d_save = dispatch.clone();
        let bname_save = bottle.name.clone();
        let read_save = Rc::clone(&read_config);
        let save_btn = make_push_button(mtm, "Save Defaults", &bag, move || {
            let next_cfg = read_save(true);
            d_save(UiAction::SetBottleFsr4 {
                bottle: bname_save.clone(),
                enabled: true,
                config: next_cfg,
            });
        });
        footer.addArrangedSubview(&save_btn);

        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let active_timer: Rc<RefCell<Option<Retained<NSTimer>>>> = Rc::new(RefCell::new(None));
        let timer_target_slot: Rc<RefCell<Option<Retained<CxActionTarget>>>> =
            Rc::new(RefCell::new(None));
        let busy_flag = Rc::new(Cell::new(false));

        let win_close = window.clone();
        let timer_close = Rc::clone(&active_timer);
        let target_close = Rc::clone(&timer_target_slot);
        let close_btn = make_push_button(mtm, "Close", &bag, move || {
            if let Some(t) = timer_close.borrow_mut().take() {
                t.invalidate();
            }
            let _ = target_close.borrow_mut().take();
            win_close.close();
        });
        close_btn.setKeyEquivalent(&ns_str("\u{1b}"));
        footer.addArrangedSubview(&close_btn);

        let inject_btn = make_push_button(mtm, "Inject into Game", &bag, || {});
        inject_btn.setKeyEquivalent(&ns_str("\r"));
        inject_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&inject_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        // Shared async task runner with live progress bar polling on the main thread
        enum OptiTaskMsg {
            Progress(f64, String),
            Downloaded(Result<(String, PathBuf), String>),
            Injected(Result<(String, String, PathBuf, i32), String>),
        }

        let start_progress_poll = {
            let busy_rc = Rc::clone(&busy_flag);
            let timer_rc = Rc::clone(&active_timer);
            let target_rc = Rc::clone(&timer_target_slot);
            let prog_col_rc = progress_col.clone();
            let prog_bar_rc = progress_bar.clone();
            let prog_lbl_rc = progress_label.clone();
            let rt_lbl_rc = rt_status.clone();
            let stable_b = stable_btn.clone();
            let nightly_b = nightly_btn.clone();
            let inject_b = inject_btn.clone();
            let rm_b = rm_btn.clone();
            let win_rc = window.clone();
            let d_refresh = dispatch.clone();

            Rc::new(move |rx: mpsc::Receiver<OptiTaskMsg>| {
                busy_rc.set(true);
                stable_b.setEnabled(false);
                nightly_b.setEnabled(false);
                inject_b.setEnabled(false);
                rm_b.setEnabled(false);
                prog_col_rc.setHidden(false);
                prog_bar_rc.setDoubleValue(2.0);
                prog_lbl_rc.setTextColor(Some(&color_secondary_label()));
                prog_lbl_rc.setStringValue(&ns_str("Starting…"));

                let rx_cell = Rc::new(RefCell::new(rx));
                let busy_t = Rc::clone(&busy_rc);
                let timer_t = Rc::clone(&timer_rc);
                let target_t = Rc::clone(&target_rc);
                let bar_t = prog_bar_rc.clone();
                let lbl_t = prog_lbl_rc.clone();
                let rt_t = rt_lbl_rc.clone();
                let sb_t = stable_b.clone();
                let nb_t = nightly_b.clone();
                let ib_t = inject_b.clone();
                let rb_t = rm_b.clone();
                let w_t = win_rc.clone();
                let d_t = d_refresh.clone();

                let target = CxActionTarget::new(mtm, move || {
                    if !w_t.isVisible() {
                        if let Some(t) = timer_t.borrow_mut().take() {
                            t.invalidate();
                        }
                        let _ = target_t.borrow_mut().take();
                        busy_t.set(false);
                        return;
                    }

                    let mut msgs = Vec::new();
                    if let Ok(guard) = rx_cell.try_borrow() {
                        while let Ok(m) = guard.try_recv() {
                            msgs.push(m);
                        }
                    }

                    for m in msgs {
                        match m {
                            OptiTaskMsg::Progress(frac, text) => {
                                bar_t.setDoubleValue((frac.clamp(0.0, 1.0)) * 100.0);
                                lbl_t.setTextColor(Some(&color_secondary_label()));
                                lbl_t.setStringValue(&ns_str(&text));
                            }
                            OptiTaskMsg::Downloaded(res) => {
                                busy_t.set(false);
                                sb_t.setEnabled(true);
                                nb_t.setEnabled(true);
                                ib_t.setEnabled(true);
                                rb_t.setEnabled(true);
                                if let Some(t) = timer_t.borrow_mut().take() {
                                    t.invalidate();
                                }
                                let _ = target_t.borrow_mut().take();
                                match res {
                                    Ok((tag, dir)) => {
                                        bar_t.setDoubleValue(100.0);
                                        lbl_t.setTextColor(Some(&color_system_green()));
                                        lbl_t.setStringValue(&ns_str(&format!(
                                            "OptiScaler {} downloaded and extracted successfully.",
                                            tag
                                        )));
                                        rt_t.setTextColor(Some(&color_system_green()));
                                        rt_t.setStringValue(&ns_str(&format!(
                                            "Installed: {}  ({})",
                                            tag,
                                            dir.display()
                                        )));
                                    }
                                    Err(err) => {
                                        bar_t.setDoubleValue(0.0);
                                        lbl_t.setTextColor(Some(&color_system_red()));
                                        lbl_t.setStringValue(&ns_str(&err));
                                        let alert = NSAlert::new(mtm);
                                        alert.setAlertStyle(NSAlertStyle::Critical);
                                        alert.setMessageText(&ns_str("OptiScaler Download Failed"));
                                        alert.setInformativeText(&ns_str(&err));
                                        alert.addButtonWithTitle(&ns_str("OK"));
                                        alert.runModal();
                                    }
                                }
                            }
                            OptiTaskMsg::Injected(res) => {
                                busy_t.set(false);
                                sb_t.setEnabled(true);
                                nb_t.setEnabled(true);
                                ib_t.setEnabled(true);
                                rb_t.setEnabled(true);
                                if let Some(t) = timer_t.borrow_mut().take() {
                                    t.invalidate();
                                }
                                let _ = target_t.borrow_mut().take();
                                d_t(UiAction::RefreshBottles);
                                match res {
                                    Ok((version, proxy, game_dir, hk_vk)) => {
                                        let hk_name = cx_core::menu_hotkey_name(hk_vk);
                                        bar_t.setDoubleValue(100.0);
                                        lbl_t.setTextColor(Some(&color_system_green()));
                                        lbl_t.setStringValue(&ns_str(&format!(
                                            "Injected OptiScaler {} ({}) — press {} in-game for GUI.",
                                            version, proxy, hk_name
                                        )));
                                        rt_t.setTextColor(Some(&color_system_green()));
                                        rt_t.setStringValue(&ns_str(&format!(
                                            "Installed: {}",
                                            version
                                        )));
                                        let alert = NSAlert::new(mtm);
                                        alert.setAlertStyle(NSAlertStyle::Informational);
                                        alert.setMessageText(&ns_str("FSR 4.1 / OptiScaler Injected"));
                                        alert.setInformativeText(&ns_str(&format!(
                                            "Injected OptiScaler {} ({}) into {}.\n\nBottle WINEDLLOVERRIDES and FSR 4.1 environment variables have been configured. Launch your game and press {} to open the in-game OptiScaler GUI.",
                                            version,
                                            proxy,
                                            game_dir.display(),
                                            hk_name
                                        )));
                                        alert.addButtonWithTitle(&ns_str("OK"));
                                        alert.runModal();
                                    }
                                    Err(err) => {
                                        bar_t.setDoubleValue(0.0);
                                        lbl_t.setTextColor(Some(&color_system_red()));
                                        lbl_t.setStringValue(&ns_str(&err));
                                        let alert = NSAlert::new(mtm);
                                        alert.setAlertStyle(NSAlertStyle::Critical);
                                        alert.setMessageText(&ns_str("OptiScaler Injection Failed"));
                                        alert.setInformativeText(&ns_str(&err));
                                        alert.addButtonWithTitle(&ns_str("OK"));
                                        alert.runModal();
                                    }
                                }
                            }
                        }
                    }
                });

                if let Some(old) = timer_rc.borrow_mut().take() {
                    old.invalidate();
                }
                let timer = unsafe {
                    NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                        0.06,
                        &target,
                        sel!(invoke:),
                        None,
                        true,
                    )
                };
                *target_rc.borrow_mut() = Some(target);
                *timer_rc.borrow_mut() = Some(timer);
            })
        };

        // Bind Download Stable
        {
            let engine_s = engine_opt.clone();
            let busy_s = Rc::clone(&busy_flag);
            let poll_s = Rc::clone(&start_progress_poll);
            bag.bind_button(&stable_btn, move || {
                if busy_s.get() {
                    return;
                }
                let Some(engine) = engine_s.clone() else {
                    return;
                };
                let (tx, rx) = mpsc::channel();
                poll_s(rx);
                std::thread::spawn(move || {
                    let res = engine
                        .download_optiscaler_with_progress(false, &mut |frac, msg| {
                            let _ = tx.send(OptiTaskMsg::Progress(frac, msg.to_string()));
                        })
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(OptiTaskMsg::Downloaded(res));
                });
            });
        }

        // Bind Download Nightly
        {
            let engine_n = engine_opt.clone();
            let busy_n = Rc::clone(&busy_flag);
            let poll_n = Rc::clone(&start_progress_poll);
            bag.bind_button(&nightly_btn, move || {
                if busy_n.get() {
                    return;
                }
                let Some(engine) = engine_n.clone() else {
                    return;
                };
                let (tx, rx) = mpsc::channel();
                poll_n(rx);
                std::thread::spawn(move || {
                    let res = engine
                        .download_optiscaler_with_progress(true, &mut |frac, msg| {
                            let _ = tx.send(OptiTaskMsg::Progress(frac, msg.to_string()));
                        })
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(OptiTaskMsg::Downloaded(res));
                });
            });
        }

        // Bind Inject into Game (with live download + extract + inject progress bar!)
        {
            let engine_i = engine_opt;
            let bottle_i = bottle.clone();
            let busy_i = Rc::clone(&busy_flag);
            let poll_i = Rc::clone(&start_progress_poll);
            let dir_inj = dir_field.clone();
            let read_inj = Rc::clone(&read_config);
            bag.bind_button(&inject_btn, move || {
                if busy_i.get() {
                    return;
                }
                let p = dir_inj.stringValue().to_string();
                let trimmed = p.trim();
                if trimmed.is_empty() {
                    let alert = NSAlert::new(mtm);
                    alert.setAlertStyle(NSAlertStyle::Warning);
                    alert.setMessageText(&ns_str("Select a Game Folder"));
                    alert.setInformativeText(&ns_str(
                        "Choose a detected game or click Browse… to select the folder containing the game's main .exe (for Unreal Engine games, pick the .../Binaries/Win64 folder).",
                    ));
                    alert.addButtonWithTitle(&ns_str("OK"));
                    alert.runModal();
                    return;
                }
                let Some(engine) = engine_i.clone() else {
                    return;
                };
                let next_cfg = read_inj(true);
                let hk_vk = next_cfg.shortcut_vk;
                let game_dir = PathBuf::from(trimmed);
                let b_clone = bottle_i.clone();
                let (tx, rx) = mpsc::channel();
                poll_i(rx);
                std::thread::spawn(move || {
                    let res = engine
                        .inject_optiscaler_into_game_with_progress(
                            &b_clone,
                            &game_dir,
                            &next_cfg,
                            &mut |frac, msg| {
                                let _ = tx.send(OptiTaskMsg::Progress(frac, msg.to_string()));
                            },
                        )
                        .map(|m| (m.version, m.proxy_dll, game_dir, hk_vk))
                        .map_err(|e| format!("{:#}", e));
                    let _ = tx.send(OptiTaskMsg::Injected(res));
                });
            });
        }

        self.present_window("optiscaler_manager", window, bag);
    }

    // -----------------------------------------------------------------------
    // 11. Custom Wine / Proton / GPTK Engines Manager Window
    // -----------------------------------------------------------------------

    pub fn show_custom_engines_window(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let window = make_dialog_window(mtm, "Manage Custom Wine / Proton Engines", 580.0, 420.0);
        let bag = RetainBag::new();
        let content = window.contentView().expect("dialog window has contentView");

        let root = make_vertical_stack(mtm, 12.0);
        content.addSubview(&root);
        pin_edges(&root, &content, edge_insets(18.0, 20.0, 16.0, 20.0));

        let desc = make_wrapping_label(
            mtm,
            "Register custom Wine, Proton / GE-Proton, Game Porting Toolkit, or alternate CrossOver engine directories or .app bundles. Once added, select any engine per bottle under Advanced Settings → Engine.",
            12.0,
            weight_regular(),
            &color_secondary_label(),
        );
        root.addArrangedSubview(&desc);
        stretch_to_parent(&desc, &root);

        // Built-in default engine summary
        let built_in_text = match &state.engine_paths {
            Some(ep) => format!(
                "Default Built-in Engine: CrossOver Wine ({})",
                ep.cx_root.display()
            ),
            None => "Default Built-in Engine: Not found".to_string(),
        };
        let built_in_lbl = make_label(
            mtm,
            &built_in_text,
            11.5,
            weight_medium(),
            &color_secondary_label(),
        );
        built_in_lbl.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        root.addArrangedSubview(&built_in_lbl);
        stretch_to_parent(&built_in_lbl, &root);

        // Scrollable list of registered custom engines
        let list_doc = CxFlippedView::new(mtm);
        list_doc.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(520.0, 220.0)));
        let list_stack = make_vertical_stack(mtm, 8.0);
        list_doc.addSubview(&list_stack);
        pin_edges(&list_stack, &list_doc, edge_insets(10.0, 10.0, 10.0, 10.0));

        if state.prefs.custom_engines.is_empty() {
            let empty_lbl = make_wrapping_label(
                mtm,
                "No custom engines registered yet.\n\nClick \"Add Engine Folder…\" below to point to a custom Proton folder (containing files/bin/wine64), a custom Wine prefix (bin/wine), a GPTK build, or a .app bundle.",
                12.0,
                weight_regular(),
                &color_tertiary_label(),
            );
            list_stack.addArrangedSubview(&empty_lbl);
            stretch_to_parent(&empty_lbl, &list_stack);
        } else {
            for eng in &state.prefs.custom_engines {
                let row = make_horizontal_stack(mtm, 10.0);

                let info_col = make_vertical_stack(mtm, 2.0);
                let title_str = format!("{}  [{}]", eng.name, eng.kind.display_name());
                let name_lbl = make_label(mtm, &title_str, 13.0, weight_semibold(), &color_label());
                let path_str = format!("{}  •  {}", eng.version, eng.root_path.display());
                let path_lbl = make_label(
                    mtm,
                    &path_str,
                    11.0,
                    weight_regular(),
                    &color_secondary_label(),
                );
                path_lbl.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
                info_col.addArrangedSubview(&name_lbl);
                info_col.addArrangedSubview(&path_lbl);
                row.addArrangedSubview(&info_col);

                row.addArrangedSubview(&make_flexible_spacer(mtm));

                let d_rm = dispatch.clone();
                let eng_id = eng.id.clone();
                let rm_btn = make_push_button(mtm, "Remove", &bag, move || {
                    d_rm(UiAction::RemoveCustomEngine(eng_id.clone()));
                });
                set_fixed_width(&rm_btn, 76.0);
                row.addArrangedSubview(&rm_btn);

                list_stack.addArrangedSubview(&row);
                stretch_to_parent(&row, &list_stack);

                let row_sep = make_separator(mtm);
                list_stack.addArrangedSubview(&row_sep);
                stretch_to_parent(&row_sep, &list_stack);
            }
        }

        let scroll = make_scroll_view(mtm, &list_doc);
        scroll.setBorderType(NSBorderType::BezelBorder);
        set_fixed_height(&scroll, 225.0);
        root.addArrangedSubview(&scroll);
        stretch_to_parent(&scroll, &root);

        let sep = make_separator(mtm);
        root.addArrangedSubview(&sep);
        stretch_to_parent(&sep, &root);

        // Footer
        let footer = make_horizontal_stack(mtm, 10.0);
        let d_add = dispatch.clone();
        let add_btn = make_push_button(mtm, "Add Engine Folder…", &bag, move || {
            let panel = NSOpenPanel::openPanel(mtm);
            panel.setTitle(Some(&ns_str(
                "Select Custom Wine, Proton, GPTK, or .app Engine",
            )));
            panel.setCanChooseFiles(true);
            panel.setCanChooseDirectories(true);
            panel.setAllowsMultipleSelection(false);
            if panel.runModal() == NSModalResponseOK {
                if let Some(p) = panel
                    .URL()
                    .and_then(|u| u.path())
                    .map(|s| PathBuf::from(s.to_string()))
                {
                    d_add(UiAction::AddCustomEngine(p));
                }
            }
        });
        add_btn.setBezelColor(Some(&color_control_accent()));
        footer.addArrangedSubview(&add_btn);

        footer.addArrangedSubview(&make_flexible_spacer(mtm));

        let win_close = window.clone();
        let close_btn = make_push_button(mtm, "Done", &bag, move || {
            win_close.close();
        });
        close_btn.setKeyEquivalent(&ns_str("\r"));
        footer.addArrangedSubview(&close_btn);

        root.addArrangedSubview(&footer);
        stretch_to_parent(&footer, &root);

        self.present_window("custom_engines_manager", window, bag);
    }
}

// ---------------------------------------------------------------------------
// 6. Untrusted CrossTie Security Alert
// ---------------------------------------------------------------------------

/// Shows the CrossOver untrusted CrossTie warning alert (`"Don't Load"` / `"Load"`).
/// Returns `true` only if the user explicitly clicks `"Load"`.
pub fn show_untrusted_crosstie_alert(mtm: MainThreadMarker, filename: &str) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&ns_str("Load untrusted CrossTie file?"));
    alert.setInformativeText(&ns_str(&format!(
        "The file '{}' is not signed by CodeWeavers. Only load CrossTie files from sources you trust.",
        filename
    )));
    alert.addButtonWithTitle(&ns_str("Don't Load"));
    alert.addButtonWithTitle(&ns_str("Load"));
    alert.runModal() == NSAlertSecondButtonReturn
}

// ---------------------------------------------------------------------------
// Internal UI Builders & Helpers
// ---------------------------------------------------------------------------

fn make_dialog_window(
    mtm: MainThreadMarker,
    title: &str,
    width: f64,
    height: f64,
) -> Retained<NSWindow> {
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
    unsafe {
        window.setReleasedWhenClosed(false);
    }
    window.setTitle(&ns_str(title));
    window
}

fn make_editable_field(
    mtm: MainThreadMarker,
    initial: &str,
    placeholder: &str,
) -> Retained<NSTextField> {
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

fn make_secure_field(mtm: MainThreadMarker, placeholder: &str) -> Retained<NSSecureTextField> {
    let field = NSSecureTextField::initWithFrame(
        NSSecureTextField::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(260.0, 24.0)),
    );
    field.setEditable(true);
    field.setSelectable(true);
    field.setBezeled(true);
    field.setFont(Some(&font_system(13.0)));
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

fn make_link_button(
    mtm: MainThreadMarker,
    title: &str,
    bag: &RetainBag,
    on_click: impl Fn() + 'static,
) -> Retained<NSButton> {
    let btn = NSButton::initWithFrame(
        NSButton::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(140.0, 18.0)),
    );
    btn.setButtonType(NSButtonType::MomentaryPushIn);
    btn.setBezelStyle(NSBezelStyle::AccessoryBarAction);
    btn.setBordered(false);

    let font = font_system(11.5);
    let link_color = color_link();
    let font_key = ns_str("NSFont");
    let color_key = ns_str("NSColor");
    let keys = [&*font_key, &*color_key];
    let vals: [&AnyObject; 2] = [&*font, &*link_color];
    let attrs = NSDictionary::from_slices(&keys, &vals);
    let attr_title = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &ns_str(title),
            Some(&attrs),
        )
    };
    btn.setAttributedTitle(&attr_title);
    btn.setFont(Some(&font));
    btn.setContentTintColor(Some(&link_color));
    btn.setAlignment(NSTextAlignment::Left);
    btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    bag.bind_button(&btn, on_click);
    btn
}

fn make_form_row(
    mtm: MainThreadMarker,
    label_text: &str,
    label_width: f64,
    control: &NSView,
) -> Retained<NSStackView> {
    let row = make_horizontal_stack(mtm, 8.0);
    let label = make_label(mtm, label_text, 13.0, weight_regular(), &color_label());
    label.setAlignment(NSTextAlignment::Right);
    set_fixed_width(&label, label_width);
    row.addArrangedSubview(&label);
    row.addArrangedSubview(control);
    row
}

fn make_indented_row(mtm: MainThreadMarker, indent: f64, view: &NSView) -> Retained<NSStackView> {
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
    v.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    v.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Vertical);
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

fn make_mono_log_view(
    mtm: MainThreadMarker,
    font_size: f64,
) -> (Retained<NSScrollView>, Retained<NSTextView>) {
    let scroll = NSScrollView::initWithFrame(
        NSScrollView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(460.0, 150.0)),
    );
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(false);
    scroll.setAutohidesScrollers(true);
    scroll.setTranslatesAutoresizingMaskIntoConstraints(false);

    let tv = NSTextView::initWithFrame(
        NSTextView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(460.0, 150.0)),
    );
    tv.setEditable(false);
    tv.setSelectable(true);
    tv.setFont(Some(&font_mono(font_size)));
    tv.setVerticallyResizable(true);
    tv.setHorizontallyResizable(false);
    tv.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    tv.setString(&ns_str(""));

    scroll.setDocumentView(Some(&tv));
    (scroll, tv)
}

fn append_text_view(tv: &NSTextView, chunk: &str) {
    let current = tv.string().to_string();
    let combined = format!("{}{}", current, chunk);
    tv.setString(&ns_str(&combined));
    let len = tv.string().length();
    tv.scrollRangeToVisible(NSRange::new(len, 0));
}

fn collect_published_bottle_names(state: &AppState) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();

    for b in &state.bottles {
        if b.is_published && seen.insert(b.name.to_lowercase()) {
            out.push(b.name.clone());
        }
    }

    let mut dirs: Vec<PathBuf> = vec![PathBuf::from(PUBLISHED_BOTTLES_DIR)];
    for d in &state.user_paths.managed_bottles_dirs {
        if !dirs.contains(d) {
            dirs.push(d.clone());
        }
    }

    for dir in dirs {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir()
                    && let Some(name) = entry.file_name().to_str()
                    && !name.starts_with('.')
                    && seen.insert(name.to_lowercase())
                {
                    out.push(name.to_string());
                }
            }
        }
    }

    out
}

fn open_external_url(url_str: &str) {
    if let Some(url) = NSURL::URLWithString(&ns_str(url_str)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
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
