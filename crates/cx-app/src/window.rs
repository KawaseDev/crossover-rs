use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSLayoutConstraint, NSSplitView, NSSplitViewDividerStyle, NSView,
    NSWindow, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize};

use cx_core::EnginePaths;

use crate::bottle_view::BottleView;
use crate::home_view::HomeView;
use crate::install_view::InstallView;
use crate::sidebar::SidebarView;
use crate::state::{ActionDispatcher, AppState, NavigationRoute};
use crate::theme::{color_tertiary_label, make_label, ns_str, pin_edges_zero, weight_medium};

pub struct MainWindow {
    pub window: Retained<NSWindow>,
    pub split_view: Retained<NSSplitView>,
    pub sidebar: SidebarView,
    pub content_host: Retained<NSView>,
    pub home_view: HomeView,
    pub bottle_view: BottleView,
    pub install_view: InstallView,
    active_panel: RefCell<ActivePanel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePanel {
    None,
    Home,
    Bottle,
    Install,
}

impl MainWindow {
    pub fn new(mtm: MainThreadMarker, engine_paths: Option<&EnginePaths>, split_width: f64) -> Self {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1150.0, 800.0));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;

        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&ns_str("CrossOver"));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);
        window.setMinSize(NSSize::new(860.0, 560.0));
        window.setContentMinSize(NSSize::new(860.0, 560.0));
        window.setFrameAutosaveName(&ns_str("MainWindow"));
        let cur = window.frame();
        if cur.size.width < 860.0 || cur.size.height < 560.0 {
            window.setFrame_display(
                NSRect::new(cur.origin, NSSize::new(1150.0, 800.0)),
                false,
            );
            window.center();
        }
        unsafe { window.setReleasedWhenClosed(false) };

        let split_view = NSSplitView::initWithFrame(NSSplitView::alloc(mtm), frame);
        split_view.setVertical(true);
        split_view.setDividerStyle(NSSplitViewDividerStyle::Thin);

        let sidebar = SidebarView::new(mtm, engine_paths);
        let content_host = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(889.0, 800.0)),
        );

        split_view.addArrangedSubview(&sidebar.root);
        split_view.addArrangedSubview(&content_host);
        split_view.setHoldingPriority_forSubviewAtIndex(260.0, 0);
        split_view.setHoldingPriority_forSubviewAtIndex(240.0, 1);

        if let Some(root_content) = window.contentView() {
            root_content.addSubview(&split_view);
            pin_edges_zero(&split_view, &root_content);

            let badge = make_label(
                mtm,
                "made by kawase",
                11.0,
                weight_medium(),
                &color_tertiary_label(),
            );
            root_content.addSubview(&badge);
            NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
                badge
                    .trailingAnchor()
                    .constraintEqualToAnchor_constant(&root_content.trailingAnchor(), -14.0),
                badge
                    .bottomAnchor()
                    .constraintEqualToAnchor_constant(&root_content.bottomAnchor(), -10.0),
            ]));
        }

        let width = split_width.clamp(200.0, 300.0);
        split_view.adjustSubviews();
        split_view.setPosition_ofDividerAtIndex(width, 0);

        let home_view = HomeView::new(mtm);
        let bottle_view = BottleView::new(mtm);
        let install_view = InstallView::new(mtm);

        Self {
            window,
            split_view,
            sidebar,
            content_host,
            home_view,
            bottle_view,
            install_view,
            active_panel: RefCell::new(ActivePanel::None),
        }
    }

    pub fn show(&self) {
        self.window.makeKeyAndOrderFront(None);
    }

    pub fn sync_ui(
        &self,
        mtm: MainThreadMarker,
        state: &AppState,
        dispatch: &ActionDispatcher,
        search_only: bool,
    ) {
        if search_only
            && state.route == NavigationRoute::Install
            && state.install_state.selected_app.is_none()
            && *self.active_panel.borrow() == ActivePanel::Install
        {
            self.install_view.rebuild_results_only(mtm, state, dispatch);
            return;
        }

        self.sidebar.rebuild(mtm, state, dispatch);

        match &state.route {
            NavigationRoute::Home => {
                self.mount_panel(ActivePanel::Home, &self.home_view.root);
                self.home_view.rebuild(mtm, state, dispatch);
            }
            NavigationRoute::Bottle(name) => {
                if let Some(bottle) = state.bottle_by_name(name) {
                    self.mount_panel(ActivePanel::Bottle, &self.bottle_view.root);
                    self.bottle_view.rebuild(mtm, state, bottle, dispatch);
                } else {
                    self.mount_panel(ActivePanel::Home, &self.home_view.root);
                    self.home_view.rebuild(mtm, state, dispatch);
                }
            }
            NavigationRoute::Install => {
                self.mount_panel(ActivePanel::Install, &self.install_view.root);
                self.install_view.rebuild(mtm, state, dispatch);
            }
        }
    }

    pub fn focus_install_search(&self) {
        self.install_view.focus_search();
    }

    fn mount_panel(&self, panel: ActivePanel, view: &NSView) {
        let mut active = self.active_panel.borrow_mut();
        if *active == panel {
            return;
        }
        let subviews = self.content_host.subviews();
        for sv in subviews.iter() {
            sv.removeFromSuperview();
        }
        self.content_host.addSubview(view);
        pin_edges_zero(view, &self.content_host);
        *active = panel;
    }
}
