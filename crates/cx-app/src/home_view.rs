use std::cell::RefCell;
use std::rc::Rc;

use cx_core::{EnginePaths, LauncherEntry};
use objc2::rc::Retained;
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSImageScaling, NSImageView, NSLayoutAttribute,
    NSLayoutConstraint, NSLayoutConstraintOrientation, NSLineBreakMode, NSMenu, NSMenuItem,
    NSScrollView, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSPoint, NSRect, NSSize};

use crate::state::{ActionDispatcher, AppState, UiAction};
use crate::theme::{
    color_label, color_secondary_label, color_system_orange, edge_insets, load_exe_icon,
    load_image, make_horizontal_stack, make_label, make_separator, make_vertical_stack,
    make_wrapping_label, ns_str, pin_edges, set_fixed_height, set_fixed_size, sf_symbol,
    weight_medium, weight_regular, weight_semibold,
};
use crate::widgets::{make_scroll_view, CxClickableView, CxDragView, CxFlippedView, RetainBag};

const HEADER_HEIGHT: f64 = 72.0;
const TILE_WIDTH: f64 = 120.0;
const TILE_HEIGHT: f64 = 124.0;
const TILE_SPACING: f64 = 12.0;
const GRID_H_PADDING: f64 = 32.0;

/// Native AppKit Home view matching real CrossOver 26.3's `LauncherIconView.nib` +
/// `IconCollectionView.nib` + `IconViewItem.nib`:
/// clean 72pt header ("Home" + 1pt bottom separator), conditional 32-bit deprecation banner,
/// scrollable launcher tile grid, and muted centered empty caption.
pub struct HomeView {
    pub root: Retained<NSView>,
    drag_view: Retained<CxDragView>,
    banner_container: Retained<NSView>,
    banner_zero_height: Retained<NSLayoutConstraint>,
    grid_container: Retained<CxFlippedView>,
    scroll_view: Retained<NSScrollView>,
    empty_label: Retained<NSTextField>,
}

impl HomeView {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let drag_view = CxDragView::with_frame(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(720.0, 640.0)),
        );
        let root: Retained<NSView> = Retained::into_super(drag_view.clone());

        // 72pt header bar with only "Home" (26pt semibold, 32pt left & 32pt top inset)
        // and a thin 1pt bottom separator line.
        let header_bar = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(720.0, HEADER_HEIGHT)),
        );
        header_bar.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&header_bar, HEADER_HEIGHT);

        let title = make_label(mtm, "Home", 26.0, weight_semibold(), &color_label());
        let sep = make_separator(mtm);

        header_bar.addSubview(&title);
        header_bar.addSubview(&sep);

        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            title
                .topAnchor()
                .constraintEqualToAnchor_constant(&header_bar.topAnchor(), 32.0),
            title
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&header_bar.leadingAnchor(), 32.0),
            title
                .trailingAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&header_bar.trailingAnchor(), -32.0),
            sep.leadingAnchor()
                .constraintEqualToAnchor(&header_bar.leadingAnchor()),
            sep.trailingAnchor()
                .constraintEqualToAnchor(&header_bar.trailingAnchor()),
            sep.bottomAnchor()
                .constraintEqualToAnchor(&header_bar.bottomAnchor()),
        ]));

        let banner_container = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(720.0, 0.0)),
        );
        banner_container.setTranslatesAutoresizingMaskIntoConstraints(false);
        let banner_zero_height = banner_container.heightAnchor().constraintEqualToConstant(0.0);
        banner_zero_height.setActive(true);

        let grid_container = CxFlippedView::new(mtm);
        let scroll_view = make_scroll_view(mtm, &grid_container);

        // Clean centered muted empty-state caption matching real CrossOver 26.3
        let empty_label = make_label(
            mtm,
            "No applications installed.",
            14.0,
            weight_regular(),
            &color_secondary_label(),
        );
        empty_label.setAlignment(NSTextAlignment::Center);
        empty_label.setHidden(true);

        root.addSubview(&header_bar);
        root.addSubview(&banner_container);
        root.addSubview(&scroll_view);
        root.addSubview(&empty_label);

        let constraints = NSArray::from_retained_slice(&[
            header_bar
                .topAnchor()
                .constraintEqualToAnchor(&root.topAnchor()),
            header_bar
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            header_bar
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            banner_container
                .topAnchor()
                .constraintEqualToAnchor(&header_bar.bottomAnchor()),
            banner_container
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            banner_container
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            scroll_view
                .topAnchor()
                .constraintEqualToAnchor(&banner_container.bottomAnchor()),
            scroll_view
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            scroll_view
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            scroll_view
                .bottomAnchor()
                .constraintEqualToAnchor(&root.bottomAnchor()),
            empty_label
                .centerXAnchor()
                .constraintEqualToAnchor(&scroll_view.centerXAnchor()),
            empty_label
                .centerYAnchor()
                .constraintEqualToAnchor(&scroll_view.centerYAnchor()),
            empty_label
                .leadingAnchor()
                .constraintGreaterThanOrEqualToAnchor_constant(&root.leadingAnchor(), 32.0),
            empty_label
                .trailingAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&root.trailingAnchor(), -32.0),
        ]);
        NSLayoutConstraint::activateConstraints(&constraints);

        Self {
            root,
            drag_view,
            banner_container,
            banner_zero_height,
            grid_container,
            scroll_view,
            empty_label,
        }
    }

    pub fn rebuild(&self, mtm: MainThreadMarker, state: &AppState, dispatch: &ActionDispatcher) {
        let d_drop = Rc::clone(dispatch);
        self.drag_view.set_on_drop(move |paths| {
            d_drop(UiAction::DropFiles {
                paths,
                target_bottle: None,
            });
        });

        clear_subviews(&self.banner_container);
        clear_subviews(&self.grid_container);

        self.build_banner(mtm, state);

        let launchers = state.all_home_launchers();
        if launchers.is_empty() {
            self.scroll_view.setHidden(true);
            self.empty_label.setHidden(false);
        } else {
            self.empty_label.setHidden(true);
            self.scroll_view.setHidden(false);
            self.build_launcher_grid(mtm, &launchers, state.engine_paths.as_ref(), dispatch);
        }
    }

    fn build_banner(&self, mtm: MainThreadMarker, state: &AppState) {
        if !state.has_32bit_bottle() {
            self.banner_container.setHidden(true);
            self.banner_zero_height.setActive(true);
            return;
        }

        self.banner_zero_height.setActive(false);
        self.banner_container.setHidden(false);

        let pill = CxFlippedView::new(mtm);
        pill.set_corner_radius(8.0);
        pill.set_background_color(Some(color_system_orange().colorWithAlphaComponent(0.14)));

        let row = make_horizontal_stack(mtm, 10.0);

        let icon = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(18.0, 18.0)),
        );
        icon.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        if let Some(img) = sf_symbol("exclamationmark.circle.fill", 16.0, weight_medium()) {
            icon.setImage(Some(&img));
        }
        icon.setContentTintColor(Some(&color_system_orange()));
        set_fixed_size(&icon, 18.0, 18.0);

        let text = make_wrapping_label(
            mtm,
            "You have one or more 32-bit bottles. These will no longer be supported in CrossOver 27.",
            12.5,
            weight_medium(),
            &color_label(),
        );
        text.setContentCompressionResistancePriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );

        row.addArrangedSubview(&icon);
        row.addArrangedSubview(&text);

        pill.addSubview(&row);
        pin_edges(&row, &pill, edge_insets(10.0, 14.0, 10.0, 14.0));

        self.banner_container.addSubview(&pill);
        pin_edges(
            &pill,
            &self.banner_container,
            edge_insets(14.0, 32.0, 2.0, 32.0),
        );
    }

    fn build_launcher_grid(
        &self,
        mtm: MainThreadMarker,
        launchers: &[LauncherEntry],
        engine_paths: Option<&EnginePaths>,
        dispatch: &ActionDispatcher,
    ) {
        let viewport_width = self
            .scroll_view
            .contentView()
            .bounds()
            .size
            .width
            .max(self.root.bounds().size.width);
        let columns = if viewport_width > 240.0 {
            let avail = (viewport_width - GRID_H_PADDING * 2.0).max(TILE_WIDTH);
            let fit = ((avail + TILE_SPACING) / (TILE_WIDTH + TILE_SPACING)).floor() as usize;
            fit.clamp(4, 6)
        } else {
            5
        };

        let grid_stack = make_vertical_stack(mtm, TILE_SPACING);
        let all_tiles: Rc<RefCell<Vec<Retained<CxClickableView>>>> =
            Rc::new(RefCell::new(Vec::with_capacity(launchers.len())));

        for chunk in launchers.chunks(columns) {
            let row_stack = make_horizontal_stack(mtm, TILE_SPACING);
            row_stack.setAlignment(NSLayoutAttribute::Top);

            for entry in chunk {
                let tile = build_launcher_tile(
                    mtm,
                    entry,
                    engine_paths,
                    Rc::clone(&all_tiles),
                    dispatch,
                );
                all_tiles.borrow_mut().push(tile.clone());
                row_stack.addArrangedSubview(&tile);
            }

            grid_stack.addArrangedSubview(&row_stack);
        }

        self.grid_container.addSubview(&grid_stack);
        let grid_constraints = NSArray::from_retained_slice(&[
            grid_stack
                .topAnchor()
                .constraintEqualToAnchor_constant(&self.grid_container.topAnchor(), 20.0),
            grid_stack.leadingAnchor().constraintEqualToAnchor_constant(
                &self.grid_container.leadingAnchor(),
                GRID_H_PADDING,
            ),
            grid_stack
                .bottomAnchor()
                .constraintEqualToAnchor_constant(&self.grid_container.bottomAnchor(), -24.0),
        ]);
        NSLayoutConstraint::activateConstraints(&grid_constraints);
    }
}

// ---------------------------------------------------------------------------
// Subcomponent Builders
// ---------------------------------------------------------------------------

fn build_launcher_tile(
    mtm: MainThreadMarker,
    entry: &LauncherEntry,
    engine_paths: Option<&EnginePaths>,
    all_tiles: Rc<RefCell<Vec<Retained<CxClickableView>>>>,
    dispatch: &ActionDispatcher,
) -> Retained<CxClickableView> {
    let tile = CxClickableView::new(mtm);
    tile.set_corner_radius(10.0);
    set_fixed_size(&tile, TILE_WIDTH, TILE_HEIGHT);

    let content = make_vertical_stack(mtm, 5.0);
    content.setAlignment(NSLayoutAttribute::CenterX);

    // 56×56 app icon: entry icon_path -> exeIcon.icns -> `app.dashed` SF Symbol
    let icon_view = NSImageView::initWithFrame(
        NSImageView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(56.0, 56.0)),
    );
    icon_view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    set_fixed_size(&icon_view, 56.0, 56.0);

    let resolved_icon = entry
        .icon_path
        .as_deref()
        .and_then(load_image)
        .or_else(|| load_exe_icon(engine_paths));

    if let Some(img) = resolved_icon {
        icon_view.setImage(Some(&img));
    } else if let Some(sym) = sf_symbol("app.dashed", 36.0, weight_regular()) {
        icon_view.setImage(Some(&sym));
        icon_view.setContentTintColor(Some(&color_secondary_label()));
    }

    // Primary label: entry.name (centered, 12pt medium, max 2 lines)
    let name_label = make_label(mtm, &entry.name, 12.0, weight_medium(), &color_label());
    name_label.setAlignment(NSTextAlignment::Center);
    name_label.setUsesSingleLineMode(false);
    name_label.setMaximumNumberOfLines(2);
    name_label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);

    // Secondary subtitle: entry.bottle_name (centered, 10.5pt secondaryLabelColor)
    let bottle_label = make_label(
        mtm,
        &entry.bottle_name,
        10.5,
        weight_regular(),
        &color_secondary_label(),
    );
    bottle_label.setAlignment(NSTextAlignment::Center);
    bottle_label.setMaximumNumberOfLines(1);
    bottle_label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);

    content.addArrangedSubview(&icon_view);
    content.addArrangedSubview(&name_label);
    content.addArrangedSubview(&bottle_label);

    let c_name_lead = name_label
        .leadingAnchor()
        .constraintEqualToAnchor(&content.leadingAnchor());
    let c_name_trail = name_label
        .trailingAnchor()
        .constraintEqualToAnchor(&content.trailingAnchor());
    let c_sub_lead = bottle_label
        .leadingAnchor()
        .constraintEqualToAnchor(&content.leadingAnchor());
    let c_sub_trail = bottle_label
        .trailingAnchor()
        .constraintEqualToAnchor(&content.trailingAnchor());
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
        c_name_lead,
        c_name_trail,
        c_sub_lead,
        c_sub_trail,
    ]));

    tile.addSubview(&content);
    pin_edges(&content, &tile, edge_insets(10.0, 6.0, 8.0, 6.0));

    let tip = if entry.description.trim().is_empty() {
        format!("{} — {}", entry.name, entry.bottle_name)
    } else {
        format!(
            "{} ({})\n{}",
            entry.name, entry.bottle_name, entry.description
        )
    };
    tile.setToolTip(Some(&ns_str(&tip)));

    // Single-click selects this tile within the Home grid
    let tile_ref = tile.clone();
    tile.set_on_click(move || {
        for other in all_tiles.borrow().iter() {
            other.set_selected(std::ptr::eq(
                Retained::as_ptr(other),
                Retained::as_ptr(&tile_ref),
            ));
        }
    });

    // Double-click launches the application
    let launch_bottle = entry.bottle_name.clone();
    let launch_entry = entry.clone();
    let dispatch_launch = Rc::clone(dispatch);
    tile.set_on_double_click(move || {
        dispatch_launch(UiAction::LaunchEntry {
            bottle: launch_bottle.clone(),
            entry: launch_entry.clone(),
        });
    });

    // Right-click contextual menu: Open, Run with Options…, Hide from 'Home'
    let menu_entry = entry.clone();
    let dispatch_menu = Rc::clone(dispatch);
    tile.set_context_menu_builder(move |mtm, menu_bag| {
        Some(build_launcher_context_menu(
            mtm,
            &menu_entry,
            menu_bag,
            &dispatch_menu,
        ))
    });

    tile
}

fn build_launcher_context_menu(
    mtm: MainThreadMarker,
    entry: &LauncherEntry,
    menu_bag: &RetainBag,
    dispatch: &ActionDispatcher,
) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str(&entry.name));
    menu.setAutoenablesItems(false);

    // Open
    {
        let b = entry.bottle_name.clone();
        let e = entry.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_context_menu_item(mtm, "Open", menu_bag, move || {
            d(UiAction::LaunchEntry {
                bottle: b.clone(),
                entry: e.clone(),
            });
        }));
    }

    // Run with Options…
    {
        let b = entry.bottle_name.clone();
        let e = entry.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_context_menu_item(
            mtm,
            "Run with Options…",
            menu_bag,
            move || {
                d(UiAction::ShowRunCommand {
                    bottle: Some(b.clone()),
                    launcher: Some(e.clone()),
                });
            },
        ));
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Per-app macOS .app launcher & Dock toggles (live state from disk / com.apple.dock)
    {
        let prefs = cx_core::AppPreferences::load();
        let engine_opt = cx_engine::WineEngine::discover(&prefs);
        let has_entry = engine_opt
            .as_ref()
            .map(|eng| eng.has_app_launcher(&entry.bottle_name, &entry.name))
            .unwrap_or(false);
        let in_dock = engine_opt
            .as_ref()
            .map(|eng| {
                let p = eng.launcher_bundle_path(&entry.bottle_name, &entry.name);
                cx_engine::WineEngine::is_app_in_dock(&p)
            })
            .unwrap_or(false);

        let b = entry.bottle_name.clone();
        let e = entry.clone();
        let d = Rc::clone(dispatch);
        let next = !has_entry;
        let app_entry_item = make_context_menu_item(
            mtm,
            "App Entry (Spotlight / Applications)",
            menu_bag,
            move || {
                d(UiAction::ToggleAppLauncher {
                    bottle: b.clone(),
                    entry: e.clone(),
                    enabled: next,
                });
            },
        );
        app_entry_item.setState(if has_entry {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        menu.addItem(&app_entry_item);

        let b2 = entry.bottle_name.clone();
        let e2 = entry.clone();
        let d2 = Rc::clone(dispatch);
        let next_dock = !in_dock;
        let dock_item = make_context_menu_item(mtm, "Keep in Dock", menu_bag, move || {
            d2(UiAction::ToggleAppInDock {
                bottle: b2.clone(),
                entry: e2.clone(),
                enabled: next_dock,
            });
        });
        dock_item.setState(if in_dock {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        menu.addItem(&dock_item);

        if has_entry {
            let b3 = entry.bottle_name.clone();
            let e3 = entry.clone();
            let d3 = Rc::clone(dispatch);
            menu.addItem(&make_context_menu_item(
                mtm,
                "Show App Entry in Finder",
                menu_bag,
                move || {
                    d3(UiAction::RevealAppLauncher {
                        bottle: b3.clone(),
                        entry: e3.clone(),
                    });
                },
            ));
        }
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Hide from 'Home'
    {
        let id = entry.id.clone();
        let d = Rc::clone(dispatch);
        menu.addItem(&make_context_menu_item(
            mtm,
            "Hide from 'Home'",
            menu_bag,
            move || {
                d(UiAction::ToggleLauncherHidden(id.clone()));
            },
        ));
    }

    menu
}

fn make_context_menu_item(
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

fn clear_subviews(view: &NSView) {
    let children = view.subviews();
    for child in children {
        child.removeFromSuperview();
    }
}
