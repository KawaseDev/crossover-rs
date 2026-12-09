<div align="center">

# CrossOver-RS

**Native macOS AppKit remake of CrossOver 26.3 in pure Rust.**  
Zero Python. Zero Perl. Zero WebView. ~4.5 MB arm64 binary driving the open-source Wine / D3DMetal / DXMT / DXVK / MoltenVK engine directly.

[![Rust](https://img.shields.io/badge/rust-2024-orange?style=flat-square&logo=rust)](https://www.rust-lang.org)
[![macOS](https://img.shields.io/badge/macOS-Apple%20Silicon-black?style=flat-square&logo=apple)](https://www.apple.com/macos)
[![AppKit](https://img.shields.io/badge/UI-objc2--app--kit-blue?style=flat-square)](https://github.com/madsmtm/objc2)
[![License](https://img.shields.io/badge/license-MIT-green?style=flat-square)](#license)

</div>

---

## Why

CrossOver ships a native Objective-C shell wrapped around 50 Python bytecode modules and 39 Perl scripts. CrossOver-RS drops the entire scripting stack and reimplements the bottle manager, CrossTie catalog, installer pipeline, and macOS AppKit UI in Rust while reusing the open-source Wine engine (`wineloader`, `wineserver`, `DXVK`, `DXMT`, `D3DMetal`, `MoltenVK`) directly.

| Metric | Value |
| :--- | :--- |
| Release binary size (`arm64`) | **4.5 MB** |
| Full `crossover.tie` parse (23.7 MB / 4,460 apps) | **42 ms** |
| Runtime scripting dependencies | **None** (direct `wineloader` / `wineserver` exec) |
| UI stack | **Native AppKit** (`objc2` + `objc2-app-kit`, macOS Liquid Glass + Dark/Light mode) |

---

## Features

- **Direct Wine runtime** (`cx-engine`): Spawns `wineloader`, `wineserver`, and `winewrapper.exe` directly with full `CX_*` / `WINE*` / `GST_*` / Rosetta AVX env setup and bounded pipe draining so installers finish cleanly even when background daemons stay alive.
- **Full bottle management**: Create (`crossover.inf` + all 13 Windows 64-bit/32-bit templates), duplicate, rename, delete, quit, force quit, simulate reboot, repair, publish system-wide, upgrade published bottles, Open C: Drive, and Open Shell in Terminal.
- **Graphics & sync controls**: Per-bottle toggles for `Graphics` (`Auto`, `D3DMetal`, `DXMT`, `DXVK`, `Wine`), `Vulkan` (`MoltenVK`, `MTLVK`), `DLSS` (MetalFX / NVEXT), `MSync` (`WINEMSYNC`), `High Resolution Mode` (`RetinaMode` + `LogPixels`), and `Preview`.
- **CrossTie & C4P installer engine** (`cx-catalog`): Streaming `quick-xml` parser for `.tie` / `.c4p` databases, real app icon caching, transitive dependency resolution, silent CAB/font self-extractors (`cabextract` + `<filestocopy>`), `.zip`/`.tar.*`/`.cab` unpacking, pre/post registry and DLL overrides, `.exe`/`.msi`/`.msp`/`.msu`/`steam:` dispatch, `AppDetector` missing-dependency checks, `CdDetector` folder/disc AutoPlay, and RSA signature checks against `tie.pub`.
- **Archives, associations & macOS launchers**: `.cxarchive` tar.gz export and magic-byte gzip/bzip2/tar restore, persistent `cxmanip.exe` IPC client, `assocscan.exe` / `cxwinassoc` file associations + per-bottle helper bundles, Start Menu sync (`winemenubuilder.exe`), Control Panel discovery (`cxcplinfo.exe`), and squircle-masked `.icns` + `.app` launchers in `~/Applications/CrossOver/`.
- **Native macOS UI** (`cx-app`): Vibrant `NSVisualEffectView` sidebar, Home tile grid, Bottle detail + 4 collapsible inspector sections, 2-column Popular Applications install grid, full 7-menu bar + Dock Programs menu, drag-and-drop (`CxDragView`), dual-mode Run Command with 12 Wine debug channel presets, 3-tab Preferences, and native sheets/popovers.

---

## Workspace Layout

```text
crossover-rs/
├── crates/
│   ├── cx-core/      # Bottle models, lossless cxbottle.conf/cxmenu.conf INI, Wine .reg reader, prefs, logging presets
│   ├── cx-engine/    # Direct wineloader/wineserver runner, bottle CRUD, cxmanip IPC, cxassoc, publish, .cxarchive, .icns/.app launchers
│   ├── cx-catalog/   # Streaming <c4p>/.tie parser, icon cache, AppDetector, CdDetector, RSA updater, installer pipeline
│   └── cx-app/       # Native AppKit frontend (objc2-app-kit), views, 7-menu bar, drag-and-drop, sheets & popovers
└── scripts/
    └── bundle-app.sh # Builds release binary and packages a signed macOS .app bundle
```

---

## Requirements

- **macOS 13+** on Apple Silicon (Rosetta 2 installed for x86_64 Wine binaries)
- **Rust** (2024 edition / `rustc 1.85+`)
- **Open-source Wine / CrossOver engine** (`$CX_ROOT` containing `bin/wineloader`, `bin/wineserver`, `lib/wine`, `lib/dxvk`, `lib/dxmt`, `lib64/apple_gptk`, `share/crossover`). Discovered automatically from:
  1. `Preferences → System Integration → Wine Engine Root`
  2. `CX_ROOT` environment variable
  3. Bundled `Contents/SharedSupport/CrossOver`
  4. `~/Applications/CrossOver.app/Contents/SharedSupport/CrossOver`
  5. `/Applications/CrossOver.app/Contents/SharedSupport/CrossOver`

---

## Build & Run

```bash
# Run the test suite
cargo test --workspace

# Build optimized release binary and package .app bundle
./scripts/bundle-app.sh

# Launch
open "target/release/CrossOver Rust.app"
```

To make it completely self-contained in `~/Applications/CrossOver.app`, clone your `SharedSupport/CrossOver` engine into `Contents/SharedSupport/CrossOver` inside the bundle.

---

## Disclaimer & License

This project is an independent Rust reimplementation of the frontend and management tooling around the open-source Wine / DXVK / DXMT / MoltenVK stack. It does not bundle proprietary CodeWeavers binaries, commercial licensing components, or copyrighted game assets.

Licensed under the [MIT License](LICENSE).

<div align="center">
  <sub>made by kawase</sub>
</div>
