#![allow(dead_code)]

use std::path::{Path, PathBuf};

use cx_core::EnginePaths;
use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadOnly};
use objc2_app_kit::{
    NSBox, NSBoxType, NSBundleImageExtension, NSColor, NSFont, NSFontWeight, NSFontWeightBold,
    NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSImage,
    NSImageSymbolConfiguration, NSLayoutAttribute, NSLayoutConstraint, NSLineBreakMode,
    NSStackView, NSTextField, NSUserInterfaceLayoutOrientation, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSBundle, NSEdgeInsets, NSPoint, NSRect, NSSize, NSString,
};

// ---------------------------------------------------------------------------
// Strings
// ---------------------------------------------------------------------------

/// Create a retained `NSString` from a Rust `&str`.
pub fn ns_str(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

// ---------------------------------------------------------------------------
// Font Weights & Fonts
// ---------------------------------------------------------------------------

pub fn weight_regular() -> NSFontWeight {
    unsafe { NSFontWeightRegular }
}

pub fn weight_medium() -> NSFontWeight {
    unsafe { NSFontWeightMedium }
}

pub fn weight_semibold() -> NSFontWeight {
    unsafe { NSFontWeightSemibold }
}

pub fn weight_bold() -> NSFontWeight {
    unsafe { NSFontWeightBold }
}

pub fn font_system(size: f64) -> Retained<NSFont> {
    NSFont::systemFontOfSize(size)
}

pub fn font_bold(size: f64) -> Retained<NSFont> {
    NSFont::boldSystemFontOfSize(size)
}

pub fn font_medium(size: f64) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size, weight_medium())
}

pub fn font_semibold(size: f64) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size, weight_semibold())
}

pub fn font_weight(size: f64, weight: NSFontWeight) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size, weight)
}

pub fn font_mono(size: f64) -> Retained<NSFont> {
    NSFont::monospacedSystemFontOfSize_weight(size, weight_regular())
}

pub fn font_caption() -> Retained<NSFont> {
    NSFont::systemFontOfSize(11.0)
}

pub fn font_section_header() -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(11.0, weight_semibold())
}

// ---------------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------------

pub fn color_label() -> Retained<NSColor> {
    NSColor::labelColor()
}

pub fn color_secondary_label() -> Retained<NSColor> {
    NSColor::secondaryLabelColor()
}

pub fn color_tertiary_label() -> Retained<NSColor> {
    NSColor::tertiaryLabelColor()
}

pub fn color_system_red() -> Retained<NSColor> {
    NSColor::systemRedColor()
}

pub fn color_system_yellow() -> Retained<NSColor> {
    NSColor::systemYellowColor()
}

pub fn color_system_orange() -> Retained<NSColor> {
    NSColor::systemOrangeColor()
}

pub fn color_system_green() -> Retained<NSColor> {
    NSColor::systemGreenColor()
}

pub fn color_control_accent() -> Retained<NSColor> {
    NSColor::controlAccentColor()
}

pub fn color_system_blue() -> Retained<NSColor> {
    NSColor::systemBlueColor()
}

pub fn color_link() -> Retained<NSColor> {
    NSColor::linkColor()
}

pub fn color_separator() -> Retained<NSColor> {
    NSColor::separatorColor()
}

pub fn color_text_background() -> Retained<NSColor> {
    NSColor::textBackgroundColor()
}

pub fn color_window_background() -> Retained<NSColor> {
    NSColor::windowBackgroundColor()
}

pub fn color_control_background() -> Retained<NSColor> {
    NSColor::controlBackgroundColor()
}

pub fn color_clear() -> Retained<NSColor> {
    NSColor::clearColor()
}

pub fn color_hover_highlight() -> Retained<NSColor> {
    NSColor::labelColor().colorWithAlphaComponent(0.06)
}

pub fn color_selection_pill() -> Retained<NSColor> {
    NSColor::controlAccentColor().colorWithAlphaComponent(0.18)
}

/// Subtle neutral macOS sidebar selection pill matching real CrossOver 26.3.
pub fn color_sidebar_selection() -> Retained<NSColor> {
    NSColor::labelColor().colorWithAlphaComponent(0.11)
}

// ---------------------------------------------------------------------------
// SF Symbols & Images
// ---------------------------------------------------------------------------

/// Load an SF Symbol configured with the given point size and font weight.
/// Falls back to the unconfigured symbol image if symbol configuration fails,
/// or returns `None` if the symbol name is unavailable on this macOS version.
pub fn sf_symbol(name: &str, point_size: f64, weight: NSFontWeight) -> Option<Retained<NSImage>> {
    let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns_str(name), None)?;
    let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, weight);
    let configured = img.imageWithSymbolConfiguration(&cfg).unwrap_or(img);
    configured.setTemplate(true);
    Some(configured)
}

/// Try loading `name` as an SF Symbol, falling back to `fallback` if unavailable.
pub fn sf_symbol_or_fallback(
    name: &str,
    fallback: &str,
    point_size: f64,
    weight: NSFontWeight,
) -> Option<Retained<NSImage>> {
    sf_symbol(name, point_size, weight).or_else(|| sf_symbol(fallback, point_size, weight))
}

/// Load a raster/vector image (`.icns`, `.png`, `.ico`, `.jpg`, etc.) from disk.
pub fn load_image(path: &Path) -> Option<Retained<NSImage>> {
    if !path.is_file() {
        return None;
    }
    let path_str = path.to_str()?;
    NSImage::initWithContentsOfFile(NSImage::alloc(), &ns_str(path_str))
}

/// Load a named image from `Assets.car` inside our `.app` bundle or the discovered `CrossOver.app`
/// (supports automatic Light & Dark Aqua `@1x`/`@2x` variants such as `welcomeCrossOverIcon`).
pub fn load_named_asset(name: &str, engine: Option<&EnginePaths>) -> Option<Retained<NSImage>> {
    let ns_name = ns_str(name);
    if let Some(img) = NSImage::imageNamed(&ns_name) {
        return Some(img);
    }
    if let Some(eng) = engine {
        if let Some(app_bundle_dir) = eng
            .app_resources
            .as_deref()
            .and_then(|r| r.parent())
            .and_then(|c| c.parent())
        {
            if let Some(path_str) = app_bundle_dir.to_str() {
                if let Some(bundle) = NSBundle::bundleWithPath(&ns_str(path_str)) {
                    if let Some(img) = bundle.imageForResource(&ns_name) {
                        return Some(img);
                    }
                }
            }
        }
    }
    None
}

/// Load the CrossOver application icon (`CrossOver.icns` or `exeIcon.icns`)
/// from the discovered engine bundle, our own app bundle, or `/Applications/CrossOver.app`,
/// falling back to a clean SF Symbol.
pub fn load_crossover_icon(engine: Option<&EnginePaths>) -> Option<Retained<NSImage>> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(eng) = engine {
        if let Some(res) = &eng.app_resources {
            candidates.push(res.join("CrossOver.icns"));
            candidates.push(res.join("exeIcon.icns"));
        }
        candidates.push(eng.cx_root.join("share/icons/hicolor/256x256/apps/crossover.png"));
        candidates.push(eng.cx_root.join("share/crossover/images/crossover.png"));
    }

    if let Some(bundle_res) = NSBundle::mainBundle().resourcePath() {
        let base = PathBuf::from(bundle_res.to_string());
        candidates.push(base.join("CrossOver.icns"));
        candidates.push(base.join("exeIcon.icns"));
    }

    candidates.push(PathBuf::from(
        "/Applications/CrossOver.app/Contents/Resources/CrossOver.icns",
    ));
    candidates.push(PathBuf::from(
        "/Applications/CrossOver.app/Contents/Resources/exeIcon.icns",
    ));

    for path in candidates {
        if let Some(img) = load_image(&path) {
            return Some(img);
        }
    }

    sf_symbol_or_fallback("cube.box.fill", "app.fill", 48.0, weight_regular())
}

/// Load the default Windows executable icon (`exeIcon.icns`), falling back to
/// the CrossOver icon or an SF Symbol.
pub fn load_exe_icon(engine: Option<&EnginePaths>) -> Option<Retained<NSImage>> {
    if let Some(eng) = engine {
        if let Some(res) = &eng.app_resources {
            if let Some(img) = load_image(&res.join("exeIcon.icns")) {
                return Some(img);
            }
        }
    }
    if let Some(img) = load_image(Path::new(
        "/Applications/CrossOver.app/Contents/Resources/exeIcon.icns",
    )) {
        return Some(img);
    }
    load_crossover_icon(engine)
}

// ---------------------------------------------------------------------------
// Auto Layout & Standard View Builders
// ---------------------------------------------------------------------------

/// Create `NSEdgeInsets` ergonomically.
pub fn edge_insets(top: f64, left: f64, bottom: f64, right: f64) -> NSEdgeInsets {
    NSEdgeInsets {
        top,
        left,
        bottom,
        right,
    }
}

/// Pin all four edges of `child` to `parent` with the specified `insets`.
/// Assumes `child` has already been added as a subview of `parent`.
pub fn pin_edges(child: &NSView, parent: &NSView, insets: NSEdgeInsets) {
    child.setTranslatesAutoresizingMaskIntoConstraints(false);
    let c_top = child
        .topAnchor()
        .constraintEqualToAnchor_constant(&parent.topAnchor(), insets.top);
    let c_lead = child
        .leadingAnchor()
        .constraintEqualToAnchor_constant(&parent.leadingAnchor(), insets.left);
    let c_trail = child
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&parent.trailingAnchor(), -insets.right);
    let c_bot = child
        .bottomAnchor()
        .constraintEqualToAnchor_constant(&parent.bottomAnchor(), -insets.bottom);
    let constraints = NSArray::from_retained_slice(&[c_top, c_lead, c_trail, c_bot]);
    NSLayoutConstraint::activateConstraints(&constraints);
}

/// Pin all four edges of `child` to `parent` with zero insets.
pub fn pin_edges_zero(child: &NSView, parent: &NSView) {
    pin_edges(child, parent, edge_insets(0.0, 0.0, 0.0, 0.0));
}

/// Constrain a view to a fixed width and height.
pub fn set_fixed_size(view: &NSView, width: f64, height: f64) {
    view.setTranslatesAutoresizingMaskIntoConstraints(false);
    let cw = view.widthAnchor().constraintEqualToConstant(width);
    let ch = view.heightAnchor().constraintEqualToConstant(height);
    let constraints = NSArray::from_retained_slice(&[cw, ch]);
    NSLayoutConstraint::activateConstraints(&constraints);
}

/// Constrain a view to a fixed width.
pub fn set_fixed_width(view: &NSView, width: f64) {
    view.setTranslatesAutoresizingMaskIntoConstraints(false);
    view.widthAnchor()
        .constraintEqualToConstant(width)
        .setActive(true);
}

/// Constrain a view to a fixed height.
pub fn set_fixed_height(view: &NSView, height: f64) {
    view.setTranslatesAutoresizingMaskIntoConstraints(false);
    view.heightAnchor()
        .constraintEqualToConstant(height)
        .setActive(true);
}

/// Create a single-line, non-editable, non-selectable borderless `NSTextField` label.
pub fn make_label(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    weight: NSFontWeight,
    color: &NSColor,
) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&ns_str(text), mtm);
    label.setEditable(false);
    label.setSelectable(false);
    label.setDrawsBackground(false);
    label.setBordered(false);
    label.setBezeled(false);
    label.setFont(Some(&font_weight(size, weight)));
    label.setTextColor(Some(color));
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.setMaximumNumberOfLines(1);
    label.setTranslatesAutoresizingMaskIntoConstraints(false);
    label
}

/// Create a multi-line wrapping, non-editable, non-selectable borderless `NSTextField` label.
pub fn make_wrapping_label(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    weight: NSFontWeight,
    color: &NSColor,
) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&ns_str(text), mtm);
    label.setEditable(false);
    label.setSelectable(false);
    label.setDrawsBackground(false);
    label.setBordered(false);
    label.setBezeled(false);
    label.setFont(Some(&font_weight(size, weight)));
    label.setTextColor(Some(color));
    label.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
    label.setMaximumNumberOfLines(0);
    label.setTranslatesAutoresizingMaskIntoConstraints(false);
    label
}

/// Create an uppercase 11pt semibold `secondaryLabelColor` section header label.
pub fn make_section_header(mtm: MainThreadMarker, title: &str) -> Retained<NSTextField> {
    make_label(
        mtm,
        &title.to_uppercase(),
        11.0,
        weight_semibold(),
        &color_secondary_label(),
    )
}

/// Create a native 1pt horizontal separator `NSBox`.
pub fn make_separator(mtm: MainThreadMarker) -> Retained<NSBox> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 1.0));
    let sep = NSBox::initWithFrame(NSBox::alloc(mtm), rect);
    sep.setBoxType(NSBoxType::Separator);
    sep.setTranslatesAutoresizingMaskIntoConstraints(false);
    sep
}

/// Create a native 1pt vertical separator `NSBox`.
pub fn make_vertical_separator(mtm: MainThreadMarker) -> Retained<NSBox> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 100.0));
    let sep = NSBox::initWithFrame(NSBox::alloc(mtm), rect);
    sep.setBoxType(NSBoxType::Separator);
    sep.setTranslatesAutoresizingMaskIntoConstraints(false);
    set_fixed_width(&sep, 1.0);
    sep
}

/// Create a horizontal `NSStackView` centered vertically with the given spacing.
pub fn make_horizontal_stack(mtm: MainThreadMarker, spacing: f64) -> Retained<NSStackView> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    let stack = NSStackView::initWithFrame(NSStackView::alloc(mtm), rect);
    stack.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    stack.setSpacing(spacing);
    stack.setAlignment(NSLayoutAttribute::CenterY);
    stack.setDetachesHiddenViews(true);
    stack.setTranslatesAutoresizingMaskIntoConstraints(false);
    stack
}

/// Create a vertical `NSStackView` aligned to the leading edge with the given spacing.
pub fn make_vertical_stack(mtm: MainThreadMarker, spacing: f64) -> Retained<NSStackView> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    let stack = NSStackView::initWithFrame(NSStackView::alloc(mtm), rect);
    stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    stack.setSpacing(spacing);
    stack.setAlignment(NSLayoutAttribute::Leading);
    stack.setDetachesHiddenViews(true);
    stack.setTranslatesAutoresizingMaskIntoConstraints(false);
    stack
}
