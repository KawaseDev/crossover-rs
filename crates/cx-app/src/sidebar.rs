use std::cell::Cell;
use std::rc::Rc;

use cx_core::{validate_bottle_name, BottleInfo, EnginePaths, GraphicsBackend, HostCapabilities};
use objc2::rc::Retained;
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSControlSize, NSControlStateValueOff, NSControlStateValueOn, NSImageScaling, NSImageView,
    NSLayoutConstraint, NSLayoutConstraintOrientation, NSLineBreakMode, NSMenu, NSMenuItem,
    NSProgressIndicator, NSProgressIndicatorStyle, NSScrollView, NSStackView, NSTextAlignment,
    NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
    NSVisualEffectView,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSPoint, NSRect, NSSize};

use crate::state::{ActionDispatcher, AppState, NavigationRoute, UiAction};
use crate::theme::{
    color_label, color_sidebar_selection, color_system_blue, color_system_green,
    color_system_orange, edge_insets, font_medium, font_system, load_named_asset,
    make_horizontal_stack, make_label, make_section_header, make_vertical_stack, ns_str, pin_edges,
    set_fixed_height, set_fixed_size, sf_symbol, sf_symbol_or_fallback, weight_bold, weight_medium,
    weight_regular,
};
use crate::widgets::{
    make_scroll_view, CxClickableView, CxFlippedView, CxTextFieldDelegate, RetainBag,
};

const SIDEBAR_WIDTH: f64 = 220.0;
const SIDEBAR_MIN_WIDTH: f64 = 200.0;
const LOGO_TOP_INSET: f64 = 36.0;
const LOGO_H_INSET: f64 = 14.0;
const LOGO_WIDTH: f64 = 192.0;
const LOGO_HEIGHT: f64 = 46.0;
const LOGO_TO_HOME_GAP: f64 = 20.0;

/// Native AppKit left sidebar matching real CrossOver 26.3:
/// vibrant `NSVisualEffectView` (`Sidebar` / `BehindWindow`), 220pt wide,
/// with the CrossOver wordmark banner, Home navigation, optional Bottles section
/// (hidden when empty), and pinned bottom Install row.
pub struct SidebarView {
    pub root: Retained<NSVisualEffectView>,
    list_container: Retained<NSStackView>,
    logo_image_view: Retained<NSImageView>,
    logo_fallback_label: Retained<NSTextField>,
    bottom_container: Retained<NSView>,
    _scroll_view: Retained<NSScrollView>,
    bag: RetainBag,
}

impl SidebarView {
    pub fn new(mtm: MainThreadMarker, engine_paths: Option<&EnginePaths>) -> Self {
        let root = NSVisualEffectView::initWithFrame(
            NSVisualEffectView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDEBAR_WIDTH, 640.0)),
        );
        root.setMaterial(NSVisualEffectMaterial::Sidebar);
        root.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        root.setState(NSVisualEffectState::FollowsWindowActiveState);
        root.setTranslatesAutoresizingMaskIntoConstraints(false);

        // Preferred width 220pt (DefaultHigh priority so parent split views can still resize),
        // with 200pt min width matching real CrossOver 26.3.
        let width_pref = root.widthAnchor().constraintEqualToConstant(SIDEBAR_WIDTH);
        width_pref.setPriority(750.0);
        let width_min = root
            .widthAnchor()
            .constraintGreaterThanOrEqualToConstant(SIDEBAR_MIN_WIDTH);
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            width_pref, width_min,
        ]));

        // -------------------------------------------------------------------
        // 1. Top Brand Wordmark Banner (36pt top inset, 192x46, 14pt H inset,
        //    20pt gap below logo before Home)
        // -------------------------------------------------------------------
        let header_height = LOGO_TOP_INSET + LOGO_HEIGHT + LOGO_TO_HOME_GAP;
        let header_container = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(SIDEBAR_WIDTH, header_height),
            ),
        );
        header_container.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&header_container, header_height);

        let logo_image_view = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(LOGO_WIDTH, LOGO_HEIGHT),
            ),
        );
        logo_image_view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        logo_image_view.setTranslatesAutoresizingMaskIntoConstraints(false);
        logo_image_view.setContentCompressionResistancePriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        logo_image_view.setContentHuggingPriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );

        let logo_fallback_label =
            make_label(mtm, "CROSSOVER", 18.0, weight_bold(), &color_label());
        logo_fallback_label.setAlignment(NSTextAlignment::Center);

        header_container.addSubview(&logo_image_view);
        header_container.addSubview(&logo_fallback_label);

        let logo_pref_width = logo_image_view
            .widthAnchor()
            .constraintEqualToConstant(LOGO_WIDTH);
        logo_pref_width.setPriority(250.0);

        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            logo_image_view
                .topAnchor()
                .constraintEqualToAnchor_constant(&header_container.topAnchor(), LOGO_TOP_INSET),
            logo_image_view
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&header_container.leadingAnchor(), LOGO_H_INSET),
            logo_image_view
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&header_container.trailingAnchor(), -LOGO_H_INSET),
            logo_image_view
                .heightAnchor()
                .constraintEqualToConstant(LOGO_HEIGHT),
            logo_pref_width,
            logo_fallback_label
                .centerYAnchor()
                .constraintEqualToAnchor(&logo_image_view.centerYAnchor()),
            logo_fallback_label
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&header_container.leadingAnchor(), LOGO_H_INSET),
            logo_fallback_label
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&header_container.trailingAnchor(), -LOGO_H_INSET),
        ]));

        update_brand_logo(&logo_image_view, &logo_fallback_label, engine_paths, false);

        // -------------------------------------------------------------------
        // 2. Scrollable List Area (Home + optional Bottles)
        // -------------------------------------------------------------------
        let doc_view = CxFlippedView::new(mtm);
        let list_container = make_vertical_stack(mtm, 3.0);
        doc_view.addSubview(&list_container);
        pin_edges(
            &list_container,
            &doc_view,
            edge_insets(0.0, 10.0, 12.0, 10.0),
        );
        let scroll_view = make_scroll_view(mtm, &doc_view);

        // -------------------------------------------------------------------
        // 3. Pinned Bottom Navigation (Install — no divider line above it)
        // -------------------------------------------------------------------
        let bottom_container = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDEBAR_WIDTH, 52.0)),
        );
        bottom_container.setTranslatesAutoresizingMaskIntoConstraints(false);

        root.addSubview(&header_container);
        root.addSubview(&scroll_view);
        root.addSubview(&bottom_container);

        let constraints = NSArray::from_retained_slice(&[
            // Header
            header_container
                .topAnchor()
                .constraintEqualToAnchor(&root.topAnchor()),
            header_container
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            header_container
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            // Scroll view
            scroll_view
                .topAnchor()
                .constraintEqualToAnchor(&header_container.bottomAnchor()),
            scroll_view
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            scroll_view
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            // Bottom container directly below scroll view (no divider)
            bottom_container
                .topAnchor()
                .constraintEqualToAnchor(&scroll_view.bottomAnchor()),
            bottom_container
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            bottom_container
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            bottom_container
                .bottomAnchor()
                .constraintEqualToAnchor(&root.bottomAnchor()),
        ]);
        NSLayoutConstraint::activateConstraints(&constraints);

        Self {
            root,
            list_container,
            logo_image_view,
            logo_fallback_label,
            bottom_container,
            _scroll_view: scroll_view,
            bag: RetainBag::new(),
        }
    }

    pub fn rebuild(&self, mtm: MainThreadMarker, state: &AppState, dispatch: &ActionDispatcher) {
        self.bag.clear();
        clear_stack(&self.list_container);
        clear_subviews(&self.bottom_container);

        // Update top CrossOver wordmark banner (switches to Preview banner when
        // the selected bottle has CrossOver Preview enabled).
        let active_preview = state
            .selected_bottle()
            .is_some_and(|b| b.settings.preview);
        update_brand_logo(
            &self.logo_image_view,
            &self.logo_fallback_label,
            state.engine_paths.as_ref(),
            active_preview,
        );

        // -------------------------------------------------------------------
        // 1. Top Navigation (`topMenuSourceView`): Home
        // -------------------------------------------------------------------
        let home_selected = state.route == NavigationRoute::Home;
        let dispatch_home = Rc::clone(dispatch);
        let home_row = build_nav_row(mtm, "Home", "house.fill", home_selected, move || {
            dispatch_home(UiAction::Navigate(NavigationRoute::Home));
        });
        add_full_width(&self.list_container, &home_row);

        // -------------------------------------------------------------------
        // 2. Bottles List (`bottleSourceView`) — completely hidden when empty
        // -------------------------------------------------------------------
        if !state.bottles.is_empty() {
            let private_bottles: Vec<&BottleInfo> =
                state.bottles.iter().filter(|b| !b.is_published).collect();
            let published_bottles: Vec<&BottleInfo> =
                state.bottles.iter().filter(|b| b.is_published).collect();

            if !private_bottles.is_empty() {
                let spacer_top = make_vertical_spacer(mtm, 14.0);
                self.list_container.addArrangedSubview(&spacer_top);

                let group_title = if published_bottles.is_empty() {
                    "BOTTLES"
                } else {
                    "PRIVATE BOTTLES"
                };

                let header_row = build_bottles_group_header(mtm, group_title);
                add_full_width(&self.list_container, &header_row);

                for bottle in &private_bottles {
                    let selected =
                        matches!(&state.route, NavigationRoute::Bottle(n) if n == &bottle.name);
                    let row = build_bottle_row(
                        mtm,
                        bottle,
                        selected,
                        &state.host,
                        &self.bag,
                        dispatch,
                    );
                    add_full_width(&self.list_container, &row);
                }
            }

            if !published_bottles.is_empty() {
                let pub_spacer = make_vertical_spacer(
                    mtm,
                    if private_bottles.is_empty() { 14.0 } else { 10.0 },
                );
                self.list_container.addArrangedSubview(&pub_spacer);

                let pub_header = build_bottles_group_header(mtm, "PUBLISHED BOTTLES");
                add_full_width(&self.list_container, &pub_header);

                for bottle in &published_bottles {
                    let selected =
                        matches!(&state.route, NavigationRoute::Bottle(n) if n == &bottle.name);
                    let row = build_bottle_row(
                        mtm,
                        bottle,
                        selected,
                        &state.host,
                        &self.bag,
                        dispatch,
                    );
                    add_full_width(&self.list_container, &row);
                }
            }
        }

        // -------------------------------------------------------------------
        // 3. Bottom Navigation (`bottomMenuSourceView`): Install
        // -------------------------------------------------------------------
        let install_selected = state.route == NavigationRoute::Install;
        let dispatch_install = Rc::clone(dispatch);
        let install_row = build_nav_row(
            mtm,
            "Install",
            "plus.app.fill",
            install_selected,
            move || {
                dispatch_install(UiAction::Navigate(NavigationRoute::Install));
            },
        );
        self.bottom_container.addSubview(&install_row);
        pin_edges(
            &install_row,
            &self.bottom_container,
            edge_insets(6.0, 10.0, 12.0, 10.0),
        );
    }
}

fn update_brand_logo(
    logo_view: &NSImageView,
    fallback_label: &NSTextField,
    engine_paths: Option<&EnginePaths>,
    preview: bool,
) {
    let primary_name = if preview {
        "welcomeCrossOverPreviewIcon"
    } else {
        "welcomeCrossOverIcon"
    };
    let img = load_named_asset(primary_name, engine_paths).or_else(|| {
        if preview {
            load_named_asset("welcomeCrossOverIcon", engine_paths)
        } else {
            None
        }
    });

    if let Some(image) = img {
        logo_view.setImage(Some(&image));
        logo_view.setHidden(false);
        fallback_label.setHidden(true);
    } else {
        logo_view.setImage(None);
        logo_view.setHidden(true);
        fallback_label.setHidden(false);
    }
}

// ---------------------------------------------------------------------------
// Row & Menu Builders
// ---------------------------------------------------------------------------

fn build_nav_row(
    mtm: MainThreadMarker,
    title: &str,
    symbol: &str,
    selected: bool,
    on_click: impl Fn() + 'static,
) -> Retained<CxClickableView> {
    let row = CxClickableView::new(mtm);
    row.set_corner_radius(6.0);
    row.set_selection_color(Some(color_sidebar_selection()));
    row.set_selected(selected);
    set_fixed_height(&row, 34.0);

    let stack = make_horizontal_stack(mtm, 9.0);

    let icon = NSImageView::initWithFrame(
        NSImageView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(22.0, 20.0)),
    );
    icon.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    if let Some(img) = sf_symbol(symbol, 17.0, weight_medium()) {
        icon.setImage(Some(&img));
    }
    icon.setContentTintColor(Some(&color_system_blue()));
    set_fixed_size(&icon, 22.0, 20.0);

    let label = make_label(mtm, title, 14.0, weight_medium(), &color_label());
    label.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    stack.addArrangedSubview(&icon);
    stack.addArrangedSubview(&label);

    row.addSubview(&stack);
    pin_edges(&stack, &row, edge_insets(0.0, 10.0, 0.0, 10.0));
    row.set_on_click(on_click);
    row
}

fn build_bottles_group_header(mtm: MainThreadMarker, title: &str) -> Retained<NSView> {
    let container = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(200.0, 22.0)),
    );
    container.setTranslatesAutoresizingMaskIntoConstraints(false);
    set_fixed_height(&container, 22.0);

    let label = make_section_header(mtm, title);
    container.addSubview(&label);
    pin_edges(&label, &container, edge_insets(3.0, 10.0, 2.0, 10.0));
    container
}

fn build_bottle_row(
    mtm: MainThreadMarker,
    bottle: &BottleInfo,
    selected: bool,
    host: &HostCapabilities,
    bag: &RetainBag,
    dispatch: &ActionDispatcher,
) -> Retained<CxClickableView> {
    let row = CxClickableView::new(mtm);
    row.set_corner_radius(6.0);
    row.set_selection_color(Some(color_sidebar_selection()));
    row.set_selected(selected);
    set_fixed_height(&row, 30.0);

    let stack = make_horizontal_stack(mtm, 8.0);

    // Blue cube/bottle icon matching real CrossOver 26.3
    let icon = NSImageView::initWithFrame(
        NSImageView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(18.0, 18.0)),
    );
    icon.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    if let Some(img) = sf_symbol_or_fallback("shippingbox.fill", "cube.fill", 14.0, weight_medium())
    {
        icon.setImage(Some(&img));
    }
    icon.setContentTintColor(Some(&color_system_blue()));
    set_fixed_size(&icon, 18.0, 18.0);
    if bottle.settings.is_default {
        icon.setToolTip(Some(&ns_str("Default Bottle")));
    }

    // Bottle name label (supports inline rename for non-published bottles)
    let name_field = make_label(
        mtm,
        &bottle.name,
        13.0,
        if selected {
            weight_medium()
        } else {
            weight_regular()
        },
        &color_label(),
    );
    name_field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    name_field.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    name_field.setContentHuggingPriority_forOrientation(
        100.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    // Inline rename state & delegate
    let is_editing = Rc::new(Cell::new(false));
    let start_inline_rename: Rc<dyn Fn()> = if !bottle.is_published {
        let name_field_end = name_field.clone();
        let old_name_end = bottle.name.clone();
        let dispatch_rename = Rc::clone(dispatch);
        let is_editing_end = Rc::clone(&is_editing);

        let delegate = CxTextFieldDelegate::on_end_editing(mtm, move |entered| {
            if !is_editing_end.get() {
                return;
            }
            is_editing_end.set(false);
            name_field_end.setEditable(false);
            name_field_end.setSelectable(false);
            name_field_end.setBezeled(false);
            name_field_end.setDrawsBackground(false);
            let font = if selected {
                font_medium(13.0)
            } else {
                font_system(13.0)
            };
            name_field_end.setFont(Some(&font));

            let trimmed = entered.trim().to_string();
            if trimmed != old_name_end && validate_bottle_name(&trimmed).is_ok() {
                dispatch_rename(UiAction::RenameBottle {
                    old_name: old_name_end.clone(),
                    new_name: trimmed,
                });
            } else {
                name_field_end.setStringValue(&ns_str(&old_name_end));
            }
        });
        delegate.attach_to_text_field(&name_field);
        bag.push(delegate);

        let name_field_begin = name_field.clone();
        let is_editing_begin = Rc::clone(&is_editing);
        Rc::new(move || {
            is_editing_begin.set(true);
            name_field_begin.setEditable(true);
            name_field_begin.setSelectable(true);
            name_field_begin.setBezeled(true);
            name_field_begin.setDrawsBackground(true);
            if let Some(window) = name_field_begin.window() {
                window.makeFirstResponder(Some(&name_field_begin));
            }
            unsafe {
                name_field_begin.selectText(None);
            }
        })
    } else {
        Rc::new(|| {})
    };

    stack.addArrangedSubview(&icon);
    stack.addArrangedSubview(&name_field);

    // Subtle green running indicator dot
    if bottle.is_running {
        let dot = CxFlippedView::new(mtm);
        dot.set_corner_radius(3.5);
        dot.set_background_color(Some(color_system_green()));
        set_fixed_size(&dot, 7.0, 7.0);
        dot.setToolTip(Some(&ns_str("Bottle is running")));
        stack.addArrangedSubview(&dot);
    }

    // Small indeterminate spinning progress indicator when busy
    if bottle.is_busy {
        let spinner = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(14.0, 14.0)),
        );
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Small);
        spinner.setIndeterminate(true);
        spinner.setDisplayedWhenStopped(false);
        unsafe {
            spinner.startAnimation(None);
        }
        set_fixed_size(&spinner, 14.0, 14.0);
        if !bottle.status.is_empty() {
            spinner.setToolTip(Some(&ns_str(&bottle.status)));
        }
        stack.addArrangedSubview(&spinner);
    }

    // Caution badge when bottle needs upgrade or is 32-bit
    if bottle.needs_upgrade || bottle.is_32bit {
        let warn = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(14.0, 14.0)),
        );
        warn.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        if let Some(img) = sf_symbol("exclamationmark.triangle.fill", 12.0, weight_medium()) {
            warn.setImage(Some(&img));
        }
        warn.setContentTintColor(Some(&color_system_orange()));
        set_fixed_size(&warn, 14.0, 14.0);
        let tip = match (bottle.needs_upgrade, bottle.is_32bit) {
            (true, true) => {
                "This 32-bit bottle needs an upgrade and will no longer be supported in CrossOver 27."
            }
            (true, false) => {
                "This bottle was created with an older version of CrossOver and needs to be upgraded."
            }
            (false, true) => "32-bit bottles will no longer be supported in CrossOver 27.",
            (false, false) => "",
        };
        warn.setToolTip(Some(&ns_str(tip)));
        stack.addArrangedSubview(&warn);
    }

    row.addSubview(&stack);
    pin_edges(&stack, &row, edge_insets(0.0, 10.0, 0.0, 8.0));

    // Row tooltip
    let row_tip = if !bottle.status.is_empty() {
        format!(
            "{} — {} ({})",
            bottle.name,
            bottle.windows_version_display_name(),
            bottle.status
        )
    } else if bottle.is_running {
        format!(
            "{} — {} (Running)",
            bottle.name,
            bottle.windows_version_display_name()
        )
    } else {
        format!(
            "{} — {}",
            bottle.name,
            bottle.windows_version_display_name()
        )
    };
    row.setToolTip(Some(&ns_str(&row_tip)));

    // Single click navigates to bottle (skip redundant navigate if already selected
    // so double-clicking an active bottle can reliably trigger inline rename).
    let bottle_name_click = bottle.name.clone();
    let dispatch_click = Rc::clone(dispatch);
    row.set_on_click(move || {
        if !selected {
            dispatch_click(UiAction::Navigate(NavigationRoute::Bottle(
                bottle_name_click.clone(),
            )));
        }
    });

    // Double click triggers inline rename for private bottles
    if !bottle.is_published {
        let begin_rename = Rc::clone(&start_inline_rename);
        row.set_on_double_click(move || {
            begin_rename();
        });
    }

    // Right-click contextual menu mirroring CrossOver's `Bottle` menu
    let bottle_snapshot = bottle.clone();
    let host_snapshot = host.clone();
    let dispatch_menu = Rc::clone(dispatch);
    let begin_rename_menu = Rc::clone(&start_inline_rename);
    row.set_context_menu_builder(move |mtm, menu_bag| {
        Some(build_bottle_context_menu(
            mtm,
            &bottle_snapshot,
            &host_snapshot,
            menu_bag,
            &dispatch_menu,
            &begin_rename_menu,
        ))
    });

    row
}

fn build_bottle_context_menu(
    mtm: MainThreadMarker,
    bottle: &BottleInfo,
    host: &HostCapabilities,
    menu_bag: &RetainBag,
    dispatch: &ActionDispatcher,
    on_rename: &Rc<dyn Fn()>,
) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str(&bottle.name));
    menu.setAutoenablesItems(false);

    let name = bottle.name.clone();
    let is_published = bottle.is_published;

    // Duplicate '<Name>'…
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            &format!("Duplicate '{}'…", name),
            true,
            false,
            menu_bag,
            move || d(UiAction::ShowDuplicateBottleSheet(n.clone())),
        ));
    }

    // Rename '<Name>'…
    {
        let rename_cb = Rc::clone(on_rename);
        menu.addItem(&make_menu_item(
            mtm,
            &format!("Rename '{}'…", name),
            !is_published,
            false,
            menu_bag,
            move || rename_cb(),
        ));
    }

    // Delete '<Name>'…
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            &format!("Delete '{}'…", name),
            !is_published,
            false,
            menu_bag,
            move || d(UiAction::DeleteBottle(n.clone())),
        ));
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Open C: Drive
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            "Open C: Drive",
            true,
            false,
            menu_bag,
            move || d(UiAction::OpenCDrive(n.clone())),
        ));
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Export '<Name>' to Archive…
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            &format!("Export '{}' to Archive…", name),
            true,
            false,
            menu_bag,
            move || d(UiAction::ExportBottleArchive(n.clone())),
        ));
    }

    // Publish Bottle… (private bottles only)
    if !is_published {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            "Publish Bottle…",
            true,
            false,
            menu_bag,
            move || d(UiAction::ShowPublishBottleSheet(n.clone())),
        ));
    }

    // Sync File Associations
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            "Sync File Associations",
            true,
            false,
            menu_bag,
            move || d(UiAction::SyncBottleAssociations(n.clone())),
        ));
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Settings submenu
    let settings_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str("Settings"));
    settings_menu.setAutoenablesItems(false);
    let s = &bottle.settings;

    // Default Bottle
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        settings_menu.addItem(&make_menu_item(
            mtm,
            "Default Bottle",
            !is_published,
            s.is_default,
            menu_bag,
            move || d(UiAction::SetDefaultBottle(n.clone())),
        ));
    }

    // High Resolution Mode
    {
        let n = name.clone();
        let next = !s.high_resolution;
        let d = Rc::clone(dispatch);
        settings_menu.addItem(&make_menu_item(
            mtm,
            "High Resolution Mode",
            !is_published,
            s.high_resolution,
            menu_bag,
            move || d(UiAction::SetHighResolution(n.clone(), next)),
        ));
    }

    settings_menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Graphics backends
    let backends: [(&str, GraphicsBackend, bool); 5] = [
        ("Automatic", GraphicsBackend::Auto, true),
        (
            "D3DMetal",
            GraphicsBackend::D3DMetal,
            host.supports_d3dmetal(),
        ),
        ("DXMT", GraphicsBackend::Dxmt, host.supports_dxmt()),
        ("DXVK", GraphicsBackend::Dxvk, true),
        ("Wine", GraphicsBackend::Wine, true),
    ];
    for (title, backend, supported) in backends {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        settings_menu.addItem(&make_menu_item(
            mtm,
            title,
            !is_published && supported,
            s.graphics == backend,
            menu_bag,
            move || d(UiAction::SetGraphicsBackend(n.clone(), backend)),
        ));
    }

    settings_menu.addItem(&NSMenuItem::separatorItem(mtm));

    // DLSS
    {
        let n = name.clone();
        let next = !s.dlss;
        let d = Rc::clone(dispatch);
        settings_menu.addItem(&make_menu_item(
            mtm,
            "DLSS",
            !is_published,
            s.dlss,
            menu_bag,
            move || d(UiAction::SetDlss(n.clone(), next)),
        ));
    }

    // MSync
    {
        let n = name.clone();
        let next = !s.msync;
        let d = Rc::clone(dispatch);
        settings_menu.addItem(&make_menu_item(
            mtm,
            "MSync",
            !is_published,
            s.msync,
            menu_bag,
            move || d(UiAction::SetMsync(n.clone(), next)),
        ));
    }

    // CrossOver Preview
    {
        let n = name.clone();
        let next = !s.preview;
        let d = Rc::clone(dispatch);
        settings_menu.addItem(&make_menu_item(
            mtm,
            "CrossOver Preview",
            !is_published,
            s.preview,
            menu_bag,
            move || d(UiAction::SetPreview(n.clone(), next)),
        ));
    }

    let settings_holder = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &ns_str("Settings"),
            None,
            &ns_str(""),
        )
    };
    settings_holder.setSubmenu(Some(&settings_menu));
    menu.addItem(&settings_holder);

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Install Software into '<Name>'…
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            &format!("Install Software into '{}'…", name),
            !is_published,
            false,
            menu_bag,
            move || d(UiAction::InstallIntoBottle(n.clone())),
        ));
    }

    // Run Command…
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            "Run Command…",
            true,
            false,
            menu_bag,
            move || {
                d(UiAction::ShowRunCommand {
                    bottle: Some(n.clone()),
                    launcher: None,
                })
            },
        ));
    }

    // Open Shell
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            "Open Shell",
            true,
            false,
            menu_bag,
            move || d(UiAction::OpenShell(n.clone())),
        ));
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Quit '<Name>'
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            &format!("Quit '{}'", name),
            true,
            false,
            menu_bag,
            move || d(UiAction::QuitBottle(n.clone())),
        ));
    }

    // Force Quit '<Name>'
    {
        let n = name.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_menu_item(
            mtm,
            &format!("Force Quit '{}'", name),
            true,
            false,
            menu_bag,
            move || d(UiAction::ForceQuitBottle(n.clone())),
        ));
    }

    menu
}

fn make_menu_item(
    mtm: MainThreadMarker,
    title: &str,
    enabled: bool,
    checked: bool,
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
    item.setEnabled(enabled);
    item.setState(if checked {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    bag.bind_menu_item(&item, on_click);
    item
}

// ---------------------------------------------------------------------------
// Layout & Utility Helpers
// ---------------------------------------------------------------------------

fn clear_stack(stack: &NSStackView) {
    let views = stack.arrangedSubviews();
    for view in views {
        stack.removeArrangedSubview(&view);
        view.removeFromSuperview();
    }
}

fn clear_subviews(view: &NSView) {
    let children = view.subviews();
    for child in children {
        child.removeFromSuperview();
    }
}

fn add_full_width(stack: &NSStackView, view: &NSView) {
    stack.addArrangedSubview(view);
    let c_lead = view.leadingAnchor().constraintEqualToAnchor(&stack.leadingAnchor());
    let c_trail = view
        .trailingAnchor()
        .constraintEqualToAnchor(&stack.trailingAnchor());
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[c_lead, c_trail]));
}

fn make_vertical_spacer(mtm: MainThreadMarker, height: f64) -> Retained<NSView> {
    let spacer = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, height)),
    );
    spacer.setTranslatesAutoresizingMaskIntoConstraints(false);
    set_fixed_height(&spacer, height);
    spacer
}
