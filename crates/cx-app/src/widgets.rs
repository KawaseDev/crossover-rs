#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{
    define_class, msg_send, sel, AnyThread, ClassType, DefinedClass, MainThreadOnly, Message,
};
use objc2_app_kit::{
    NSBezelStyle, NSBezierPath, NSBorderType, NSButton, NSButtonType, NSCellImagePosition,
    NSColor, NSControl, NSControlStateValueOff, NSControlStateValueOn,
    NSControlTextEditingDelegate, NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSEvent,
    NSImageScaling, NSImageView, NSLayoutConstraint, NSMenu, NSMenuItem,
    NSPasteboardReadingOptionKey, NSPasteboardTypeFileURL, NSPasteboardURLReadingFileURLsOnlyKey,
    NSPopUpButton, NSScrollView, NSSearchField, NSSearchFieldDelegate, NSStackView, NSSwitch,
    NSTextAlignment, NSTextField, NSTextFieldDelegate, NSTrackingArea, NSTrackingAreaOptions,
    NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSDictionary, NSNotification, NSNumber, NSObject, NSObjectProtocol,
    NSPoint, NSRect, NSSize, NSURL,
};

use crate::theme::{
    color_control_accent, color_hover_highlight, color_label, color_secondary_label,
    color_selection_pill, color_system_red, color_system_yellow, color_tertiary_label, edge_insets,
    font_system, make_horizontal_stack, make_section_header, make_vertical_stack, ns_str,
    pin_edges, set_fixed_height, set_fixed_size, sf_symbol, weight_medium, weight_regular,
    weight_semibold,
};

// ---------------------------------------------------------------------------
// RetainBag: keeps ObjC action targets / delegates alive with their owning view
// ---------------------------------------------------------------------------

/// Holds retained Objective-C helper objects (action targets, delegates, etc.)
/// so they stay alive as long as the owning view/controller and are cleanly
/// released when rebuilding or tearing down UI.
#[derive(Default)]
pub struct RetainBag(RefCell<Vec<Retained<AnyObject>>>);

impl RetainBag {
    pub fn new() -> Self {
        Self(RefCell::new(Vec::new()))
    }

    /// Store any retained Objective-C object in the bag.
    pub fn push<T: Message + 'static>(&self, obj: Retained<T>) {
        // SAFETY: Every Objective-C object (`Message`) is layout-compatible with `AnyObject`.
        let erased: Retained<AnyObject> = unsafe { Retained::cast_unchecked(obj) };
        self.0.borrow_mut().push(erased);
    }

    /// Drop all retained objects currently stored in the bag.
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }

    /// Convenience: bind a button click callback and retain its target in this bag.
    pub fn bind_button(&self, button: &NSButton, f: impl Fn() + 'static) {
        let target = bind_button(button, f);
        self.push(target);
    }

    /// Convenience: bind a checkbox (`NSButton` switch) callback and retain its target.
    pub fn bind_checkbox(&self, button: &NSButton, f: impl Fn(bool) + 'static) {
        let target = bind_checkbox(button, f);
        self.push(target);
    }

    /// Convenience: bind an `NSSwitch` callback and retain its target in this bag.
    pub fn bind_switch(&self, sw: &NSSwitch, f: impl Fn(bool) + 'static) {
        let target = bind_switch(sw, f);
        self.push(target);
    }

    /// Convenience: bind an `NSPopUpButton` selection callback and retain its target.
    pub fn bind_popup(&self, popup: &NSPopUpButton, f: impl Fn(isize) + 'static) {
        let target = bind_popup(popup, f);
        self.push(target);
    }

    /// Convenience: bind an `NSMenuItem` callback and retain its target in this bag.
    pub fn bind_menu_item(&self, item: &NSMenuItem, f: impl Fn() + 'static) {
        let target = bind_menu_item(item, f);
        self.push(target);
    }
}

// ---------------------------------------------------------------------------
// CxActionTarget & CxObjectActionTarget
// ---------------------------------------------------------------------------

pub struct CxActionTargetIvars {
    callback: RefCell<Box<dyn Fn()>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CxActionTargetIvars]
    pub struct CxActionTarget;

    impl CxActionTarget {
        #[unsafe(method(invoke:))]
        fn invoke(&self, _sender: Option<&AnyObject>) {
            // Retain self across the callback in case the callback rebuilds UI
            // and clears the RetainBag holding this target.
            let _keep_alive = self.retain();
            if let Ok(cb) = self.ivars().callback.try_borrow() {
                cb();
            }
        }
    }

    unsafe impl NSObjectProtocol for CxActionTarget {}
);

impl CxActionTarget {
    pub fn new(mtm: MainThreadMarker, f: impl Fn() + 'static) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CxActionTargetIvars {
            callback: RefCell::new(Box::new(f)),
        });
        unsafe { msg_send![super(this), init] }
    }
}

pub struct CxObjectActionTargetIvars {
    callback: RefCell<Box<dyn Fn(&AnyObject)>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CxObjectActionTargetIvars]
    pub struct CxObjectActionTarget;

    impl CxObjectActionTarget {
        #[unsafe(method(invoke:))]
        fn invoke(&self, sender: Option<&AnyObject>) {
            let _keep_alive = self.retain();
            if let Some(sender) = sender {
                if let Ok(cb) = self.ivars().callback.try_borrow() {
                    cb(sender);
                }
            }
        }
    }

    unsafe impl NSObjectProtocol for CxObjectActionTarget {}
);

impl CxObjectActionTarget {
    pub fn new(mtm: MainThreadMarker, f: impl Fn(&AnyObject) + 'static) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CxObjectActionTargetIvars {
            callback: RefCell::new(Box::new(f)),
        });
        unsafe { msg_send![super(this), init] }
    }
}

/// Bind an `NSButton` to a closure. The caller MUST retain the returned target
/// (e.g., via `RetainBag::push`) for as long as the button can fire.
pub fn bind_button(button: &NSButton, f: impl Fn() + 'static) -> Retained<CxActionTarget> {
    let target = CxActionTarget::new(button.mtm(), f);
    unsafe {
        button.setTarget(Some(&target));
        button.setAction(Some(sel!(invoke:)));
    }
    target
}

/// Bind a checkbox `NSButton` to a closure receiving the new checked `bool` state.
pub fn bind_checkbox(
    button: &NSButton,
    f: impl Fn(bool) + 'static,
) -> Retained<CxObjectActionTarget> {
    let target = CxObjectActionTarget::new(button.mtm(), move |sender| {
        if let Some(btn) = sender.downcast_ref::<NSButton>() {
            f(btn.state() == NSControlStateValueOn);
        }
    });
    unsafe {
        button.setTarget(Some(&target));
        button.setAction(Some(sel!(invoke:)));
    }
    target
}

/// Bind an `NSSwitch` to a closure receiving the new `bool` on/off state.
pub fn bind_switch(sw: &NSSwitch, f: impl Fn(bool) + 'static) -> Retained<CxObjectActionTarget> {
    let target = CxObjectActionTarget::new(sw.mtm(), move |sender| {
        if let Some(switch) = sender.downcast_ref::<NSSwitch>() {
            f(switch.state() == NSControlStateValueOn);
        }
    });
    unsafe {
        sw.setTarget(Some(&target));
        sw.setAction(Some(sel!(invoke:)));
    }
    target
}

/// Bind an `NSPopUpButton` to a closure receiving the selected item index (`isize`).
pub fn bind_popup(
    popup: &NSPopUpButton,
    f: impl Fn(isize) + 'static,
) -> Retained<CxObjectActionTarget> {
    let target = CxObjectActionTarget::new(popup.mtm(), move |sender| {
        if let Some(pop) = sender.downcast_ref::<NSPopUpButton>() {
            f(pop.indexOfSelectedItem());
        }
    });
    unsafe {
        popup.setTarget(Some(&target));
        popup.setAction(Some(sel!(invoke:)));
    }
    target
}

/// Bind an `NSMenuItem` to a closure. The caller MUST retain the returned target.
pub fn bind_menu_item(item: &NSMenuItem, f: impl Fn() + 'static) -> Retained<CxActionTarget> {
    let target = CxActionTarget::new(item.mtm(), f);
    unsafe {
        item.setTarget(Some(&target));
        item.setAction(Some(sel!(invoke:)));
    }
    target
}

// ---------------------------------------------------------------------------
// CxFlippedView: top-to-bottom NSView with optional rounded background fill
// ---------------------------------------------------------------------------

pub struct CxFlippedViewIvars {
    background_color: RefCell<Option<Retained<NSColor>>>,
    corner_radius: Cell<f64>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CxFlippedViewIvars]
    pub struct CxFlippedView;

    impl CxFlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            if let Some(color) = self.ivars().background_color.borrow().as_ref() {
                color.setFill();
                let radius = self.ivars().corner_radius.get();
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    self.bounds(),
                    radius,
                    radius,
                );
                path.fill();
            }
        }
    }

    unsafe impl NSObjectProtocol for CxFlippedView {}
);

impl CxFlippedView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        Self::with_frame(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
        )
    }

    pub fn with_frame(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CxFlippedViewIvars {
            background_color: RefCell::new(None),
            corner_radius: Cell::new(0.0),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        view
    }

    pub fn set_background_color(&self, color: Option<Retained<NSColor>>) {
        *self.ivars().background_color.borrow_mut() = color;
        self.setNeedsDisplay(true);
    }

    pub fn set_corner_radius(&self, radius: f64) {
        self.ivars().corner_radius.set(radius);
        self.setNeedsDisplay(true);
    }
}

// ---------------------------------------------------------------------------
// CxClickableView: flipped NSView with hover, selection, single/double click,
// and dynamic right-click context menus
// ---------------------------------------------------------------------------

type ContextMenuBuilder = Box<dyn Fn(MainThreadMarker, &RetainBag) -> Option<Retained<NSMenu>>>;

pub struct CxClickableViewIvars {
    on_click: RefCell<Option<Box<dyn Fn()>>>,
    on_double_click: RefCell<Option<Box<dyn Fn()>>>,
    on_context_menu: RefCell<Option<ContextMenuBuilder>>,
    context_menu_bag: RetainBag,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    hovered: Cell<bool>,
    selected: Cell<bool>,
    hover_enabled: Cell<bool>,
    corner_radius: Cell<f64>,
    selection_color: RefCell<Option<Retained<NSColor>>>,
    hover_color: RefCell<Option<Retained<NSColor>>>,
    background_color: RefCell<Option<Retained<NSColor>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CxClickableViewIvars]
    pub struct CxClickableView;

    impl CxClickableView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let fill = if self.ivars().selected.get() {
                Some(
                    self.ivars()
                        .selection_color
                        .borrow()
                        .clone()
                        .unwrap_or_else(color_selection_pill),
                )
            } else if self.ivars().hovered.get() && self.ivars().hover_enabled.get() {
                Some(
                    self.ivars()
                        .hover_color
                        .borrow()
                        .clone()
                        .unwrap_or_else(color_hover_highlight),
                )
            } else {
                self.ivars().background_color.borrow().clone()
            };

            if let Some(color) = fill {
                color.setFill();
                let r = self.ivars().corner_radius.get();
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    self.bounds(),
                    r,
                    r,
                );
                path.fill();
            }
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };

            if let Some(old) = self.ivars().tracking_area.borrow_mut().take() {
                self.removeTrackingArea(&old);
            }

            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveInKeyWindow
                | NSTrackingAreaOptions::InVisibleRect;
            let owner: &AnyObject = self;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                    options,
                    Some(owner),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *self.ivars().tracking_area.borrow_mut() = Some(area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            if self.ivars().hover_enabled.get() {
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            if self.ivars().hover_enabled.get() {
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            // Claim the mouse sequence so `mouseUp:` is reliably delivered to this view.
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let _keep_alive = self.retain();
            let loc = self.convertPoint_fromView(event.locationInWindow(), None);
            let b = self.bounds();
            let inside = loc.x >= b.origin.x
                && loc.x <= b.origin.x + b.size.width
                && loc.y >= b.origin.y
                && loc.y <= b.origin.y + b.size.height;
            if !inside {
                return;
            }

            if event.clickCount() >= 2 {
                if let Ok(dbl) = self.ivars().on_double_click.try_borrow() {
                    if let Some(cb) = dbl.as_ref() {
                        cb();
                        return;
                    }
                }
            }

            if let Ok(click) = self.ivars().on_click.try_borrow() {
                if let Some(cb) = click.as_ref() {
                    cb();
                }
            }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), rightMouseDown: event] };
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            let _keep_alive = self.retain();
            let custom = self
                .ivars()
                .on_context_menu
                .try_borrow()
                .ok()
                .and_then(|builder_opt| {
                    builder_opt.as_ref().map(|builder| {
                        self.ivars().context_menu_bag.clear();
                        builder(self.mtm(), &self.ivars().context_menu_bag)
                    })
                });
            match custom {
                Some(menu) => menu,
                None => unsafe { msg_send![super(self), menuForEvent: event] },
            }
        }
    }

    unsafe impl NSObjectProtocol for CxClickableView {}
);

impl CxClickableView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        Self::with_frame(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
        )
    }

    pub fn with_frame(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CxClickableViewIvars {
            on_click: RefCell::new(None),
            on_double_click: RefCell::new(None),
            on_context_menu: RefCell::new(None),
            context_menu_bag: RetainBag::new(),
            tracking_area: RefCell::new(None),
            hovered: Cell::new(false),
            selected: Cell::new(false),
            hover_enabled: Cell::new(true),
            corner_radius: Cell::new(6.0),
            selection_color: RefCell::new(None),
            hover_color: RefCell::new(None),
            background_color: RefCell::new(None),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        view
    }

    pub fn set_on_click(&self, f: impl Fn() + 'static) {
        *self.ivars().on_click.borrow_mut() = Some(Box::new(f));
    }

    pub fn set_on_double_click(&self, f: impl Fn() + 'static) {
        *self.ivars().on_double_click.borrow_mut() = Some(Box::new(f));
    }

    /// Provide a closure that builds an `NSMenu` on right-click (or Ctrl-click).
    /// Any `NSMenuItem` targets pushed into the provided `&RetainBag` remain alive
    /// until the next context menu is opened or the view is dropped.
    pub fn set_context_menu_builder(
        &self,
        f: impl Fn(MainThreadMarker, &RetainBag) -> Option<Retained<NSMenu>> + 'static,
    ) {
        *self.ivars().on_context_menu.borrow_mut() = Some(Box::new(f));
    }

    pub fn set_selected(&self, selected: bool) {
        if self.ivars().selected.get() != selected {
            self.ivars().selected.set(selected);
            self.setNeedsDisplay(true);
        }
    }

    pub fn is_selected(&self) -> bool {
        self.ivars().selected.get()
    }

    pub fn set_hover_enabled(&self, enabled: bool) {
        self.ivars().hover_enabled.set(enabled);
        self.setNeedsDisplay(true);
    }

    pub fn set_corner_radius(&self, radius: f64) {
        self.ivars().corner_radius.set(radius);
        self.setNeedsDisplay(true);
    }

    pub fn set_selection_color(&self, color: Option<Retained<NSColor>>) {
        *self.ivars().selection_color.borrow_mut() = color;
        self.setNeedsDisplay(true);
    }

    pub fn set_hover_color(&self, color: Option<Retained<NSColor>>) {
        *self.ivars().hover_color.borrow_mut() = color;
        self.setNeedsDisplay(true);
    }

    pub fn set_background_color(&self, color: Option<Retained<NSColor>>) {
        *self.ivars().background_color.borrow_mut() = color;
        self.setNeedsDisplay(true);
    }
}

// ---------------------------------------------------------------------------
// CxDragView: native AppKit file drag-and-drop container (CXDragView port)
// ---------------------------------------------------------------------------

pub struct CxDragViewIvars {
    on_drop: RefCell<Option<Box<dyn Fn(Vec<PathBuf>)>>>,
    is_drag_over: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CxDragViewIvars]
    pub struct CxDragView;

    impl CxDragView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            if self.ivars().is_drag_over.get() {
                let accent = color_control_accent();
                let bounds = self.bounds();
                let inset = 1.5_f64;
                let rect = if bounds.size.width > inset * 2.0 && bounds.size.height > inset * 2.0 {
                    NSRect::new(
                        NSPoint::new(bounds.origin.x + inset, bounds.origin.y + inset),
                        NSSize::new(
                            bounds.size.width - inset * 2.0,
                            bounds.size.height - inset * 2.0,
                        ),
                    )
                } else {
                    bounds
                };

                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, 8.0, 8.0);
                accent.colorWithAlphaComponent(0.06).setFill();
                path.fill();
                accent.setStroke();
                path.setLineWidth(2.5);
                path.stroke();
            }
        }
    }

    unsafe impl NSObjectProtocol for CxDragView {}

    unsafe impl NSDraggingDestination for CxDragView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if !extract_file_urls(sender).is_empty() {
                self.ivars().is_drag_over.set(true);
                self.setNeedsDisplay(true);
                NSDragOperation::Copy
            } else {
                NSDragOperation::None
            }
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if !extract_file_urls(sender).is_empty() {
                NSDragOperation::Copy
            } else {
                NSDragOperation::None
            }
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _sender: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            if self.ivars().is_drag_over.replace(false) {
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(draggingEnded:))]
        fn dragging_ended(&self, _sender: &ProtocolObject<dyn NSDraggingInfo>) {
            if self.ivars().is_drag_over.replace(false) {
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let _keep_alive = self.retain();
            self.ivars().is_drag_over.set(false);
            self.setNeedsDisplay(true);

            let paths = extract_file_urls(sender);
            if paths.is_empty() {
                false
            } else {
                if let Ok(cb_opt) = self.ivars().on_drop.try_borrow() {
                    if let Some(cb) = cb_opt.as_ref() {
                        cb(paths);
                    }
                }
                true
            }
        }
    }
);

fn extract_file_urls(sender: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<PathBuf> {
    let pasteboard = sender.draggingPasteboard();
    let classes = NSArray::from_slice(&[NSURL::class()]);
    let file_urls_only = NSNumber::numberWithBool(true);
    let value: &AnyObject = &file_urls_only;
    let options: Retained<NSDictionary<NSPasteboardReadingOptionKey, AnyObject>> =
        NSDictionary::from_slices(
            &[unsafe { NSPasteboardURLReadingFileURLsOnlyKey }],
            &[value],
        );

    let Some(objects) = (unsafe {
        pasteboard.readObjectsForClasses_options(&classes, Some(&options))
    }) else {
        return Vec::new();
    };

    let mut paths = Vec::new();
    for obj in objects {
        if let Some(url) = obj.downcast_ref::<NSURL>() {
            if url.isFileURL() {
                let resolved = url.filePathURL();
                let target_url = resolved.as_deref().unwrap_or(url);
                if let Some(path) = target_url.path() {
                    let s = path.to_string();
                    if !s.is_empty() {
                        paths.push(PathBuf::from(s));
                    }
                }
            }
        }
    }
    paths
}

impl CxDragView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        Self::with_frame(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
        )
    }

    pub fn with_frame(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CxDragViewIvars {
            on_drop: RefCell::new(None),
            is_drag_over: Cell::new(false),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        let dragged_types = NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]);
        view.registerForDraggedTypes(&dragged_types);
        view
    }

    pub fn set_on_drop(&self, f: impl Fn(Vec<PathBuf>) + 'static) {
        *self.ivars().on_drop.borrow_mut() = Some(Box::new(f));
    }
}

// ---------------------------------------------------------------------------
// CxTextFieldDelegate: handles NSTextField & NSSearchField editing callbacks
// ---------------------------------------------------------------------------

pub struct CxTextFieldDelegateIvars {
    on_change: RefCell<Option<Box<dyn Fn(String)>>>,
    on_end_editing: RefCell<Option<Box<dyn Fn(String)>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CxTextFieldDelegateIvars]
    pub struct CxTextFieldDelegate;

    unsafe impl NSObjectProtocol for CxTextFieldDelegate {}

    unsafe impl NSControlTextEditingDelegate for CxTextFieldDelegate {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, obj: &NSNotification) {
            let _keep_alive = self.retain();
            if let Some(text) = extract_control_string(obj) {
                if let Ok(cb_opt) = self.ivars().on_change.try_borrow() {
                    if let Some(cb) = cb_opt.as_ref() {
                        cb(text);
                    }
                }
            }
        }

        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_text_did_end_editing(&self, obj: &NSNotification) {
            let _keep_alive = self.retain();
            if let Some(text) = extract_control_string(obj) {
                if let Ok(cb_opt) = self.ivars().on_end_editing.try_borrow() {
                    if let Some(cb) = cb_opt.as_ref() {
                        cb(text);
                    }
                }
            }
        }
    }

    unsafe impl NSTextFieldDelegate for CxTextFieldDelegate {}

    unsafe impl NSSearchFieldDelegate for CxTextFieldDelegate {}
);

fn extract_control_string(notification: &NSNotification) -> Option<String> {
    let obj = notification.object()?;
    let control = obj.downcast_ref::<NSControl>()?;
    Some(control.stringValue().to_string())
}

impl CxTextFieldDelegate {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        Self::with_callbacks(mtm, None, None)
    }

    pub fn on_change(mtm: MainThreadMarker, f: impl Fn(String) + 'static) -> Retained<Self> {
        Self::with_callbacks(mtm, Some(Box::new(f)), None)
    }

    pub fn on_end_editing(mtm: MainThreadMarker, f: impl Fn(String) + 'static) -> Retained<Self> {
        Self::with_callbacks(mtm, None, Some(Box::new(f)))
    }

    pub fn with_callbacks(
        mtm: MainThreadMarker,
        on_change: Option<Box<dyn Fn(String)>>,
        on_end_editing: Option<Box<dyn Fn(String)>>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CxTextFieldDelegateIvars {
            on_change: RefCell::new(on_change),
            on_end_editing: RefCell::new(on_end_editing),
        });
        unsafe { msg_send![super(this), init] }
    }

    pub fn attach_to_text_field(&self, field: &NSTextField) {
        let proto: &ProtocolObject<dyn NSTextFieldDelegate> = ProtocolObject::from_ref(self);
        unsafe {
            field.setDelegate(Some(proto));
        }
    }

    pub fn attach_to_search_field(&self, field: &NSSearchField) {
        let proto: &ProtocolObject<dyn NSSearchFieldDelegate> = ProtocolObject::from_ref(self);
        unsafe {
            field.setDelegate(Some(proto));
        }
    }
}

// ---------------------------------------------------------------------------
// CxDisclosureSection: collapsible CrossOver inspector section
// ---------------------------------------------------------------------------

/// Collapsible inspector section matching CrossOver's `CXDisclosureView`
/// (`BOTTLE ACTIONS`, `ADVANCED SETTINGS`, `CONTROL PANELS`, `BOTTLE DETAILS`).
pub struct CxDisclosureSection {
    pub root: Retained<NSStackView>,
    pub header: Retained<CxClickableView>,
    pub chevron: Retained<NSImageView>,
    pub title_label: Retained<NSTextField>,
    pub content: Retained<NSStackView>,
    expanded: Rc<Cell<bool>>,
}

impl CxDisclosureSection {
    pub fn new(
        mtm: MainThreadMarker,
        title: &str,
        initially_expanded: bool,
        on_toggle: impl Fn(bool) + 'static,
    ) -> Self {
        let root = make_vertical_stack(mtm, 6.0);

        let header = CxClickableView::new(mtm);
        header.set_corner_radius(4.0);
        set_fixed_height(&header, 24.0);

        let header_row = make_horizontal_stack(mtm, 5.0);
        let chevron_name = if initially_expanded {
            "chevron.down"
        } else {
            "chevron.right"
        };
        let chevron = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(12.0, 12.0)),
        );
        chevron.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        chevron.setContentTintColor(Some(&color_secondary_label()));
        if let Some(img) = sf_symbol(chevron_name, 10.0, weight_semibold()) {
            chevron.setImage(Some(&img));
        }
        set_fixed_size(&chevron, 12.0, 12.0);

        let title_label = make_section_header(mtm, title);

        header_row.addArrangedSubview(&chevron);
        header_row.addArrangedSubview(&title_label);
        header.addSubview(&header_row);
        pin_edges(&header_row, &header, edge_insets(0.0, 4.0, 0.0, 4.0));

        let content = make_vertical_stack(mtm, 4.0);
        content.setHidden(!initially_expanded);

        root.addArrangedSubview(&header);
        root.addArrangedSubview(&content);

        // Make header and content stretch across the full width of the disclosure section.
        let c1 = header.leadingAnchor().constraintEqualToAnchor(&root.leadingAnchor());
        let c2 = header
            .trailingAnchor()
            .constraintEqualToAnchor(&root.trailingAnchor());
        let c3 = content
            .leadingAnchor()
            .constraintEqualToAnchor(&root.leadingAnchor());
        let c4 = content
            .trailingAnchor()
            .constraintEqualToAnchor(&root.trailingAnchor());
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[c1, c2, c3, c4]));

        let expanded = Rc::new(Cell::new(initially_expanded));
        let expanded_cb = Rc::clone(&expanded);
        let chevron_cb = chevron.clone();
        let content_cb = content.clone();

        header.set_on_click(move || {
            let next = !expanded_cb.get();
            expanded_cb.set(next);
            content_cb.setHidden(!next);
            let sym = if next { "chevron.down" } else { "chevron.right" };
            if let Some(img) = sf_symbol(sym, 10.0, weight_semibold()) {
                chevron_cb.setImage(Some(&img));
            }
            on_toggle(next);
        });

        Self {
            root,
            header,
            chevron,
            title_label,
            content,
            expanded,
        }
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded.get()
    }

    pub fn set_expanded(&self, expanded: bool) {
        self.expanded.set(expanded);
        self.content.setHidden(!expanded);
        let sym = if expanded {
            "chevron.down"
        } else {
            "chevron.right"
        };
        if let Some(img) = sf_symbol(sym, 10.0, weight_semibold()) {
            self.chevron.setImage(Some(&img));
        }
    }

    pub fn add_view(&self, view: &NSView) {
        self.content.addArrangedSubview(view);
    }
}

// ---------------------------------------------------------------------------
// Flat Action Button (`CXFlatButton` equivalent)
// ---------------------------------------------------------------------------

/// Build a full-width, left-aligned flat action button with an SF Symbol icon,
/// matching CrossOver's `CXFlatButton` inspector actions.
pub fn make_flat_action_button(
    mtm: MainThreadMarker,
    title: &str,
    symbol_name: &str,
    destructive: bool,
    bag: &RetainBag,
    on_click: impl Fn() + 'static,
) -> Retained<NSButton> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(200.0, 26.0));
    let btn = NSButton::initWithFrame(NSButton::alloc(mtm), rect);
    btn.setButtonType(NSButtonType::MomentaryPushIn);
    btn.setBezelStyle(NSBezelStyle::AccessoryBarAction);
    btn.setBordered(false);
    btn.setTitle(&ns_str(title));
    btn.setFont(Some(&font_system(13.0)));
    btn.setAlignment(NSTextAlignment::Left);
    btn.setImagePosition(NSCellImagePosition::ImageLeading);
    btn.setImageHugsTitle(true);
    btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    set_fixed_height(&btn, 26.0);

    if let Some(img) = sf_symbol(symbol_name, 14.0, weight_medium()) {
        btn.setImage(Some(&img));
    }

    if destructive {
        btn.setContentTintColor(Some(&color_system_red()));
    } else {
        btn.setContentTintColor(Some(&color_label()));
    }

    bag.bind_button(&btn, on_click);
    btn
}

// ---------------------------------------------------------------------------
// Star Rating View (1..=5 stars)
// ---------------------------------------------------------------------------

/// Build a 5-star rating view (`star.fill` tinted yellow for filled stars,
/// `star` tinted tertiary label color for empty stars).
pub fn make_star_rating_view(mtm: MainThreadMarker, rating: u8) -> Retained<NSStackView> {
    let stack = make_horizontal_stack(mtm, 2.0);
    let clamped = rating.min(5);
    let filled_img = sf_symbol("star.fill", 12.0, weight_regular());
    let empty_img = sf_symbol("star", 12.0, weight_regular());
    let yellow = color_system_yellow();
    let muted = color_tertiary_label();

    for i in 0..5u8 {
        let iv = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(13.0, 13.0)),
        );
        iv.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        if i < clamped {
            if let Some(ref img) = filled_img {
                iv.setImage(Some(img));
            }
            iv.setContentTintColor(Some(&yellow));
        } else {
            if let Some(ref img) = empty_img {
                iv.setImage(Some(img));
            }
            iv.setContentTintColor(Some(&muted));
        }
        set_fixed_size(&iv, 13.0, 13.0);
        stack.addArrangedSubview(&iv);
    }

    stack
}

// ---------------------------------------------------------------------------
// Scroll View Builder
// ---------------------------------------------------------------------------

/// Build a clean, borderless vertical `NSScrollView` with transparent background
/// and auto-hiding vertical scroller. Pins `document_view`'s top/leading/trailing
/// edges to the scroll view's clip view so Auto Layout document views size to width.
pub fn make_scroll_view(mtm: MainThreadMarker, document_view: &NSView) -> Retained<NSScrollView> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 100.0));
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect);
    scroll.setBorderType(NSBorderType::NoBorder);
    scroll.setDrawsBackground(false);
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(false);
    scroll.setAutohidesScrollers(true);
    scroll.setTranslatesAutoresizingMaskIntoConstraints(false);

    document_view.setTranslatesAutoresizingMaskIntoConstraints(false);
    scroll.setDocumentView(Some(document_view));

    let clip = scroll.contentView();
    let c_top = document_view
        .topAnchor()
        .constraintEqualToAnchor(&clip.topAnchor());
    let c_lead = document_view
        .leadingAnchor()
        .constraintEqualToAnchor(&clip.leadingAnchor());
    let c_trail = document_view
        .trailingAnchor()
        .constraintEqualToAnchor(&clip.trailingAnchor());
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
        c_top, c_lead, c_trail,
    ]));

    scroll
}

/// Helper to create a standard bordered `NSButton` push button bound via `RetainBag`.
pub fn make_push_button(
    mtm: MainThreadMarker,
    title: &str,
    bag: &RetainBag,
    on_click: impl Fn() + 'static,
) -> Retained<NSButton> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 28.0));
    let btn = NSButton::initWithFrame(NSButton::alloc(mtm), rect);
    btn.setButtonType(NSButtonType::MomentaryPushIn);
    btn.setBezelStyle(NSBezelStyle::Push);
    btn.setTitle(&ns_str(title));
    btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    bag.bind_button(&btn, on_click);
    btn
}

/// Helper to create a standard checkbox `NSButton` bound via `RetainBag`.
pub fn make_checkbox(
    mtm: MainThreadMarker,
    title: &str,
    checked: bool,
    bag: &RetainBag,
    on_change: impl Fn(bool) + 'static,
) -> Retained<NSButton> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(180.0, 20.0));
    let btn = NSButton::initWithFrame(NSButton::alloc(mtm), rect);
    btn.setButtonType(NSButtonType::Switch);
    btn.setTitle(&ns_str(title));
    btn.setState(if checked {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    bag.bind_checkbox(&btn, on_change);
    btn
}
