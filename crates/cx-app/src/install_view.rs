#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cx_catalog::AppProfile;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBezelStyle, NSBorderType, NSButton, NSButtonType,
    NSCellImagePosition, NSColor, NSImageScaling, NSImageView, NSLayoutAttribute,
    NSLayoutConstraint, NSLayoutConstraintOrientation, NSMenu, NSMenuItem, NSProgressIndicator,
    NSProgressIndicatorStyle, NSScrollView, NSSearchField, NSStackView, NSStackViewDistribution,
    NSStandardKeyBindingResponding, NSTextField, NSTextView, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSDictionary, NSPoint, NSRect, NSSize,
};

use crate::sheets::pick_open_file;
use crate::state::{
    ActionDispatcher, AppState, InstallTargetBottle, InstallerSourceChoice, UiAction,
};
use crate::theme::{
    color_control_accent, color_control_background, color_label, color_link,
    color_secondary_label, color_system_green, color_system_orange, color_system_red, edge_insets,
    font_mono, font_system, load_exe_icon, load_image, make_horizontal_stack, make_label,
    make_section_header, make_separator, make_vertical_stack, make_wrapping_label, ns_str,
    pin_edges, pin_edges_zero, set_fixed_height, set_fixed_size, set_fixed_width, sf_symbol,
    weight_bold, weight_medium, weight_regular, weight_semibold,
};
use crate::widgets::{
    make_push_button, make_scroll_view, make_star_rating_view, CxClickableView, CxDragView,
    CxFlippedView, CxTextFieldDelegate, RetainBag,
};

const INSTALLER_EXTENSIONS: &[&str] = &["exe", "msi", "zip", "cab", "tie", "c4p"];
const COLLAPSE_CHAR_LIMIT: usize = 260;

/// Native AppKit Install View matching CrossOver 26.3's `PackageView.nib`,
/// `PackageViewItem.nib`, and `InstallSummaryDetailView.nib`.
pub struct InstallView {
    pub root: Retained<NSView>,
    drag_view: Retained<CxDragView>,
    search_field: RefCell<Option<Retained<NSSearchField>>>,
    bag: RetainBag,
    browse_title: RefCell<Option<Retained<NSTextField>>>,
    results_stack: RefCell<Option<Retained<NSStackView>>>,
    results_bag: RetainBag,
    is_browse_mounted: Cell<bool>,
}

impl InstallView {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let drag_view = CxDragView::with_frame(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(720.0, 580.0)),
        );
        let root: Retained<NSView> = Retained::into_super(drag_view.clone());

        Self {
            root,
            drag_view,
            search_field: RefCell::new(None),
            bag: RetainBag::new(),
            browse_title: RefCell::new(None),
            results_stack: RefCell::new(None),
            results_bag: RetainBag::new(),
            is_browse_mounted: Cell::new(false),
        }
    }

    /// Focuses the catalog search field if the Install View is in Browse mode.
    pub fn focus_search(&self) {
        if let Some(ref sf) = *self.search_field.borrow() {
            if let Some(win) = sf.window() {
                win.makeFirstResponder(Some(sf));
            }
        }
    }

    /// Rebuilds the Install View for the current `AppState`:
    /// - **State A (Browse)** when `state.install_state.selected_app.is_none()`
    ///   (keeps the `NSSearchField` persistent so typing never loses focus!)
    /// - **State B (Detail / Progress)** when `state.install_state.selected_app.is_some()`
    pub fn rebuild(&self, mtm: MainThreadMarker, state: &AppState, dispatch: &ActionDispatcher) {
        let target_hint = state.install_state.target_bottle_hint.clone();
        let d_drop = Rc::clone(dispatch);
        self.drag_view.set_on_drop(move |paths| {
            d_drop(UiAction::DropFiles {
                paths,
                target_bottle: target_hint.clone(),
            });
        });

        if let Some(ref app) = state.install_state.selected_app {
            self.build_detail_state(mtm, app, state, dispatch);
        } else if self.is_browse_mounted.get() {
            // Update persistent header without recreating NSSearchField
            if let Some(ref title_lbl) = *self.browse_title.borrow() {
                title_lbl.setStringValue(&ns_str(&browse_header_title(
                    state.install_state.target_bottle_hint.as_deref(),
                )));
            }
            if let Some(ref sf) = *self.search_field.borrow() {
                let current = sf.stringValue().to_string();
                if current != state.install_state.search_query {
                    sf.setStringValue(&ns_str(&state.install_state.search_query));
                }
            }
            self.rebuild_results_only(mtm, state, dispatch);
        } else {
            self.mount_browse_state(mtm, state, dispatch);
        }
    }

    /// Rebuilds only the scrollable catalog results stack in Browse mode without
    /// touching the search field or its responder/selection state.
    pub fn rebuild_results_only(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        let Some(results_stack) = self.results_stack.borrow().clone() else {
            return;
        };

        clear_stack_views(&results_stack);
        self.results_bag.clear();

        if state.catalog_loading {
            let loading_box = make_vertical_stack(mtm, 10.0);
            loading_box.setAlignment(NSLayoutAttribute::CenterX);

            let spinner = NSProgressIndicator::initWithFrame(
                NSProgressIndicator::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(28.0, 28.0)),
            );
            spinner.setStyle(NSProgressIndicatorStyle::Spinning);
            spinner.setIndeterminate(true);
            unsafe {
                spinner.startAnimation(None);
            }
            set_fixed_size(&spinner, 28.0, 28.0);

            let lbl = make_label(
                mtm,
                "Loading application database…",
                13.0,
                weight_regular(),
                &color_secondary_label(),
            );

            let top_pad = make_v_spacer(mtm, 48.0);
            loading_box.addArrangedSubview(&top_pad);
            loading_box.addArrangedSubview(&spinner);
            loading_box.addArrangedSubview(&lbl);

            results_stack.addArrangedSubview(&loading_box);
            stretch_horizontal(&loading_box, &results_stack);
            return;
        }

        let Some(ref catalog) = state.catalog else {
            let empty_box = make_centered_message(mtm, "Application database is unavailable.");
            results_stack.addArrangedSubview(&empty_box);
            stretch_horizontal(&empty_box, &results_stack);
            return;
        };

        let query = state.install_state.search_query.trim();
        let apps: Vec<&AppProfile> = if query.is_empty() {
            catalog.popular_apps(state.prefs.hide_untested_apps)
        } else {
            catalog.search(query, state.prefs.hide_untested_apps, 60)
        };

        if query.is_empty() {
            let section_hdr = make_label(
                mtm,
                "Popular Applications",
                18.0,
                weight_semibold(),
                &color_label(),
            );
            results_stack.addArrangedSubview(&section_hdr);
            results_stack.setCustomSpacing_afterView(10.0, &section_hdr);
        }

        if apps.is_empty() {
            let no_res = make_centered_message(mtm, "No Results");
            results_stack.addArrangedSubview(&no_res);
            stretch_horizontal(&no_res, &results_stack);
            return;
        }

        // 2-column grid of equal-width PackageViewItem cells (32pt column gap)
        for pair in apps.chunks(2) {
            let grid_row = make_horizontal_stack(mtm, 32.0);
            grid_row.setDistribution(NSStackViewDistribution::FillEqually);

            let left_cell = build_package_cell(mtm, pair[0], state, dispatch);
            grid_row.addArrangedSubview(&left_cell);

            if let Some(second_app) = pair.get(1) {
                let right_cell = build_package_cell(mtm, second_app, state, dispatch);
                grid_row.addArrangedSubview(&right_cell);
                left_cell
                    .widthAnchor()
                    .constraintEqualToAnchor(&right_cell.widthAnchor())
                    .setActive(true);
            } else {
                let placeholder = NSView::initWithFrame(
                    NSView::alloc(mtm),
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 78.0)),
                );
                placeholder.setTranslatesAutoresizingMaskIntoConstraints(false);
                set_fixed_height(&placeholder, 78.0);
                grid_row.addArrangedSubview(&placeholder);
                left_cell
                    .widthAnchor()
                    .constraintEqualToAnchor(&placeholder.widthAnchor())
                    .setActive(true);
            }

            results_stack.addArrangedSubview(&grid_row);
            stretch_horizontal(&grid_row, &results_stack);
        }
    }

    // -----------------------------------------------------------------------
    // State A: Browse / Software Catalog
    // -----------------------------------------------------------------------

    fn mount_browse_state(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        self.clear_root();

        let container = CxFlippedView::new(mtm);
        self.root.addSubview(&container);
        pin_edges_zero(&container, &self.root);

        // Generous clean header (36pt top, 32pt left/right, NO divider line)
        let header_wrap = CxFlippedView::new(mtm);
        let header_stack = make_vertical_stack(mtm, 14.0);
        header_wrap.addSubview(&header_stack);
        pin_edges(
            &header_stack,
            &header_wrap,
            edge_insets(36.0, 32.0, 8.0, 32.0),
        );

        let title_text = browse_header_title(state.install_state.target_bottle_hint.as_deref());
        let title_label = make_label(mtm, &title_text, 26.0, weight_medium(), &color_label());
        header_stack.addArrangedSubview(&title_label);
        stretch_horizontal(&title_label, &header_stack);

        // Search + Unlisted Row (14pt below title)
        let search_row = make_horizontal_stack(mtm, 12.0);

        let sf = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(210.0, 28.0)),
        );
        sf.setPlaceholderString(Some(&ns_str("Search")));
        sf.setStringValue(&ns_str(&state.install_state.search_query));
        sf.setSendsSearchStringImmediately(true);
        sf.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_size(&sf, 210.0, 28.0);

        let d_search = Rc::clone(dispatch);
        let sf_delegate = CxTextFieldDelegate::on_change(mtm, move |query| {
            d_search(UiAction::UpdateCatalogSearch(query));
        });
        sf_delegate.attach_to_search_field(&sf);
        self.bag.push(sf_delegate);

        search_row.addArrangedSubview(&sf);
        search_row.addArrangedSubview(&make_h_spacer(mtm));

        // Right-aligned unlisted prompt + borderless blue link button (4pt gap)
        let unlisted_group = make_horizontal_stack(mtm, 4.0);
        let hint_lbl = make_label(
            mtm,
            "Can't find what you're looking for?",
            12.0,
            weight_regular(),
            &color_secondary_label(),
        );
        unlisted_group.addArrangedSubview(&hint_lbl);

        let d_unlisted = Rc::clone(dispatch);
        let unlisted_btn = make_link_button(
            mtm,
            "Install an unlisted application",
            None,
            &self.bag,
            move || {
                d_unlisted(UiAction::SelectUnlistedApp);
            },
        );
        unlisted_group.addArrangedSubview(&unlisted_btn);
        search_row.addArrangedSubview(&unlisted_group);

        header_stack.addArrangedSubview(&search_row);
        stretch_horizontal(&search_row, &header_stack);

        // Scrollable results body (18pt top + 8pt header bottom = 26pt below search row)
        let doc_view = CxFlippedView::new(mtm);
        let results_stack = make_vertical_stack(mtm, 0.0);
        doc_view.addSubview(&results_stack);
        pin_edges(
            &results_stack,
            &doc_view,
            edge_insets(18.0, 32.0, 32.0, 32.0),
        );
        let scroll = make_scroll_view(mtm, &doc_view);

        container.addSubview(&header_wrap);
        container.addSubview(&scroll);

        let c_h_top = header_wrap
            .topAnchor()
            .constraintEqualToAnchor(&container.topAnchor());
        let c_h_lead = header_wrap
            .leadingAnchor()
            .constraintEqualToAnchor(&container.leadingAnchor());
        let c_h_trail = header_wrap
            .trailingAnchor()
            .constraintEqualToAnchor(&container.trailingAnchor());

        let c_sc_top = scroll
            .topAnchor()
            .constraintEqualToAnchor(&header_wrap.bottomAnchor());
        let c_sc_lead = scroll
            .leadingAnchor()
            .constraintEqualToAnchor(&container.leadingAnchor());
        let c_sc_trail = scroll
            .trailingAnchor()
            .constraintEqualToAnchor(&container.trailingAnchor());
        let c_sc_bot = scroll
            .bottomAnchor()
            .constraintEqualToAnchor(&container.bottomAnchor());

        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            c_h_top, c_h_lead, c_h_trail, c_sc_top, c_sc_lead, c_sc_trail, c_sc_bot,
        ]));

        *self.browse_title.borrow_mut() = Some(title_label);
        *self.search_field.borrow_mut() = Some(sf);
        *self.results_stack.borrow_mut() = Some(results_stack);
        self.is_browse_mounted.set(true);

        self.rebuild_results_only(mtm, state, dispatch);
    }

    // -----------------------------------------------------------------------
    // State B: Installer Detail / Progress View
    // -----------------------------------------------------------------------

    fn build_detail_state(
        &self,
        mtm: MainThreadMarker,
        app: &AppProfile,
        state: &AppState,
        dispatch: &ActionDispatcher,
    ) {
        self.clear_root();

        let is_installing = state.install_state.is_installing;

        let container = CxFlippedView::new(mtm);
        self.root.addSubview(&container);
        pin_edges_zero(&container, &self.root);

        // ---- Top Bar ----
        let top_bar = CxFlippedView::new(mtm);
        let top_stack = make_vertical_stack(mtm, 10.0);
        top_bar.addSubview(&top_stack);
        pin_edges(&top_stack, &top_bar, edge_insets(34.0, 24.0, 14.0, 24.0));

        // Back button row
        let d_back = Rc::clone(dispatch);
        let back_btn = make_icon_text_button(
            mtm,
            "Back",
            "chevron.left",
            &self.bag,
            move || d_back(UiAction::BackToCatalogBrowse),
        );
        back_btn.setEnabled(!is_installing);
        top_stack.addArrangedSubview(&back_btn);

        // Main App Header Row
        let app_row = make_horizontal_stack(mtm, 14.0);

        let icon_view = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(48.0, 48.0)),
        );
        icon_view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        if let Some(img) = state
            .app_icon_path(&app.appid)
            .and_then(|p| load_image(p))
            .or_else(|| load_exe_icon(state.engine_paths.as_ref()))
        {
            icon_view.setImage(Some(&img));
        }
        set_fixed_size(&icon_view, 48.0, 48.0);
        app_row.addArrangedSubview(&icon_view);

        // Title + Rating column
        let meta_col = make_vertical_stack(mtm, 3.0);
        let app_title = make_label(mtm, &app.name, 20.0, weight_bold(), &color_label());
        meta_col.addArrangedSubview(&app_title);

        if !app.is_unknown_app {
            let rating = app.medal.as_ref().map_or(0, |m| m.rating);
            let rating_text = app
                .medal
                .as_ref()
                .map_or("Untested", |m| m.rating_label());
            let rating_row = make_horizontal_stack(mtm, 8.0);
            rating_row.addArrangedSubview(&make_star_rating_view(mtm, rating));
            rating_row.addArrangedSubview(&make_label(
                mtm,
                rating_text,
                12.0,
                weight_medium(),
                &color_label(),
            ));
            meta_col.addArrangedSubview(&rating_row);

            if let Some(ref medal) = app.medal {
                let tested_msg = medal.last_tested_message();
                if !tested_msg.is_empty() {
                    meta_col.addArrangedSubview(&make_label(
                        mtm,
                        &tested_msg,
                        11.0,
                        weight_regular(),
                        &color_secondary_label(),
                    ));
                }
            }
        }
        app_row.addArrangedSubview(&meta_col);
        app_row.addArrangedSubview(&make_h_spacer(mtm));

        // Right-side Action Buttons
        let actions_row = make_horizontal_stack(mtm, 8.0);

        let d_primary = Rc::clone(dispatch);
        let primary_title = if is_installing {
            "Cancel Installation"
        } else {
            "Install"
        };
        let primary_btn = make_push_button(mtm, primary_title, &self.bag, move || {
            if is_installing {
                d_primary(UiAction::CancelInstallation);
            } else {
                d_primary(UiAction::StartInstallation);
            }
        });
        if is_installing {
            primary_btn.setBezelColor(Some(&color_system_red()));
        } else {
            primary_btn.setKeyEquivalent(&ns_str("\r"));
            primary_btn.setBezelColor(Some(&color_control_accent()));
        }
        actions_row.addArrangedSubview(&primary_btn);

        // Options button (ellipsis.circle) opening NSMenu popup
        let options_btn = NSButton::initWithFrame(
            NSButton::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(30.0, 28.0)),
        );
        options_btn.setButtonType(NSButtonType::MomentaryPushIn);
        options_btn.setBezelStyle(NSBezelStyle::Push);
        options_btn.setTitle(&ns_str(""));
        if let Some(img) = sf_symbol("ellipsis.circle", 15.0, weight_medium()) {
            options_btn.setImage(Some(&img));
        }
        options_btn.setEnabled(!is_installing);
        options_btn.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_size(&options_btn, 34.0, 28.0);

        let d_menu = Rc::clone(dispatch);
        let app_dl_url = app
            .download_url64
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| app.download_url.clone().filter(|s| !s.trim().is_empty()));
        let app_steam_id = app.steam_id.clone().filter(|s| !s.trim().is_empty());
        let opt_btn_ref = options_btn.clone();
        let menu_bag_holder = Rc::new(RetainBag::new());

        self.bag.bind_button(&options_btn, move || {
            menu_bag_holder.clear();
            let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Install Options"));
            menu.setAutoenablesItems(false);

            // 1. Select an installer…
            let d1 = Rc::clone(&d_menu);
            let item_pick = make_menu_item(mtm, "Select an installer…", &menu_bag_holder, move || {
                if let Some(path) =
                    pick_open_file(mtm, "Select an Installer", INSTALLER_EXTENSIONS, false)
                {
                    d1(UiAction::SetInstallerSource(
                        InstallerSourceChoice::LocalFile(path),
                    ));
                }
            });
            menu.addItem(&item_pick);

            // 2. Let CrossOver download the installer
            if let Some(ref url) = app_dl_url {
                let d2 = Rc::clone(&d_menu);
                let url_owned = url.clone();
                let item_dl = make_menu_item(
                    mtm,
                    "Let CrossOver download the installer",
                    &menu_bag_holder,
                    move || {
                        d2(UiAction::SetInstallerSource(
                            InstallerSourceChoice::AutoDownload(url_owned.clone()),
                        ));
                    },
                );
                menu.addItem(&item_dl);
            }

            // 3. Install via Steam
            if let Some(ref steam_id) = app_steam_id {
                let d3 = Rc::clone(&d_menu);
                let sid_owned = steam_id.clone();
                let item_steam =
                    make_menu_item(mtm, "Install via Steam", &menu_bag_holder, move || {
                        d3(UiAction::SetInstallerSource(InstallerSourceChoice::Steam(
                            sid_owned.clone(),
                        )));
                    });
                menu.addItem(&item_steam);
            }

            menu.addItem(&NSMenuItem::separatorItem(mtm));

            // 4. Select a bottle…
            let d4 = Rc::clone(&d_menu);
            let item_bottle =
                make_menu_item(mtm, "Select a bottle…", &menu_bag_holder, move || {
                    d4(UiAction::ShowSelectBottleSheet);
                });
            menu.addItem(&item_bottle);

            // 5. Advanced options…
            let d5 = Rc::clone(&d_menu);
            let item_adv =
                make_menu_item(mtm, "Advanced options…", &menu_bag_holder, move || {
                    d5(UiAction::ShowInstallOptionsSheet);
                });
            menu.addItem(&item_adv);

            let bounds = opt_btn_ref.bounds();
            let loc = NSPoint::new(0.0, bounds.size.height + 4.0);
            menu.popUpMenuPositioningItem_atLocation_inView(None, loc, Some(&opt_btn_ref));
        });

        actions_row.addArrangedSubview(&options_btn);
        app_row.addArrangedSubview(&actions_row);

        top_stack.addArrangedSubview(&app_row);
        stretch_horizontal(&app_row, &top_stack);

        let top_sep = make_separator(mtm);

        // ---- Scrollable Detail Body (including Progress / Completion Banner) ----
        let doc_view = CxFlippedView::new(mtm);
        let body_stack = make_vertical_stack(mtm, 18.0);
        doc_view.addSubview(&body_stack);
        pin_edges(
            &body_stack,
            &doc_view,
            edge_insets(18.0, 24.0, 28.0, 24.0),
        );

        // Progress / Completion Banner
        if is_installing
            || state.install_state.install_finished_message.is_some()
            || state.install_state.install_failed_message.is_some()
        {
            let banner = build_progress_banner(mtm, state);
            body_stack.addArrangedSubview(&banner);
            stretch_horizontal(&banner, &body_stack);
        }

        // Package Description
        let desc_trimmed = app.description.trim();
        let info_url = app.c4p_info_url();
        let dl_page_url = app
            .download_page_url
            .clone()
            .filter(|s| !s.trim().is_empty());

        if !desc_trimmed.is_empty() || info_url.is_some() || dl_page_url.is_some() {
            let desc_section = make_vertical_stack(mtm, 8.0);
            desc_section.addArrangedSubview(&make_section_header(mtm, "Description"));

            if !desc_trimmed.is_empty() {
                let is_long = desc_trimmed.chars().count() > COLLAPSE_CHAR_LIMIT;
                let shown = if state.install_state.description_expanded || !is_long {
                    desc_trimmed.to_string()
                } else {
                    truncate_chars(desc_trimmed, COLLAPSE_CHAR_LIMIT)
                };
                let desc_lbl =
                    make_wrapping_label(mtm, &shown, 13.0, weight_regular(), &color_label());
                desc_section.addArrangedSubview(&desc_lbl);
                stretch_horizontal(&desc_lbl, &desc_section);

                let links_row = make_horizontal_stack(mtm, 14.0);
                if is_long {
                    let toggle_text = if state.install_state.description_expanded {
                        "less"
                    } else {
                        "more"
                    };
                    let d_exp = Rc::clone(dispatch);
                    let toggle_btn = make_link_button(mtm, toggle_text, None, &self.bag, move || {
                        d_exp(UiAction::ToggleInstallDescriptionExpanded);
                    });
                    links_row.addArrangedSubview(&toggle_btn);
                }

                if let Some(url) = info_url {
                    let d_info = Rc::clone(dispatch);
                    let info_btn =
                        make_link_button(mtm, "More info", Some("info.circle"), &self.bag, move || {
                            d_info(UiAction::OpenUrl(url.clone()));
                        });
                    links_row.addArrangedSubview(&info_btn);
                }

                if let Some(url) = dl_page_url {
                    let d_page = Rc::clone(dispatch);
                    let page_btn = make_link_button(
                        mtm,
                        "Download page",
                        Some("link.circle"),
                        &self.bag,
                        move || {
                            d_page(UiAction::OpenUrl(url.clone()));
                        },
                    );
                    links_row.addArrangedSubview(&page_btn);
                }

                if !links_row.arrangedSubviews().is_empty() {
                    desc_section.addArrangedSubview(&links_row);
                }
            } else {
                let links_row = make_horizontal_stack(mtm, 14.0);
                if let Some(url) = info_url {
                    let d_info = Rc::clone(dispatch);
                    let info_btn =
                        make_link_button(mtm, "More info", Some("info.circle"), &self.bag, move || {
                            d_info(UiAction::OpenUrl(url.clone()));
                        });
                    links_row.addArrangedSubview(&info_btn);
                }
                if let Some(url) = dl_page_url {
                    let d_page = Rc::clone(dispatch);
                    let page_btn = make_link_button(
                        mtm,
                        "Download page",
                        Some("link.circle"),
                        &self.bag,
                        move || {
                            d_page(UiAction::OpenUrl(url.clone()));
                        },
                    );
                    links_row.addArrangedSubview(&page_btn);
                }
                desc_section.addArrangedSubview(&links_row);
            }

            body_stack.addArrangedSubview(&desc_section);
            stretch_horizontal(&desc_section, &body_stack);
        }

        // Installation Notes
        let notes_trimmed = app.install_profile.install_notes.trim();
        if !notes_trimmed.is_empty() {
            let notes_section = make_vertical_stack(mtm, 6.0);
            notes_section.addArrangedSubview(&make_section_header(mtm, "Installation Notes"));

            let is_long = notes_trimmed.chars().count() > COLLAPSE_CHAR_LIMIT;
            let shown = if state.install_state.notes_expanded || !is_long {
                notes_trimmed.to_string()
            } else {
                truncate_chars(notes_trimmed, COLLAPSE_CHAR_LIMIT)
            };
            let notes_lbl = make_wrapping_label(
                mtm,
                &shown,
                12.5,
                weight_regular(),
                &color_secondary_label(),
            );
            notes_section.addArrangedSubview(&notes_lbl);
            stretch_horizontal(&notes_lbl, &notes_section);

            if is_long {
                let toggle_text = if state.install_state.notes_expanded {
                    "less"
                } else {
                    "more"
                };
                let d_notes = Rc::clone(dispatch);
                let toggle_btn = make_link_button(mtm, toggle_text, None, &self.bag, move || {
                    d_notes(UiAction::ToggleInstallNotesExpanded);
                });
                notes_section.addArrangedSubview(&toggle_btn);
            }

            body_stack.addArrangedSubview(&notes_section);
            stretch_horizontal(&notes_section, &body_stack);
        }

        // Details Checklist (InstallSummaryDetailView)
        let details_section = make_vertical_stack(mtm, 8.0);
        details_section.addArrangedSubview(&make_section_header(mtm, "Details"));

        let checklist_card = CxFlippedView::new(mtm);
        checklist_card.set_background_color(Some(color_control_background()));
        checklist_card.set_corner_radius(8.0);
        let checklist_stack = make_vertical_stack(mtm, 0.0);
        checklist_card.addSubview(&checklist_stack);
        pin_edges(
            &checklist_stack,
            &checklist_card,
            edge_insets(4.0, 14.0, 4.0, 14.0),
        );

        // 1. Installer row
        let (installer_ok, installer_detail) = match &state.install_state.installer_source {
            InstallerSourceChoice::AutoDownload(_) => {
                (true, "CrossOver will download the installer".to_string())
            }
            InstallerSourceChoice::Steam(steam_id) => {
                (true, format!("Install via Steam (App ID {})", steam_id))
            }
            InstallerSourceChoice::LocalFile(path) => {
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| path.display().to_string());
                (true, fname)
            }
            InstallerSourceChoice::Unselected => {
                (false, "Please choose an installer file".to_string())
            }
        };
        let d_edit_inst = Rc::clone(dispatch);
        let inst_row = build_detail_checklist_row(
            mtm,
            installer_ok,
            "Installer",
            &installer_detail,
            !is_installing,
            &self.bag,
            move || {
                if let Some(path) =
                    pick_open_file(mtm, "Select an Installer", INSTALLER_EXTENSIONS, false)
                {
                    d_edit_inst(UiAction::SetInstallerSource(
                        InstallerSourceChoice::LocalFile(path),
                    ));
                }
            },
        );
        checklist_stack.addArrangedSubview(&inst_row);
        stretch_horizontal(&inst_row, &checklist_stack);

        let c_sep1 = make_separator(mtm);
        checklist_stack.addArrangedSubview(&c_sep1);
        stretch_horizontal(&c_sep1, &checklist_stack);

        // 2. Bottle row
        let bottle_detail = match &state.install_state.target_bottle {
            Some(InstallTargetBottle::Existing(name)) => format!("Existing bottle '{}'", name),
            Some(InstallTargetBottle::New { name, template }) => {
                format!("New {} bottle '{}'", template.display_name(), name)
            }
            None => {
                let tmpl = app.preferred_template(state.prefs.enable_32bit_bottles);
                format!("New {} bottle '{}'", tmpl.display_name(), app.name)
            }
        };
        let d_edit_bottle = Rc::clone(dispatch);
        let bottle_row = build_detail_checklist_row(
            mtm,
            true,
            "Bottle",
            &bottle_detail,
            !is_installing,
            &self.bag,
            move || d_edit_bottle(UiAction::ShowSelectBottleSheet),
        );
        checklist_stack.addArrangedSubview(&bottle_row);
        stretch_horizontal(&bottle_row, &checklist_stack);

        // 3. Dependencies row (auto-resolved minus manual removals plus manual additions)
        let mut deps: Vec<String> = Vec::new();
        let mut seen_ids: Vec<String> = Vec::new();
        if let Some(ref cat) = state.catalog {
            for dep in cat.resolve_dependencies(&app.appid) {
                if !state.install_state.manual_removed_deps.contains(&dep.appid) {
                    seen_ids.push(dep.appid.clone());
                    deps.push(dep.name.clone());
                }
            }
            for added_id in &state.install_state.manual_added_deps {
                if !seen_ids.contains(added_id) {
                    seen_ids.push(added_id.clone());
                    let label = cat
                        .get_by_appid(added_id)
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| added_id.clone());
                    deps.push(label);
                }
            }
        }

        if !deps.is_empty() {
            let c_sep_dep = make_separator(mtm);
            checklist_stack.addArrangedSubview(&c_sep_dep);
            stretch_horizontal(&c_sep_dep, &checklist_stack);

            let d_edit_dep = Rc::clone(dispatch);
            let dep_row = build_detail_checklist_row(
                mtm,
                true,
                "Dependencies",
                &deps.join(", "),
                !is_installing,
                &self.bag,
                move || d_edit_dep(UiAction::ShowInstallOptionsSheet),
            );
            checklist_stack.addArrangedSubview(&dep_row);
            stretch_horizontal(&dep_row, &checklist_stack);
        }

        let c_sep_lang = make_separator(mtm);
        checklist_stack.addArrangedSubview(&c_sep_lang);
        stretch_horizontal(&c_sep_lang, &checklist_stack);

        // 4. Language row
        let d_edit_lang = Rc::clone(dispatch);
        let lang_row = build_detail_checklist_row(
            mtm,
            true,
            "Language",
            &state.install_state.language,
            !is_installing,
            &self.bag,
            move || d_edit_lang(UiAction::ShowInstallOptionsSheet),
        );
        checklist_stack.addArrangedSubview(&lang_row);
        stretch_horizontal(&lang_row, &checklist_stack);

        details_section.addArrangedSubview(&checklist_card);
        stretch_horizontal(&checklist_card, &details_section);

        body_stack.addArrangedSubview(&details_section);
        stretch_horizontal(&details_section, &body_stack);

        let scroll = make_scroll_view(mtm, &doc_view);

        container.addSubview(&top_bar);
        container.addSubview(&top_sep);
        container.addSubview(&scroll);

        let c_t_top = top_bar
            .topAnchor()
            .constraintEqualToAnchor(&container.topAnchor());
        let c_t_lead = top_bar
            .leadingAnchor()
            .constraintEqualToAnchor(&container.leadingAnchor());
        let c_t_trail = top_bar
            .trailingAnchor()
            .constraintEqualToAnchor(&container.trailingAnchor());

        let c_s_top = top_sep
            .topAnchor()
            .constraintEqualToAnchor(&top_bar.bottomAnchor());
        let c_s_lead = top_sep
            .leadingAnchor()
            .constraintEqualToAnchor(&container.leadingAnchor());
        let c_s_trail = top_sep
            .trailingAnchor()
            .constraintEqualToAnchor(&container.trailingAnchor());

        let c_sc_top = scroll
            .topAnchor()
            .constraintEqualToAnchor(&top_sep.bottomAnchor());
        let c_sc_lead = scroll
            .leadingAnchor()
            .constraintEqualToAnchor(&container.leadingAnchor());
        let c_sc_trail = scroll
            .trailingAnchor()
            .constraintEqualToAnchor(&container.trailingAnchor());
        let c_sc_bot = scroll
            .bottomAnchor()
            .constraintEqualToAnchor(&container.bottomAnchor());

        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            c_t_top, c_t_lead, c_t_trail, c_s_top, c_s_lead, c_s_trail, c_sc_top, c_sc_lead,
            c_sc_trail, c_sc_bot,
        ]));
    }

    fn clear_root(&self) {
        self.is_browse_mounted.set(false);
        *self.search_field.borrow_mut() = None;
        *self.browse_title.borrow_mut() = None;
        *self.results_stack.borrow_mut() = None;
        self.results_bag.clear();
        self.bag.clear();

        let subviews = self.root.subviews();
        for sv in subviews.iter() {
            sv.removeFromSuperview();
        }
    }
}

// ---------------------------------------------------------------------------
// Component Builders
// ---------------------------------------------------------------------------

fn browse_header_title(target_bottle_hint: Option<&str>) -> String {
    match target_bottle_hint {
        Some(bottle) if !bottle.trim().is_empty() => {
            format!("Install a Windows Application into {}", bottle)
        }
        _ => "Install a Windows Application".to_string(),
    }
}

fn build_package_cell(
    mtm: MainThreadMarker,
    app: &AppProfile,
    state: &AppState,
    dispatch: &ActionDispatcher,
) -> Retained<CxClickableView> {
    let cell = CxClickableView::new(mtm);
    cell.set_corner_radius(8.0);
    set_fixed_height(&cell, 78.0);

    let hstack = make_horizontal_stack(mtm, 14.0);
    hstack.setAlignment(NSLayoutAttribute::CenterY);

    // Left: 48x48 real app icon (falling back to Windows exe icon)
    let icon_iv = NSImageView::initWithFrame(
        NSImageView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(48.0, 48.0)),
    );
    icon_iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    if let Some(img) = state
        .app_icon_path(&app.appid)
        .and_then(|p| load_image(p))
        .or_else(|| load_exe_icon(state.engine_paths.as_ref()))
    {
        icon_iv.setImage(Some(&img));
    }
    set_fixed_size(&icon_iv, 48.0, 48.0);
    hstack.addArrangedSubview(&icon_iv);

    // Right: vertical stack (4pt spacing, leading-aligned) -> Name + (5 Stars + Rating Label)
    let text_col = make_vertical_stack(mtm, 4.0);
    text_col.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    text_col.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    let name_lbl = make_label(mtm, &app.name, 14.0, weight_semibold(), &color_label());
    name_lbl.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    text_col.addArrangedSubview(&name_lbl);
    stretch_horizontal(&name_lbl, &text_col);

    let rating_row = make_horizontal_stack(mtm, 8.0);
    rating_row.setAlignment(NSLayoutAttribute::CenterY);
    let rating = app.medal.as_ref().map_or(0, |m| m.rating);
    let rating_desc = app.medal.as_ref().map_or("Untested", |m| m.rating_label());
    rating_row.addArrangedSubview(&make_star_rating_view(mtm, rating));

    let rating_lbl = make_label(
        mtm,
        rating_desc,
        12.0,
        weight_regular(),
        &color_secondary_label(),
    );
    rating_lbl.setContentCompressionResistancePriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    rating_row.addArrangedSubview(&rating_lbl);
    text_col.addArrangedSubview(&rating_row);
    text_col.setContentHuggingPriority_forOrientation(
        100.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    rating_row
        .trailingAnchor()
        .constraintLessThanOrEqualToAnchor(&text_col.trailingAnchor())
        .setActive(true);

    hstack.addArrangedSubview(&text_col);
    text_col
        .trailingAnchor()
        .constraintEqualToAnchor(&hstack.trailingAnchor())
        .setActive(true);

    cell.addSubview(&hstack);
    pin_edges(&hstack, &cell, edge_insets(0.0, 8.0, 1.0, 8.0));

    // Bottom 1pt hairline divider pinned to bottom of the cell
    let hairline = CxFlippedView::new(mtm);
    hairline.set_background_color(Some(color_label().colorWithAlphaComponent(0.09)));
    set_fixed_height(&hairline, 1.0);
    cell.addSubview(&hairline);
    let c_sep_lead = hairline
        .leadingAnchor()
        .constraintEqualToAnchor(&cell.leadingAnchor());
    let c_sep_trail = hairline
        .trailingAnchor()
        .constraintEqualToAnchor(&cell.trailingAnchor());
    let c_sep_bot = hairline
        .bottomAnchor()
        .constraintEqualToAnchor(&cell.bottomAnchor());
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
        c_sep_lead,
        c_sep_trail,
        c_sep_bot,
    ]));

    let app_clone = app.clone();
    let d_click = Rc::clone(dispatch);
    cell.set_on_click(move || {
        d_click(UiAction::SelectCatalogApp(app_clone.clone()));
    });

    cell
}

fn build_progress_banner(mtm: MainThreadMarker, state: &AppState) -> Retained<CxFlippedView> {
    let card = CxFlippedView::new(mtm);
    card.set_corner_radius(8.0);

    let bg = if state.install_state.install_finished_message.is_some() {
        color_system_green().colorWithAlphaComponent(0.14)
    } else if state.install_state.install_failed_message.is_some() {
        color_system_red().colorWithAlphaComponent(0.14)
    } else {
        color_control_background()
    };
    card.set_background_color(Some(bg));

    let stack = make_vertical_stack(mtm, 8.0);
    card.addSubview(&stack);
    pin_edges(&stack, &card, edge_insets(12.0, 14.0, 12.0, 14.0));

    if let Some(ref msg) = state.install_state.install_finished_message {
        let row = make_horizontal_stack(mtm, 8.0);
        let iv = make_status_icon(mtm, "checkmark.circle.fill", &color_system_green());
        let lbl = make_wrapping_label(mtm, msg, 13.0, weight_semibold(), &color_label());
        row.addArrangedSubview(&iv);
        row.addArrangedSubview(&lbl);
        stack.addArrangedSubview(&row);
        stretch_horizontal(&row, &stack);
    } else if let Some(ref err) = state.install_state.install_failed_message {
        let row = make_horizontal_stack(mtm, 8.0);
        let iv = make_status_icon(mtm, "exclamationmark.triangle.fill", &color_system_red());
        let lbl = make_wrapping_label(mtm, err, 13.0, weight_semibold(), &color_system_red());
        row.addArrangedSubview(&iv);
        row.addArrangedSubview(&lbl);
        stack.addArrangedSubview(&row);
        stretch_horizontal(&row, &stack);
    }

    if state.install_state.is_installing {
        let step_text = if state.install_state.progress_step_text.is_empty() {
            "Installing…".to_string()
        } else {
            state.install_state.progress_step_text.clone()
        };
        let step_lbl = make_label(mtm, &step_text, 13.0, weight_semibold(), &color_label());
        stack.addArrangedSubview(&step_lbl);
        stretch_horizontal(&step_lbl, &stack);

        let bar = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 16.0)),
        );
        bar.setStyle(NSProgressIndicatorStyle::Bar);
        bar.setIndeterminate(false);
        bar.setMinValue(0.0);
        bar.setMaxValue(100.0);
        bar.setDoubleValue((state.install_state.progress_fraction * 100.0).clamp(0.0, 100.0));
        bar.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&bar, 16.0);
        stack.addArrangedSubview(&bar);
        stretch_horizontal(&bar, &stack);
    }

    // Show live scrollable monospaced log preview (last ~12 lines) during install or on failure
    let show_logs = !state.install_state.progress_logs.is_empty()
        && (state.install_state.is_installing
            || state.install_state.install_failed_message.is_some());
    if show_logs {
        let total = state.install_state.progress_logs.len();
        let start = total.saturating_sub(12);
        let preview_text = state.install_state.progress_logs[start..].join("\n");

        let log_scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 128.0)),
        );
        log_scroll.setBorderType(NSBorderType::BezelBorder);
        log_scroll.setHasVerticalScroller(true);
        log_scroll.setHasHorizontalScroller(false);
        log_scroll.setAutohidesScrollers(true);
        log_scroll.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&log_scroll, 128.0);

        let tv = NSTextView::initWithFrame(
            NSTextView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 128.0)),
        );
        tv.setEditable(false);
        tv.setSelectable(true);
        tv.setFont(Some(&font_mono(11.0)));
        tv.setString(&ns_str(&preview_text));
        tv.setVerticallyResizable(true);
        tv.setHorizontallyResizable(false);
        tv.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        unsafe {
            tv.scrollToEndOfDocument(None);
        }

        log_scroll.setDocumentView(Some(&tv));
        stack.addArrangedSubview(&log_scroll);
        stretch_horizontal(&log_scroll, &stack);
    }

    card
}

fn build_detail_checklist_row(
    mtm: MainThreadMarker,
    ok: bool,
    title: &str,
    detail: &str,
    editable: bool,
    bag: &RetainBag,
    on_edit: impl Fn() + 'static,
) -> Retained<NSView> {
    let wrap = CxFlippedView::new(mtm);
    let row = make_horizontal_stack(mtm, 10.0);

    let (sym, tint) = if ok {
        ("checkmark.circle", color_system_green())
    } else {
        ("exclamationmark.circle.fill", color_system_orange())
    };
    let icon = make_status_icon(mtm, sym, &tint);
    row.addArrangedSubview(&icon);

    let text_col = make_vertical_stack(mtm, 2.0);
    text_col.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    text_col.addArrangedSubview(&make_label(mtm, title, 13.0, weight_semibold(), &color_label()));
    let detail_color = if ok {
        color_secondary_label()
    } else {
        color_system_orange()
    };
    let detail_lbl = make_wrapping_label(mtm, detail, 12.0, weight_regular(), &detail_color);
    text_col.addArrangedSubview(&detail_lbl);
    stretch_horizontal(&detail_lbl, &text_col);
    row.addArrangedSubview(&text_col);

    let edit_btn = make_push_button(mtm, "Edit", bag, on_edit);
    edit_btn.setEnabled(editable);
    set_fixed_width(&edit_btn, 62.0);
    row.addArrangedSubview(&edit_btn);

    wrap.addSubview(&row);
    pin_edges(&row, &wrap, edge_insets(10.0, 0.0, 10.0, 0.0));
    Retained::into_super(wrap)
}

fn make_status_icon(mtm: MainThreadMarker, symbol: &str, tint: &NSColor) -> Retained<NSImageView> {
    let iv = NSImageView::initWithFrame(
        NSImageView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(18.0, 18.0)),
    );
    iv.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    if let Some(img) = sf_symbol(symbol, 16.0, weight_medium()) {
        iv.setImage(Some(&img));
    }
    iv.setContentTintColor(Some(tint));
    set_fixed_size(&iv, 18.0, 18.0);
    iv
}

fn make_link_button(
    mtm: MainThreadMarker,
    title: &str,
    symbol: Option<&str>,
    bag: &RetainBag,
    on_click: impl Fn() + 'static,
) -> Retained<NSButton> {
    let btn = NSButton::initWithFrame(
        NSButton::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 20.0)),
    );
    btn.setButtonType(NSButtonType::MomentaryPushIn);
    btn.setBezelStyle(NSBezelStyle::AccessoryBarAction);
    btn.setBordered(false);

    let font = font_system(12.0);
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

    if let Some(sym) = symbol {
        btn.setImagePosition(NSCellImagePosition::ImageLeading);
        btn.setImageHugsTitle(true);
        if let Some(img) = sf_symbol(sym, 12.0, weight_medium()) {
            btn.setImage(Some(&img));
        }
    }
    btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    bag.bind_button(&btn, on_click);
    btn
}

fn make_icon_text_button(
    mtm: MainThreadMarker,
    title: &str,
    symbol: &str,
    bag: &RetainBag,
    on_click: impl Fn() + 'static,
) -> Retained<NSButton> {
    let btn = NSButton::initWithFrame(
        NSButton::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(72.0, 24.0)),
    );
    btn.setButtonType(NSButtonType::MomentaryPushIn);
    btn.setBezelStyle(NSBezelStyle::AccessoryBarAction);
    btn.setBordered(false);
    btn.setTitle(&ns_str(title));
    btn.setFont(Some(&font_system(13.0)));
    btn.setImagePosition(NSCellImagePosition::ImageLeading);
    btn.setImageHugsTitle(true);
    btn.setContentTintColor(Some(&color_control_accent()));
    if let Some(img) = sf_symbol(symbol, 12.0, weight_semibold()) {
        btn.setImage(Some(&img));
    }
    btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    bag.bind_button(&btn, on_click);
    btn
}

fn make_menu_item(
    mtm: MainThreadMarker,
    title: &str,
    bag: &RetainBag,
    on_click: impl Fn() + 'static,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &ns_str(title),
            None,
            &ns_str(""),
        )
    };
    item.setEnabled(true);
    bag.bind_menu_item(&item, on_click);
    item
}

fn make_centered_message(mtm: MainThreadMarker, text: &str) -> Retained<NSStackView> {
    let stack = make_vertical_stack(mtm, 8.0);
    stack.setAlignment(NSLayoutAttribute::CenterX);
    stack.addArrangedSubview(&make_v_spacer(mtm, 36.0));
    stack.addArrangedSubview(&make_label(
        mtm,
        text,
        14.0,
        weight_medium(),
        &color_secondary_label(),
    ));
    stack
}

fn make_h_spacer(mtm: MainThreadMarker) -> Retained<NSView> {
    let v = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0)),
    );
    v.setTranslatesAutoresizingMaskIntoConstraints(false);
    v.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    v
}

fn make_v_spacer(mtm: MainThreadMarker, height: f64) -> Retained<NSView> {
    let v = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, height)),
    );
    set_fixed_height(&v, height);
    v
}

fn stretch_horizontal(child: &NSView, parent: &NSView) {
    let c1 = child
        .leadingAnchor()
        .constraintEqualToAnchor(&parent.leadingAnchor());
    let c2 = child
        .trailingAnchor()
        .constraintEqualToAnchor(&parent.trailingAnchor());
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[c1, c2]));
}

fn clear_stack_views(stack: &NSStackView) {
    let views = stack.arrangedSubviews();
    for v in views.iter() {
        stack.removeArrangedSubview(&v);
        v.removeFromSuperview();
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if let Some(pos) = out.rfind(' ') {
        if pos > max_chars / 2 {
            out.truncate(pos);
        }
    }
    out.push('…');
    out
}
