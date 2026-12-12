use std::cell::RefCell;

use cx_core::{BottleInfo, GraphicsBackend, InstalledSoftware, LauncherEntry, VulkanBackend};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSBezelStyle, NSButton, NSButtonType,
    NSCellImagePosition, NSControlSize, NSControlStateValueOff, NSControlStateValueOn, NSEvent,
    NSImageScaling, NSImageView, NSLayoutAttribute, NSLayoutConstraint,
    NSLayoutConstraintOrientation, NSLineBreakMode, NSMenu, NSMenuItem, NSPopUpButton, NSStackView,
    NSSwitch, NSTextAlignment, NSTextField, NSTextFieldBezelStyle, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSDictionary, NSObjectProtocol, NSPoint, NSRect,
    NSSize,
};

use crate::state::{ActionDispatcher, AppState, UiAction};
use crate::theme::{
    color_label, color_link, color_secondary_label, color_system_blue, color_system_green,
    color_system_orange, color_system_red, color_tertiary_label, edge_insets, font_system,
    load_exe_icon, load_image, make_horizontal_stack, make_label, make_separator,
    make_vertical_separator, make_vertical_stack, make_wrapping_label, ns_str, pin_edges, pin_edges_zero, set_fixed_height,
    set_fixed_size, set_fixed_width, sf_symbol, weight_medium, weight_regular, weight_semibold,
};
use crate::widgets::{
    make_push_button, make_scroll_view, make_star_rating_view, CxClickableView,
    CxDisclosureSection, CxDragView, CxFlippedView, CxTextFieldDelegate, RetainBag,
};

const HEADER_HEIGHT: f64 = 100.0;
const INSPECTOR_WIDTH: f64 = 270.0;
const TILE_WIDTH: f64 = 116.0;
const TILE_HEIGHT: f64 = 114.0;
const GRID_PAD_X: f64 = 18.0;
const GRID_PAD_Y: f64 = 16.0;
const GRID_GAP_X: f64 = 10.0;
const GRID_GAP_Y: f64 = 10.0;

// ---------------------------------------------------------------------------
// CxLauncherGridView: responsive flipped flow grid for 116x114 launcher tiles
// ---------------------------------------------------------------------------

struct CxLauncherGridViewIvars {
    height_constraint: RefCell<Option<Retained<NSLayoutConstraint>>>,
    on_background_click: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CxLauncherGridViewIvars]
    struct CxLauncherGridView;

    impl CxLauncherGridView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let subviews = self.subviews();
            let count = subviews.count();
            let width = self.bounds().size.width;
            let avail = (width - GRID_PAD_X * 2.0).max(TILE_WIDTH);
            let cols = (((avail + GRID_GAP_X) / (TILE_WIDTH + GRID_GAP_X)).floor() as usize).max(1);

            for i in 0..count {
                let col = i % cols;
                let row = i / cols;
                let x = GRID_PAD_X + (col as f64) * (TILE_WIDTH + GRID_GAP_X);
                let y = GRID_PAD_Y + (row as f64) * (TILE_HEIGHT + GRID_GAP_Y);
                let tile = subviews.objectAtIndex(i);
                tile.setFrame(NSRect::new(
                    NSPoint::new(x, y),
                    NSSize::new(TILE_WIDTH, TILE_HEIGHT),
                ));
            }

            let rows = if count == 0 {
                0
            } else {
                (count + cols - 1) / cols
            };
            let total_h = if rows == 0 {
                GRID_PAD_Y * 2.0
            } else {
                GRID_PAD_Y * 2.0
                    + (rows as f64) * TILE_HEIGHT
                    + ((rows - 1) as f64) * GRID_GAP_Y
            };

            if let Some(c) = self.ivars().height_constraint.borrow().as_ref() {
                if (c.constant() - total_h).abs() > 0.5 {
                    c.setConstant(total_h);
                }
            }

            let _: () = unsafe { msg_send![super(self), layout] };
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {}

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            let _keep_alive = self.retain();
            if let Ok(cb_opt) = self.ivars().on_background_click.try_borrow() {
                if let Some(cb) = cb_opt.as_ref() {
                    cb();
                }
            }
        }
    }

    unsafe impl NSObjectProtocol for CxLauncherGridView {}
);

impl CxLauncherGridView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CxLauncherGridViewIvars {
            height_constraint: RefCell::new(None),
            on_background_click: RefCell::new(None),
        });
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 200.0));
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        let hc = view
            .heightAnchor()
            .constraintGreaterThanOrEqualToConstant(GRID_PAD_Y * 2.0);
        hc.setActive(true);
        let hug = view.heightAnchor().constraintEqualToConstant(0.0);
        hug.setPriority(250.0);
        hug.setActive(true);
        *view.ivars().height_constraint.borrow_mut() = Some(hc);
        view
    }

    fn set_on_background_click(&self, f: impl Fn() + 'static) {
        *self.ivars().on_background_click.borrow_mut() = Some(Box::new(f));
    }
}

// ---------------------------------------------------------------------------
// BottleView
// ---------------------------------------------------------------------------

/// Native AppKit Bottle Detail View matching CrossOver 26.3's `BottleView.nib`
/// / `BottleViewController`.
pub struct BottleView {
    pub root: Retained<NSView>,
    bag: RetainBag,
}

impl BottleView {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let flipped = CxFlippedView::new(mtm);
        let root: Retained<NSView> = Retained::into_super(flipped);
        Self {
            root,
            bag: RetainBag::new(),
        }
    }

    pub fn rebuild(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        bottle: &BottleInfo,
        dispatch: &ActionDispatcher,
    ) {
        self.bag.clear();
        clear_subviews(&self.root);

        // 1. Top Header (100pt tall, full width) + bottom separator
        let header = self.build_header(mtm, state, bottle, dispatch);
        let header_sep = make_separator(mtm);
        let body = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(600.0, 400.0)),
        );
        body.setTranslatesAutoresizingMaskIntoConstraints(false);

        self.root.addSubview(&header);
        self.root.addSubview(&header_sep);
        self.root.addSubview(&body);

        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            header.topAnchor().constraintEqualToAnchor(&self.root.topAnchor()),
            header.leadingAnchor().constraintEqualToAnchor(&self.root.leadingAnchor()),
            header.trailingAnchor().constraintEqualToAnchor(&self.root.trailingAnchor()),
            header.heightAnchor().constraintEqualToConstant(HEADER_HEIGHT),
            header_sep.topAnchor().constraintEqualToAnchor(&header.bottomAnchor()),
            header_sep.leadingAnchor().constraintEqualToAnchor(&self.root.leadingAnchor()),
            header_sep.trailingAnchor().constraintEqualToAnchor(&self.root.trailingAnchor()),
            header_sep.heightAnchor().constraintEqualToConstant(1.0),
            body.topAnchor().constraintEqualToAnchor(&header_sep.bottomAnchor()),
            body.leadingAnchor().constraintEqualToAnchor(&self.root.leadingAnchor()),
            body.trailingAnchor().constraintEqualToAnchor(&self.root.trailingAnchor()),
            body.bottomAnchor().constraintEqualToAnchor(&self.root.bottomAnchor()),
        ]));

        // 2. Bottom Split: Left Programs Area + vertical divider + Right Inspector (270pt)
        let programs_area = self.build_programs_area(mtm, state, bottle, dispatch);
        let v_sep = make_vertical_separator(mtm);
        let inspector = self.build_inspector(mtm, state, bottle, dispatch);

        body.addSubview(&programs_area);
        body.addSubview(&v_sep);
        body.addSubview(&inspector);

        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            programs_area.topAnchor().constraintEqualToAnchor(&body.topAnchor()),
            programs_area.leadingAnchor().constraintEqualToAnchor(&body.leadingAnchor()),
            programs_area.bottomAnchor().constraintEqualToAnchor(&body.bottomAnchor()),
            programs_area.trailingAnchor().constraintEqualToAnchor(&v_sep.leadingAnchor()),
            v_sep.topAnchor().constraintEqualToAnchor(&body.topAnchor()),
            v_sep.bottomAnchor().constraintEqualToAnchor(&body.bottomAnchor()),
            v_sep.widthAnchor().constraintEqualToConstant(1.0),
            v_sep.trailingAnchor().constraintEqualToAnchor(&inspector.leadingAnchor()),
            inspector.topAnchor().constraintEqualToAnchor(&body.topAnchor()),
            inspector.trailingAnchor().constraintEqualToAnchor(&body.trailingAnchor()),
            inspector.bottomAnchor().constraintEqualToAnchor(&body.bottomAnchor()),
            inspector.widthAnchor().constraintEqualToConstant(INSPECTOR_WIDTH),
        ]));
    }

    // -----------------------------------------------------------------------
    // 1. Top Header
    // -----------------------------------------------------------------------

    fn build_header(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        bottle: &BottleInfo,
        dispatch: &ActionDispatcher,
    ) -> Retained<NSView> {
        let header = CxFlippedView::new(mtm);
        let row = make_horizontal_stack(mtm, 16.0);
        row.setAlignment(NSLayoutAttribute::CenterY);

        let left = make_vertical_stack(mtm, 4.0);
        left.setContentHuggingPriority_forOrientation(200.0, NSLayoutConstraintOrientation::Horizontal);
        left.setContentCompressionResistancePriority_forOrientation(
            500.0,
            NSLayoutConstraintOrientation::Horizontal,
        );

        // Clean 26pt Bottle Name (matching BottleView.nib)
        let name_label = make_label(mtm, &bottle.name, 26.0, weight_medium(), &color_label());
        name_label.setContentCompressionResistancePriority_forOrientation(
            400.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        left.addArrangedSubview(&name_label);

        // Optional catalog medal rating row
        let medal = bottle
            .creator_appid
            .as_deref()
            .and_then(|appid| state.catalog.as_ref()?.get_by_appid(appid))
            .and_then(|app| app.medal.as_ref());

        if let Some(m) = medal {
            let rating_row = make_horizontal_stack(mtm, 8.0);
            let stars = make_star_rating_view(mtm, m.rating);
            stars.setToolTip(Some(&ns_str(m.rating_tooltip())));

            let rating_lbl = make_label(mtm, m.rating_label(), 12.0, weight_semibold(), &color_label());
            rating_lbl.setToolTip(Some(&ns_str(m.rating_tooltip())));

            let tested_lbl = make_label(
                mtm,
                &m.last_tested_message(),
                11.0,
                weight_regular(),
                &color_secondary_label(),
            );

            let rate_btn = make_link_button(mtm, "Leave a Rating", &self.bag, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move || d(UiAction::ShowSubmitRating(bname.clone()))
            });

            rating_row.addArrangedSubview(&stars);
            rating_row.addArrangedSubview(&rating_lbl);
            rating_row.addArrangedSubview(&tested_lbl);
            rating_row.addArrangedSubview(&rate_btn);
            left.addArrangedSubview(&rating_row);
        }

        // Metadata row: Bottle Type + Status
        let meta_row = make_horizontal_stack(mtm, 16.0);

        let type_pair = make_horizontal_stack(mtm, 4.0);
        let type_key = make_label(
            mtm,
            "Bottle Type:",
            12.0,
            weight_semibold(),
            &color_secondary_label(),
        );
        let type_val = make_label(
            mtm,
            bottle.windows_version_display_name(),
            12.0,
            weight_regular(),
            &color_label(),
        );
        type_pair.addArrangedSubview(&type_key);
        type_pair.addArrangedSubview(&type_val);

        let status_text = if !bottle.status.is_empty() {
            bottle.status.as_str()
        } else if bottle.is_busy {
            "Busy…"
        } else if bottle.is_running {
            "Running"
        } else {
            "Ready"
        };
        let status_color = if bottle.is_busy {
            color_system_orange()
        } else if bottle.is_running {
            color_system_green()
        } else {
            color_label()
        };

        let status_pair = make_horizontal_stack(mtm, 4.0);
        let status_key = make_label(
            mtm,
            "Status:",
            12.0,
            weight_semibold(),
            &color_secondary_label(),
        );
        let status_val = make_label(mtm, status_text, 12.0, weight_regular(), &status_color);
        status_pair.addArrangedSubview(&status_key);
        status_pair.addArrangedSubview(&status_val);

        meta_row.addArrangedSubview(&type_pair);
        meta_row.addArrangedSubview(&status_pair);
        left.addArrangedSubview(&meta_row);

        row.addArrangedSubview(&left);

        // Right block: optional "Install missing dependencies" button and/or "Leave a Rating"
        let missing_deps = state
            .missing_deps_by_bottle
            .get(&bottle.name)
            .filter(|deps| !deps.is_empty());

        if missing_deps.is_some() || medal.is_none() {
            let spacer = NSView::initWithFrame(
                NSView::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(10.0, 1.0)),
            );
            spacer.setTranslatesAutoresizingMaskIntoConstraints(false);
            spacer.setContentHuggingPriority_forOrientation(
                1.0,
                NSLayoutConstraintOrientation::Horizontal,
            );

            let right_col = make_vertical_stack(mtm, 6.0);
            right_col.setAlignment(NSLayoutAttribute::Trailing);
            right_col.setContentHuggingPriority_forOrientation(
                750.0,
                NSLayoutConstraintOrientation::Horizontal,
            );
            right_col.setContentCompressionResistancePriority_forOrientation(
                900.0,
                NSLayoutConstraintOrientation::Horizontal,
            );

            if let Some(deps) = missing_deps {
                let deps_btn = make_push_button(
                    mtm,
                    "Install missing dependencies",
                    &self.bag,
                    {
                        let d = dispatch.clone();
                        let bname = bottle.name.clone();
                        move || d(UiAction::InstallMissingDependencies(bname.clone()))
                    },
                );
                deps_btn.setImagePosition(NSCellImagePosition::ImageLeading);
                deps_btn.setImageHugsTitle(true);
                if let Some(img) =
                    sf_symbol("exclamationmark.circle.fill", 14.0, weight_semibold())
                {
                    deps_btn.setImage(Some(&img));
                }
                deps_btn.setContentTintColor(Some(&color_system_orange()));
                let dep_names: Vec<&str> = deps.iter().map(|p| p.name.as_str()).collect();
                deps_btn.setToolTip(Some(&ns_str(&format!(
                    "Missing dependencies: {}",
                    dep_names.join(", ")
                ))));
                deps_btn.setContentHuggingPriority_forOrientation(
                    750.0,
                    NSLayoutConstraintOrientation::Horizontal,
                );
                deps_btn.setContentCompressionResistancePriority_forOrientation(
                    950.0,
                    NSLayoutConstraintOrientation::Horizontal,
                );
                right_col.addArrangedSubview(&deps_btn);
            }

            if medal.is_none() {
                let rate_btn = make_link_button(mtm, "Leave a Rating", &self.bag, {
                    let d = dispatch.clone();
                    let bname = bottle.name.clone();
                    move || d(UiAction::ShowSubmitRating(bname.clone()))
                });
                rate_btn.setContentHuggingPriority_forOrientation(
                    750.0,
                    NSLayoutConstraintOrientation::Horizontal,
                );
                rate_btn.setContentCompressionResistancePriority_forOrientation(
                    900.0,
                    NSLayoutConstraintOrientation::Horizontal,
                );
                right_col.addArrangedSubview(&rate_btn);
            }

            row.addArrangedSubview(&spacer);
            row.addArrangedSubview(&right_col);
        }

        header.addSubview(&row);
        pin_edges(&row, &header, edge_insets(10.0, 20.0, 10.0, 20.0));

        Retained::into_super(header)
    }

    // -----------------------------------------------------------------------
    // 2A. Left Area (Programs Grid)
    // -----------------------------------------------------------------------

    fn build_programs_area(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        bottle: &BottleInfo,
        dispatch: &ActionDispatcher,
    ) -> Retained<NSView> {
        let drag_host = CxDragView::new(mtm);
        {
            let d = dispatch.clone();
            let bottle_name = bottle.name.clone();
            drag_host.set_on_drop(move |paths| {
                d(UiAction::DropFiles {
                    paths,
                    target_bottle: Some(bottle_name.clone()),
                });
            });
        }

        if bottle.launchers.is_empty() {
            let doc = CxFlippedView::new(mtm);
            let scroll = make_scroll_view(mtm, &doc);

            // Ensure document fills visible scroll height so empty state stays centered.
            let min_h = doc
                .heightAnchor()
                .constraintGreaterThanOrEqualToAnchor(&scroll.contentView().heightAnchor());
            min_h.setActive(true);

            let empty_stack = make_vertical_stack(mtm, 12.0);
            empty_stack.setAlignment(NSLayoutAttribute::CenterX);

            let msg = make_label(
                mtm,
                "No applications were found in this bottle.",
                14.0,
                weight_regular(),
                &color_secondary_label(),
            );
            msg.setAlignment(NSTextAlignment::Center);

            let install_btn = make_push_button(
                mtm,
                "Install Application into Bottle",
                &self.bag,
                {
                    let d = dispatch.clone();
                    let bname = bottle.name.clone();
                    move || d(UiAction::InstallIntoBottle(bname.clone()))
                },
            );

            empty_stack.addArrangedSubview(&msg);
            empty_stack.addArrangedSubview(&install_btn);
            doc.addSubview(&empty_stack);

            NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
                empty_stack
                    .centerXAnchor()
                    .constraintEqualToAnchor(&doc.centerXAnchor()),
                empty_stack
                    .centerYAnchor()
                    .constraintEqualToAnchor(&doc.centerYAnchor()),
            ]));

            drag_host.addSubview(&scroll);
            pin_edges_zero(&scroll, &drag_host);
            return Retained::into_super(drag_host);
        }

        let grid = CxLauncherGridView::new(mtm);
        {
            let d = dispatch.clone();
            let bname = bottle.name.clone();
            grid.set_on_background_click(move || {
                d(UiAction::SelectBottleLauncher {
                    bottle: bname.clone(),
                    launcher_id: None,
                });
            });
        }

        for entry in &bottle.launchers {
            let tile = self.build_launcher_tile(mtm, state, bottle, entry, dispatch);
            grid.addSubview(&tile);
        }

        let scroll = make_scroll_view(mtm, &grid);
        grid.heightAnchor()
            .constraintGreaterThanOrEqualToAnchor(&scroll.contentView().heightAnchor())
            .setActive(true);
        drag_host.addSubview(&scroll);
        pin_edges_zero(&scroll, &drag_host);
        Retained::into_super(drag_host)
    }

    fn build_launcher_tile(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        bottle: &BottleInfo,
        entry: &LauncherEntry,
        dispatch: &ActionDispatcher,
    ) -> Retained<CxClickableView> {
        let tile = CxClickableView::with_frame(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(TILE_WIDTH, TILE_HEIGHT)),
        );
        // Positioned by CxLauncherGridView::layout() using frames.
        tile.setTranslatesAutoresizingMaskIntoConstraints(true);
        tile.set_corner_radius(8.0);

        let is_selected = state.selected_launcher_id.as_deref() == Some(entry.id.as_str());
        tile.set_selected(is_selected);

        let tooltip = if !entry.description.is_empty() {
            &entry.description
        } else {
            &entry.name
        };
        tile.setToolTip(Some(&ns_str(tooltip)));

        // 56x56 icon
        let iv = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(56.0, 56.0)),
        );
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        let icon_img = entry
            .icon_path
            .as_deref()
            .and_then(load_image)
            .or_else(|| load_exe_icon(state.engine_paths.as_ref()));
        if let Some(ref img) = icon_img {
            iv.setImage(Some(img));
        }
        set_fixed_size(&iv, 56.0, 56.0);

        // Centered app name (no bottle subtitle in single-bottle view)
        let name_lbl = make_wrapping_label(mtm, &entry.name, 12.0, weight_regular(), &color_label());
        name_lbl.setAlignment(NSTextAlignment::Center);
        name_lbl.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        name_lbl.setMaximumNumberOfLines(2);

        tile.addSubview(&iv);
        tile.addSubview(&name_lbl);

        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            iv.topAnchor().constraintEqualToAnchor_constant(&tile.topAnchor(), 10.0),
            iv.centerXAnchor().constraintEqualToAnchor(&tile.centerXAnchor()),
            name_lbl
                .topAnchor()
                .constraintEqualToAnchor_constant(&iv.bottomAnchor(), 6.0),
            name_lbl
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&tile.leadingAnchor(), 6.0),
            name_lbl
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&tile.trailingAnchor(), -6.0),
            name_lbl
                .bottomAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&tile.bottomAnchor(), -6.0),
        ]));

        // Single-click: select launcher
        {
            let d = dispatch.clone();
            let bname = bottle.name.clone();
            let lid = entry.id.clone();
            tile.set_on_click(move || {
                d(UiAction::SelectBottleLauncher {
                    bottle: bname.clone(),
                    launcher_id: Some(lid.clone()),
                });
            });
        }

        // Double-click: launch entry
        {
            let d = dispatch.clone();
            let bname = bottle.name.clone();
            let e = entry.clone();
            tile.set_on_double_click(move || {
                d(UiAction::LaunchEntry {
                    bottle: bname.clone(),
                    entry: e.clone(),
                });
            });
        }

        // Right-click context menu
        {
            let d = dispatch.clone();
            let bname = bottle.name.clone();
            let e = entry.clone();
            let is_hidden = state.prefs.is_launcher_hidden(&entry.id);
            let engine_opt = state.make_engine();
            tile.set_context_menu_builder(move |mtm, menu_bag| {
                let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str(""));

                let open_item = make_menu_item(mtm, "Open", menu_bag, {
                    let d = d.clone();
                    let b = bname.clone();
                    let e = e.clone();
                    move || {
                        d(UiAction::LaunchEntry {
                            bottle: b.clone(),
                            entry: e.clone(),
                        });
                    }
                });
                menu.addItem(&open_item);

                let run_opts_item = make_menu_item(mtm, "Run with Options…", menu_bag, {
                    let d = d.clone();
                    let b = bname.clone();
                    let e = e.clone();
                    move || {
                        d(UiAction::ShowRunCommand {
                            bottle: Some(b.clone()),
                            launcher: Some(e.clone()),
                        });
                    }
                });
                menu.addItem(&run_opts_item);

                menu.addItem(&NSMenuItem::separatorItem(mtm));

                let has_entry = engine_opt
                    .as_ref()
                    .map(|eng| eng.has_app_launcher(&bname, &e.name))
                    .unwrap_or(false);
                let in_dock = engine_opt
                    .as_ref()
                    .map(|eng| {
                        let p = eng.launcher_bundle_path(&bname, &e.name);
                        cx_engine::WineEngine::is_app_in_dock(&p)
                    })
                    .unwrap_or(false);

                let app_entry_item = make_menu_item(
                    mtm,
                    "App Entry (Spotlight / Applications)",
                    menu_bag,
                    {
                        let d = d.clone();
                        let b = bname.clone();
                        let e = e.clone();
                        let next = !has_entry;
                        move || {
                            d(UiAction::ToggleAppLauncher {
                                bottle: b.clone(),
                                entry: e.clone(),
                                enabled: next,
                            });
                        }
                    },
                );
                app_entry_item.setState(if has_entry {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                menu.addItem(&app_entry_item);

                let dock_item = make_menu_item(mtm, "Keep in Dock", menu_bag, {
                    let d = d.clone();
                    let b = bname.clone();
                    let e = e.clone();
                    let next = !in_dock;
                    move || {
                        d(UiAction::ToggleAppInDock {
                            bottle: b.clone(),
                            entry: e.clone(),
                            enabled: next,
                        });
                    }
                });
                dock_item.setState(if in_dock {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                menu.addItem(&dock_item);

                if has_entry {
                    let reveal_item = make_menu_item(mtm, "Show App Entry in Finder", menu_bag, {
                        let d = d.clone();
                        let b = bname.clone();
                        let e = e.clone();
                        move || {
                            d(UiAction::RevealAppLauncher {
                                bottle: b.clone(),
                                entry: e.clone(),
                            });
                        }
                    });
                    menu.addItem(&reveal_item);
                }

                menu.addItem(&NSMenuItem::separatorItem(mtm));

                let toggle_title = if is_hidden {
                    "Show in 'Home'"
                } else {
                    "Hide from 'Home'"
                };
                let hide_item = make_menu_item(mtm, toggle_title, menu_bag, {
                    let d = d.clone();
                    let id = e.id.clone();
                    move || d(UiAction::ToggleLauncherHidden(id.clone()))
                });
                menu.addItem(&hide_item);

                Some(menu)
            });
        }

        tile
    }

    // -----------------------------------------------------------------------
    // 2B. Right-Hand Inspector Sidebar (270pt fixed width, scrollable)
    // -----------------------------------------------------------------------

    fn build_inspector(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        bottle: &BottleInfo,
        dispatch: &ActionDispatcher,
    ) -> Retained<NSView> {
        let doc = CxFlippedView::new(mtm);
        let stack = make_vertical_stack(mtm, 8.0);
        doc.addSubview(&stack);
        pin_edges(&stack, &doc, edge_insets(12.0, 12.0, 16.0, 12.0));

        // 1. Top Quick Actions (outside disclosure sections)
        let selected_launcher: Option<LauncherEntry> = state
            .selected_launcher_id
            .as_deref()
            .and_then(|id| bottle.launchers.iter().find(|l| l.id == id))
            .cloned();

        let run_opts_btn = make_inspector_action_row(
            mtm,
            "Run With Options",
            "play.square",
            false,
            selected_launcher.is_some(),
            {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                let launcher = selected_launcher.clone();
                move || {
                    if let Some(ref l) = launcher {
                        d(UiAction::ShowRunCommand {
                            bottle: Some(bname.clone()),
                            launcher: Some(l.clone()),
                        });
                    }
                }
            },
        );
        add_full_width(&stack, &run_opts_btn);

        let run_cmd_btn = make_inspector_action_row(
            mtm,
            "Run Command",
            "square.and.pencil",
            false,
            true,
            {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move || {
                    d(UiAction::ShowRunCommand {
                        bottle: Some(bname.clone()),
                        launcher: None,
                    });
                }
            },
        );
        add_full_width(&stack, &run_cmd_btn);

        let top_sep = make_separator(mtm);
        add_full_width(&stack, &top_sep);

        // 2. BOTTLE ACTIONS
        let actions_section = self.build_bottle_actions_section(mtm, state, bottle, dispatch);
        add_full_width(&stack, &actions_section.root);
        add_full_width(&stack, &make_separator(mtm));

        // 3. ADVANCED SETTINGS
        let advanced_section = self.build_advanced_settings_section(mtm, state, bottle, dispatch);
        add_full_width(&stack, &advanced_section.root);
        add_full_width(&stack, &make_separator(mtm));

        // 4. CONTROL PANELS
        let cp_section = self.build_control_panels_section(mtm, state, bottle, dispatch);
        add_full_width(&stack, &cp_section.root);
        add_full_width(&stack, &make_separator(mtm));

        // 5. BOTTLE DETAILS
        let details_section = self.build_bottle_details_section(mtm, state, bottle, dispatch);
        add_full_width(&stack, &details_section.root);

        let scroll = make_scroll_view(mtm, &doc);
        Retained::into_super(scroll)
    }

    fn build_bottle_actions_section(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        bottle: &BottleInfo,
        dispatch: &ActionDispatcher,
    ) -> CxDisclosureSection {
        let section = CxDisclosureSection::new(
            mtm,
            "Bottle Actions",
            state.prefs.sidebar_actions_expanded,
            {
                let d = dispatch.clone();
                move |expanded| d(UiAction::ToggleInspectorSection("actions", expanded))
            },
        );

        let open_c_btn = make_inspector_action_row(
            mtm,
            "Open C: Drive",
            "internaldrive",
            false,
            true,
            {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move || d(UiAction::OpenCDrive(bname.clone()))
            },
        );
        add_full_width(&section.content, &open_c_btn);

        let install_btn = make_inspector_action_row(
            mtm,
            "Install Application into Bottle",
            "plus.square",
            false,
            true,
            {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move || d(UiAction::InstallIntoBottle(bname.clone()))
            },
        );
        add_full_width(&section.content, &install_btn);

        let sep = make_separator(mtm);
        add_full_width(&section.content, &sep);

        let quit_btn = make_inspector_action_row(
            mtm,
            "Quit All Applications",
            "xmark.square",
            true,
            true,
            {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move || d(UiAction::QuitBottle(bname.clone()))
            },
        );
        add_full_width(&section.content, &quit_btn);

        let delete_btn = make_inspector_action_row(
            mtm,
            "Delete Bottle",
            "trash",
            true,
            true,
            {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move || {
                    let alert = NSAlert::new(mtm);
                    alert.setAlertStyle(NSAlertStyle::Critical);
                    alert.setMessageText(&ns_str(&format!(
                        "Are you sure you want to delete '{}'?",
                        bname
                    )));
                    alert.setInformativeText(&ns_str(
                        "Deleting a bottle permanently removes all Windows applications and files installed inside it. This cannot be undone.",
                    ));
                    let del_button = alert.addButtonWithTitle(&ns_str("Delete"));
                    del_button.setHasDestructiveAction(true);
                    alert.addButtonWithTitle(&ns_str("Cancel"));
                    if alert.runModal() == NSAlertFirstButtonReturn {
                        d(UiAction::DeleteBottle(bname.clone()));
                    }
                }
            },
        );
        add_full_width(&section.content, &delete_btn);

        section
    }

    fn build_advanced_settings_section(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        bottle: &BottleInfo,
        dispatch: &ActionDispatcher,
    ) -> CxDisclosureSection {
        let section = CxDisclosureSection::new(
            mtm,
            "Advanced Settings",
            state.prefs.sidebar_advanced_expanded,
            {
                let d = dispatch.clone();
                move |expanded| d(UiAction::ToggleInspectorSection("advanced", expanded))
            },
        );
        section.content.setSpacing(6.0);

        // 0. Engine selector (Default CrossOver Wine or registered custom Wine / Proton / GPTK)
        {
            let popup = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(115.0, 24.0)),
                false,
            );
            popup.setTranslatesAutoresizingMaskIntoConstraints(false);
            popup.setControlSize(NSControlSize::Small);
            popup.setFont(Some(&font_system(12.0)));
            set_fixed_width(&popup, 115.0);

            popup.addItemWithTitle(&ns_str("Default"));
            let mut selected_idx: isize = 0;
            let custom_ids: Vec<String> = state
                .prefs
                .custom_engines
                .iter()
                .map(|e| e.id.clone())
                .collect();
            for (i, eng) in state.prefs.custom_engines.iter().enumerate() {
                popup.addItemWithTitle(&ns_str(&eng.name));
                if bottle.settings.custom_engine_id.as_deref() == Some(eng.id.as_str()) {
                    selected_idx = (i + 1) as isize;
                }
            }
            if let Some(menu) = popup.menu() {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
            }
            popup.addItemWithTitle(&ns_str("Manage Engines…"));
            let manage_idx = (custom_ids.len() + 2) as isize;
            popup.selectItemAtIndex(selected_idx);
            popup.setToolTip(Some(&ns_str(
                "Select Wine, Proton, or custom engine for this bottle",
            )));

            let popup_ref = popup.clone();
            self.bag.bind_popup(&popup, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                let ids = custom_ids;
                move |idx| {
                    if idx == manage_idx {
                        popup_ref.selectItemAtIndex(selected_idx);
                        d(UiAction::ShowCustomEnginesManager);
                    } else if idx == 0 {
                        d(UiAction::SetBottleEngine {
                            bottle: bname.clone(),
                            engine_id: None,
                        });
                    } else if let Some(eid) = ids.get((idx - 1) as usize) {
                        d(UiAction::SetBottleEngine {
                            bottle: bname.clone(),
                            engine_id: Some(eid.clone()),
                        });
                    }
                }
            });

            let row = make_setting_row(mtm, "Engine", &popup, true, Some("Wine / Proton engine for this bottle"));
            add_full_width(&section.content, &row);
        }

        // 1. Graphics popup
        {
            let popup = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(115.0, 24.0)),
                false,
            );
            popup.setTranslatesAutoresizingMaskIntoConstraints(false);
            popup.setAutoenablesItems(false);
            popup.setControlSize(NSControlSize::Small);
            popup.setFont(Some(&font_system(12.0)));
            set_fixed_width(&popup, 115.0);

            let supports_d3dmetal = state.host.supports_d3dmetal();
            let supports_dxmt = state.host.supports_dxmt();

            let mut selected_idx: isize = 0;
            for (idx, &backend) in GraphicsBackend::ALL.iter().enumerate() {
                popup.addItemWithTitle(&ns_str(backend.display_name()));
                if let Some(item) = popup.lastItem() {
                    item.setToolTip(Some(&ns_str(backend.tooltip())));
                    let enabled = match backend {
                        GraphicsBackend::D3DMetal => supports_d3dmetal,
                        GraphicsBackend::Dxmt => supports_dxmt,
                        _ => true,
                    };
                    item.setEnabled(enabled);
                }
                if backend == bottle.settings.graphics {
                    selected_idx = idx as isize;
                }
            }
            popup.selectItemAtIndex(selected_idx);
            popup.setToolTip(Some(&ns_str(bottle.settings.graphics.tooltip())));

            self.bag.bind_popup(&popup, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move |idx| {
                    if let Some(&backend) = GraphicsBackend::ALL.get(idx as usize) {
                        d(UiAction::SetGraphicsBackend(bname.clone(), backend));
                    }
                }
            });

            let row = make_setting_row(mtm, "Graphics", &popup, true, None);
            add_full_width(&section.content, &row);
        }

        // 2. Vulkan popup (shown when host supports Vulkan alternatives)
        if state.host.supports_vulkan_alternatives() {
            let selectable = VulkanBackend::is_selectable_with(bottle.settings.graphics);
            let popup = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(115.0, 24.0)),
                false,
            );
            popup.setTranslatesAutoresizingMaskIntoConstraints(false);
            popup.setControlSize(NSControlSize::Small);
            popup.setFont(Some(&font_system(12.0)));
            set_fixed_width(&popup, 115.0);

            let mut selected_idx: isize = 0;
            for (idx, &vk) in VulkanBackend::ALL.iter().enumerate() {
                popup.addItemWithTitle(&ns_str(vk.display_name()));
                if vk == bottle.settings.vulkan {
                    selected_idx = idx as isize;
                }
            }
            popup.selectItemAtIndex(selected_idx);
            popup.setEnabled(selectable);

            self.bag.bind_popup(&popup, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move |idx| {
                    if let Some(&vk) = VulkanBackend::ALL.get(idx as usize) {
                        d(UiAction::SetVulkanBackend(bname.clone(), vk));
                    }
                }
            });

            let row = make_setting_row(mtm, "Vulkan", &popup, selectable, None);
            add_full_width(&section.content, &row);
        }

        // 3. DLSS switch
        {
            let sw = make_switch(mtm, bottle.settings.dlss);
            let tip = "DLSS for D3DMetal and DXMT.";
            sw.setToolTip(Some(&ns_str(tip)));
            self.bag.bind_switch(&sw, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move |enabled| d(UiAction::SetDlss(bname.clone(), enabled))
            });
            let row = make_setting_row(mtm, "DLSS", &sw, true, Some(tip));
            add_full_width(&section.content, &row);
        }

        // 3b. FSR 4.1 / OptiScaler toggle + Configure link
        {
            let row = make_horizontal_stack(mtm, 6.0);
            let tip = "OptiScaler + FSR 4.1 (INT8 / FP8) upscaler injector with in-game GUI (Insert key)";
            let lbl = make_label(mtm, "FSR 4.1", 12.0, weight_regular(), &color_label());
            lbl.setToolTip(Some(&ns_str(tip)));
            let cfg_btn = make_link_button(mtm, "Setup…", &self.bag, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move || d(UiAction::ShowOptiScalerManager(bname.clone()))
            });
            cfg_btn.setToolTip(Some(&ns_str("Download, configure, and inject OptiScaler + FSR 4.1 into games")));

            let spacer = NSView::initWithFrame(
                NSView::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0)),
            );
            spacer.setTranslatesAutoresizingMaskIntoConstraints(false);
            spacer.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);

            let sw = make_switch(mtm, bottle.settings.fsr4_enabled);
            sw.setToolTip(Some(&ns_str(tip)));
            self.bag.bind_switch(&sw, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                let cfg = bottle.settings.optiscaler.clone();
                move |enabled| {
                    let mut next = cfg.clone();
                    next.enabled = enabled;
                    d(UiAction::SetBottleFsr4 {
                        bottle: bname.clone(),
                        enabled,
                        config: next,
                    });
                }
            });

            row.addArrangedSubview(&lbl);
            row.addArrangedSubview(&cfg_btn);
            row.addArrangedSubview(&spacer);
            row.addArrangedSubview(&sw);
            add_full_width(&section.content, &row);
        }

        // 3c. Metal Performance HUD switch
        {
            let sw = make_switch(mtm, bottle.settings.metal_hud);
            let tip = "Show Apple's Metal Performance HUD (FPS, GPU frametime, memory) in-game (Shift+F9)";
            sw.setToolTip(Some(&ns_str(tip)));
            self.bag.bind_switch(&sw, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move |enabled| d(UiAction::SetMetalHud(bname.clone(), enabled))
            });
            let row = make_setting_row(mtm, "Metal HUD", &sw, true, Some(tip));
            add_full_width(&section.content, &row);
        }

        // 4. MSync switch (reboot confirmation alert)
        {
            let sw = make_switch(mtm, bottle.settings.msync);
            let tip = "Mach Semaphore-based synchronization";
            sw.setToolTip(Some(&ns_str(tip)));
            let sw_ref = sw.clone();
            self.bag.bind_switch(&sw, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move |enabled| {
                    let confirm_title = if enabled {
                        "Reboot Bottle and Enable MSync"
                    } else {
                        "Reboot Bottle and Disable MSync"
                    };
                    let confirmed = confirm_reboot_setting(
                        mtm,
                        "Changing this setting will reboot the bottle and cause any running applications in the bottle to quit. Are you sure you want to do this?",
                        "WARNING: Some Windows applications will not work correctly with MSync enabled.",
                        confirm_title,
                    );
                    if confirmed {
                        d(UiAction::SetMsync(bname.clone(), enabled));
                    } else {
                        revert_switch(&sw_ref, enabled);
                    }
                }
            });
            let row = make_setting_row(mtm, "MSync", &sw, true, Some(tip));
            add_full_width(&section.content, &row);
        }

        // 5. High Resolution Mode switch (reboot confirmation alert)
        {
            let sw = make_switch(mtm, bottle.settings.high_resolution);
            let sw_ref = sw.clone();
            self.bag.bind_switch(&sw, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move |enabled| {
                    let confirm_title = if enabled {
                        "Reboot Bottle and Enable High Resolution Mode"
                    } else {
                        "Reboot Bottle and Disable High Resolution Mode"
                    };
                    let confirmed = confirm_reboot_setting(
                        mtm,
                        "Changing this setting will reboot the bottle and cause any running applications in the bottle to quit. Are you sure you want to do this?",
                        "WARNING: Many Windows applications render incorrectly in high resolution mode.",
                        confirm_title,
                    );
                    if confirmed {
                        d(UiAction::SetHighResolution(bname.clone(), enabled));
                    } else {
                        revert_switch(&sw_ref, enabled);
                    }
                }
            });
            let row = make_setting_row(mtm, "High Resolution Mode", &sw, true, None);
            add_full_width(&section.content, &row);
        }

        // 6. CrossOver Preview switch (warning alert)
        {
            let sw = make_switch(mtm, bottle.settings.preview);
            let sw_ref = sw.clone();
            self.bag.bind_switch(&sw, {
                let d = dispatch.clone();
                let bname = bottle.name.clone();
                move |enabled| {
                    let confirm_title = if enabled {
                        "Reboot Bottle and Enable CrossOver Preview"
                    } else {
                        "Reboot Bottle and Disable CrossOver Preview"
                    };
                    let confirmed = confirm_reboot_setting(
                        mtm,
                        "Changing this setting will reboot the bottle and cause any running applications in the bottle to quit. Are you sure you want to do this?",
                        "WARNING: CrossOver Preview contains untested changes that may permanently break bottles.",
                        confirm_title,
                    );
                    if confirmed {
                        d(UiAction::SetPreview(bname.clone(), enabled));
                    } else {
                        revert_switch(&sw_ref, enabled);
                    }
                }
            });
            let row = make_setting_row(mtm, "CrossOver Preview", &sw, true, None);
            add_full_width(&section.content, &row);
        }

        section
    }

    fn build_control_panels_section(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        bottle: &BottleInfo,
        dispatch: &ActionDispatcher,
    ) -> CxDisclosureSection {
        let section = CxDisclosureSection::new(
            mtm,
            "Control Panels",
            state.prefs.sidebar_control_panels_expanded,
            {
                let d = dispatch.clone();
                move |expanded| d(UiAction::ToggleInspectorSection("control_panels", expanded))
            },
        );

        for cp in &bottle.control_panels {
            let btn = make_inspector_action_row(
                mtm,
                &cp.name,
                &cp.symbol_name,
                false,
                true,
                {
                    let d = dispatch.clone();
                    let bname = bottle.name.clone();
                    let panel = cp.clone();
                    move || {
                        d(UiAction::LaunchControlPanel {
                            bottle: bname.clone(),
                            panel: panel.clone(),
                        });
                    }
                },
            );
            if !cp.tooltip.is_empty() {
                btn.setToolTip(Some(&ns_str(&cp.tooltip)));
            }
            add_full_width(&section.content, &btn);
        }

        section
    }

    fn build_bottle_details_section(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        bottle: &BottleInfo,
        dispatch: &ActionDispatcher,
    ) -> CxDisclosureSection {
        let section = CxDisclosureSection::new(
            mtm,
            "Bottle Details",
            state.prefs.sidebar_details_expanded,
            {
                let d = dispatch.clone();
                move |expanded| d(UiAction::ToggleInspectorSection("details", expanded))
            },
        );
        section.content.setSpacing(6.0);

        // Installed Software subheader
        let sw_header = make_label(
            mtm,
            "Installed Software",
            11.5,
            weight_semibold(),
            &color_secondary_label(),
        );
        add_full_width(&section.content, &sw_header);

        if bottle.installed_software.is_empty() {
            let none_lbl = make_label(mtm, "None", 12.0, weight_regular(), &color_tertiary_label());
            add_full_width(&section.content, &none_lbl);
        } else {
            let list_stack = make_vertical_stack(mtm, 2.0);
            for sw in &bottle.installed_software {
                let row = self.build_installed_software_row(mtm, bottle, sw, dispatch);
                add_full_width(&list_stack, &row);
            }
            add_full_width(&section.content, &list_stack);
        }

        // Description subheader + editable text field
        let desc_header = make_label(
            mtm,
            "Description",
            11.5,
            weight_semibold(),
            &color_secondary_label(),
        );
        add_full_width(&section.content, &desc_header);

        let desc_field = NSTextField::initWithFrame(
            NSTextField::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(240.0, 56.0)),
        );
        desc_field.setEditable(true);
        desc_field.setSelectable(true);
        desc_field.setBordered(true);
        desc_field.setBezeled(true);
        desc_field.setBezelStyle(NSTextFieldBezelStyle::SquareBezel);
        desc_field.setFont(Some(&font_system(12.0)));
        desc_field.setUsesSingleLineMode(false);
        desc_field.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        desc_field.setStringValue(&ns_str(&bottle.settings.description));
        desc_field.setPlaceholderString(Some(&ns_str("Add a description…")));
        desc_field.setTranslatesAutoresizingMaskIntoConstraints(false);
        set_fixed_height(&desc_field, 56.0);

        let initial_desc = bottle.settings.description.clone();
        let delegate = CxTextFieldDelegate::on_end_editing(mtm, {
            let d = dispatch.clone();
            let bname = bottle.name.clone();
            move |new_text| {
                if new_text != initial_desc {
                    d(UiAction::SetBottleDescription(bname.clone(), new_text));
                }
            }
        });
        delegate.attach_to_text_field(&desc_field);
        self.bag.push(delegate);

        add_full_width(&section.content, &desc_field);

        section
    }

    fn build_installed_software_row(
        &self,
        mtm: MainThreadMarker,
        bottle: &BottleInfo,
        sw: &InstalledSoftware,
        dispatch: &ActionDispatcher,
    ) -> Retained<CxClickableView> {
        let row = CxClickableView::new(mtm);
        row.set_corner_radius(4.0);
        set_fixed_height(&row, 24.0);

        let hstack = make_horizontal_stack(mtm, 6.0);

        let display_text = match sw.display_version.as_deref() {
            Some(ver) if !ver.trim().is_empty() => format!("{} ({})", sw.display_name, ver.trim()),
            _ => sw.display_name.clone(),
        };
        let name_lbl = make_label(mtm, &display_text, 12.0, weight_regular(), &color_label());
        name_lbl.setContentCompressionResistancePriority_forOrientation(
            250.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        name_lbl.setToolTip(Some(&ns_str(&display_text)));

        let spacer = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(4.0, 1.0)),
        );
        spacer.setTranslatesAutoresizingMaskIntoConstraints(false);
        spacer.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);

        // Subtle inline uninstall button
        let uninstall_btn = NSButton::initWithFrame(
            NSButton::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(20.0, 20.0)),
        );
        uninstall_btn.setButtonType(NSButtonType::MomentaryPushIn);
        uninstall_btn.setBezelStyle(NSBezelStyle::AccessoryBarAction);
        uninstall_btn.setBordered(false);
        uninstall_btn.setTitle(&ns_str(""));
        uninstall_btn.setContentTintColor(Some(&color_secondary_label()));
        uninstall_btn.setToolTip(Some(&ns_str(&format!("Uninstall {}", sw.display_name))));
        if let Some(img) = sf_symbol("trash", 11.0, weight_regular()) {
            uninstall_btn.setImage(Some(&img));
        }
        set_fixed_size(&uninstall_btn, 20.0, 20.0);
        self.bag.bind_button(&uninstall_btn, {
            let d = dispatch.clone();
            let bname = bottle.name.clone();
            let software = sw.clone();
            move || {
                d(UiAction::UninstallSoftware {
                    bottle: bname.clone(),
                    software: software.clone(),
                });
            }
        });

        hstack.addArrangedSubview(&name_lbl);
        hstack.addArrangedSubview(&spacer);
        hstack.addArrangedSubview(&uninstall_btn);

        row.addSubview(&hstack);
        pin_edges(&hstack, &row, edge_insets(0.0, 4.0, 0.0, 2.0));

        // Right-click context menu: "Uninstall"
        {
            let d = dispatch.clone();
            let bname = bottle.name.clone();
            let software = sw.clone();
            row.set_context_menu_builder(move |mtm, menu_bag| {
                let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns_str(""));
                let item = make_menu_item(mtm, "Uninstall", menu_bag, {
                    let d = d.clone();
                    let b = bname.clone();
                    let s = software.clone();
                    move || {
                        d(UiAction::UninstallSoftware {
                            bottle: b.clone(),
                            software: s.clone(),
                        });
                    }
                });
                menu.addItem(&item);
                Some(menu)
            });
        }

        row
    }
}

// ---------------------------------------------------------------------------
// Local UI Helpers
// ---------------------------------------------------------------------------

fn clear_subviews(view: &NSView) {
    let subviews = view.subviews();
    let count = subviews.count();
    let mut to_remove: Vec<Retained<NSView>> = Vec::with_capacity(count);
    for i in 0..count {
        to_remove.push(subviews.objectAtIndex(i));
    }
    for sub in to_remove {
        sub.removeFromSuperview();
    }
}

fn add_full_width(stack: &NSStackView, view: &NSView) {
    stack.addArrangedSubview(view);
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
        view.leadingAnchor().constraintEqualToAnchor(&stack.leadingAnchor()),
        view.trailingAnchor().constraintEqualToAnchor(&stack.trailingAnchor()),
    ]));
}

/// Build a full-width CrossOver-style inspector action row with an independently
/// tinted SF Symbol (`color_system_blue()` for normal actions, `color_system_red()`
/// for destructive actions, `color_tertiary_label()` when disabled) and crisp label text.
fn make_inspector_action_row(
    mtm: MainThreadMarker,
    title: &str,
    symbol_name: &str,
    destructive: bool,
    enabled: bool,
    on_click: impl Fn() + 'static,
) -> Retained<CxClickableView> {
    let row = CxClickableView::new(mtm);
    row.set_corner_radius(6.0);
    set_fixed_height(&row, 26.0);

    let stack = make_horizontal_stack(mtm, 8.0);

    let icon_tint = if !enabled {
        color_tertiary_label()
    } else if destructive {
        color_system_red()
    } else {
        color_system_blue()
    };

    let icon = NSImageView::initWithFrame(
        NSImageView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(16.0, 16.0)),
    );
    icon.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    if let Some(img) = sf_symbol(symbol_name, 14.0, weight_medium()) {
        icon.setImage(Some(&img));
    }
    icon.setContentTintColor(Some(&icon_tint));
    set_fixed_size(&icon, 16.0, 16.0);

    let text_color = if enabled {
        color_label()
    } else {
        color_tertiary_label()
    };
    let label = make_label(mtm, title, 13.0, weight_regular(), &text_color);
    label.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    stack.addArrangedSubview(&icon);
    stack.addArrangedSubview(&label);

    row.addSubview(&stack);
    pin_edges(&stack, &row, edge_insets(0.0, 6.0, 0.0, 6.0));

    if enabled {
        row.set_on_click(on_click);
    } else {
        row.set_hover_enabled(false);
    }

    row
}

fn make_link_button(
    mtm: MainThreadMarker,
    title: &str,
    bag: &RetainBag,
    on_click: impl Fn() + 'static,
) -> Retained<NSButton> {
    let btn = NSButton::initWithFrame(
        NSButton::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(90.0, 20.0)),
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
    bag.bind_menu_item(&item, on_click);
    item
}

fn make_switch(mtm: MainThreadMarker, on: bool) -> Retained<NSSwitch> {
    let sw = NSSwitch::initWithFrame(
        NSSwitch::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(38.0, 22.0)),
    );
    sw.setControlSize(NSControlSize::Mini);
    sw.setState(if on {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    sw.setTranslatesAutoresizingMaskIntoConstraints(false);
    sw
}

fn revert_switch(sw: &NSSwitch, attempted_enabled: bool) {
    sw.setState(if attempted_enabled {
        NSControlStateValueOff
    } else {
        NSControlStateValueOn
    });
}

fn make_setting_row(
    mtm: MainThreadMarker,
    label_text: &str,
    control: &NSView,
    enabled: bool,
    tooltip: Option<&str>,
) -> Retained<NSStackView> {
    let row = make_horizontal_stack(mtm, 8.0);
    let label_color = if enabled {
        color_label()
    } else {
        color_secondary_label()
    };
    let lbl = make_label(mtm, label_text, 12.5, weight_regular(), &label_color);
    lbl.setContentCompressionResistancePriority_forOrientation(
        400.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    if let Some(tip) = tooltip {
        let tip_ns = ns_str(tip);
        lbl.setToolTip(Some(&tip_ns));
        row.setToolTip(Some(&tip_ns));
    }

    let spacer = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(4.0, 1.0)),
    );
    spacer.setTranslatesAutoresizingMaskIntoConstraints(false);
    spacer.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);

    row.addArrangedSubview(&lbl);
    row.addArrangedSubview(&spacer);
    row.addArrangedSubview(control);

    let min_h = row.heightAnchor().constraintGreaterThanOrEqualToConstant(24.0);
    min_h.setActive(true);
    row
}

fn confirm_reboot_setting(
    mtm: MainThreadMarker,
    message: &str,
    informative: &str,
    confirm_button: &str,
) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&ns_str(message));
    alert.setInformativeText(&ns_str(informative));
    alert.addButtonWithTitle(&ns_str(confirm_button));
    alert.addButtonWithTitle(&ns_str("Cancel"));
    alert.runModal() == NSAlertFirstButtonReturn
}
