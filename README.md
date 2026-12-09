<div align="center">

```text
 ██████╗██████╗  ██████╗ ███████╗███████╗ ██████╗ ██╗   ██╗███████╗██████╗     ██████╗ ███████╗
██╔════╝██╔══██╗██╔═══██╗██╔════╝██╔════╝██╔═══██╗██║   ██║██╔════╝██╔══██╗    ██╔══██╗██╔════╝
██║     ██████╔╝██║   ██║███████╗███████╗██║   ██║██║   ██║█████╗  ██████╔╝    ██████╔╝███████╗
██║     ██╔══██╗██║   ██║╚════██║╚════██║██║   ██║╚██╗ ██╔╝██╔══╝  ██╔══██╗    ██╔══██╗╚════██║
╚██████╗██║  ██║╚██████╔╝███████║███████║╚██████╔╝ ╚████╔╝ ███████╗██║  ██║    ██║  ██║███████║
 ╚═════╝╚═╝  ╚═╝ ╚═════╝ ╚══════╝╚══════╝ ╚═════╝   ╚═══╝  ╚══════╝╚═╝  ╚═╝    ╚═╝  ╚═╝╚══════╝
```

**Pure-Rust native macOS AppKit frontend and bottle engine for CrossOver 26.3.**  
Zero Python. Zero Perl. Zero WebView. One 4.5 MB arm64 binary driving the open-source Wine / D3DMetal / DXMT / DXVK / MoltenVK stack directly.

[![Release](https://img.shields.io/github/v/release/KawaseDev/crossover-rs?style=flat-square&color=blue)](https://github.com/KawaseDev/crossover-rs/releases/latest)
[![Rust](https://img.shields.io/badge/rust-2024-orange?style=flat-square&logo=rust)](https://www.rust-lang.org)
[![macOS](https://img.shields.io/badge/macOS-Apple%20Silicon-black?style=flat-square&logo=apple)](https://www.apple.com/macos)
[![AppKit](https://img.shields.io/badge/UI-objc2--app--kit-0a84ff?style=flat-square)](https://github.com/madsmtm/objc2)
[![PRs Welcome](https://img.shields.io/badge/PRs-welcome-2ea043?style=flat-square)](#contributing)
[![License: MIT](https://img.shields.io/badge/license-MIT-yellow?style=flat-square)](LICENSE)

[Download Latest Release](https://github.com/KawaseDev/crossover-rs/releases/latest) · [Features](#features) · [Architecture](#architecture) · [Build from Source](#build-from-source) · [Contributing](#contributing)

</div>

---

## Numbers

CrossOver ships a compiled Objective-C shell layered over 50 Python 3.13 bytecode modules and 39 Perl scripts. CrossOver-RS replaces the entire frontend and management layer with pure Rust while keeping full bottle and config compatibility with CrossOver 26.3.

| Benchmark / Spec | CrossOver-RS |
| :--- | :--- |
| Release binary (`arm64`) | **4.5 MB** |
| Full `crossover.tie` parse (23.7 MB / 4,460 apps) | **42 ms** |
| Scripting runtimes required | **None** (no Python, no Perl, no Electron) |
| Native UI framework | **AppKit** (`objc2` + `objc2-app-kit`, macOS Liquid Glass + Dark/Light mode) |
| Tested live | Windows Steam + **Silent Hill f** (UE5 DX12 via D3DMetal + MetalFX) at **60–80 FPS** |

---

## Features

### Engine & Bottles (`cx-engine`)
- **Direct Wine execution**: Spawns `wineloader`, `wineserver`, and `winewrapper.exe` directly with full `CX_*` / `WINE*` / `GST_*` / Rosetta AVX environment setup and bounded pipe draining so installers never stall on orphaned background Wine daemons.
- **Full bottle lifecycle**: Create (`crossover.inf` across all 13 Windows 64-bit and 32-bit templates), duplicate, rename, delete, quit, force quit, simulate reboot, repair, publish system-wide, upgrade published bottles, Open C: Drive, and Open Shell in Terminal.
- **Per-bottle graphics & sync**: Live controls for `Graphics` (`Auto`, `D3DMetal`, `DXMT`, `DXVK`, `Wine`), `Vulkan` (`MoltenVK`, `MTLVK`), `DLSS` (MetalFX / NVEXT), `MSync` (`WINEMSYNC`), `High Resolution Mode` (`RetinaMode` + `LogPixels`), and `Preview`.
- **Standalone per-app macOS launchers & Dock pinning**: Right-click any app tile in a bottle to toggle a signed native arm64 Mach-O bundle in `~/Applications/<App> (CrossOver).app` (Spotlight / Alt+Space ready) and pin/unpin it directly in your macOS Dock with live bottle config lookup.
- **Archives, IPC & associations**: `.cxarchive` tar.gz export and magic-byte gzip/bzip2/tar restore, persistent `cxmanip.exe` IPC client, `assocscan.exe` / `cxwinassoc` file associations + per-bottle helper bundles, Start Menu sync (`winemenubuilder.exe`), Control Panel discovery (`cxcplinfo.exe`), and squircle-masked `.icns` icon generation.

### Software Catalog & Installer (`cx-catalog`)
- **Fast CrossTie / C4P engine**: Streaming `quick-xml` parser for `.tie` and `.c4p` files, 2-column Popular Applications grid with real app icon caching, transitive dependency resolution, silent CAB/font self-extractors (`cabextract` + `<filestocopy>`), `.zip`/`.tar.*`/`.cab` extraction, pre/post registry & DLL overrides, and `.exe`/`.msi`/`.msp`/`.msu`/`steam:` dispatch.
- **Detection & verification**: `AppDetector` missing-dependency checks, `CdDetector` folder/disc AutoPlay matching, and OpenSSL RSA signature verification against `tie.pub` for CrossTie and CompatDB updates.

### Native macOS UI & Auto-Updater (`cx-app`, `cx-core`)
- **1-to-1 AppKit layout**: Vibrant `NSVisualEffectView` sidebar, Home tile grid, Bottle detail + 4 collapsible inspector sections, 2-column Install view, full 7-menu bar + Dock Programs menu, drag-and-drop (`CxDragView`), dual-mode Run Command with 12 Wine debug channel presets, 3-tab Preferences, and native dialogs/popovers.
- **Built-in GitHub Releases auto-updater**: Checks `KawaseDev/crossover-rs` releases on launch (configurable in Preferences) or from **CrossOver → Check for Updates…**, displays release notes, downloads the macOS arm64 update zip, swaps the binary in-place without touching your Wine engine or bottles, re-signs, and relaunches cleanly.

---

## Architecture

```text
crossover-rs/
├── crates/
│   ├── cx-core/      # Bottle models, lossless INI & Wine .reg parsers, prefs, logging presets, GitHub auto-updater
│   ├── cx-engine/    # Direct wineloader/wineserver runner, bottle ops, cxmanip IPC, cxassoc, publish, .cxarchive, .app/Dock launchers
│   ├── cx-catalog/   # Streaming <c4p>/.tie parser, icon cache, AppDetector, CdDetector, RSA updater, installer DAG
│   └── cx-app/       # Native AppKit UI (objc2-app-kit), views, 7-menu bar, drag-and-drop, sheets & popovers
└── scripts/
    └── bundle-app.sh # Packages local or redistribution-safe (--dist) macOS .app bundles
```

---

## Install

### Option 1: GitHub Releases (Fastest)
1. Download `CrossOver-RS-v*-macos-arm64.zip` from [Releases](https://github.com/KawaseDev/crossover-rs/releases/latest).
2. Unzip and drag `CrossOver.app` into `/Applications` or `~/Applications`.
3. Point it at your open-source Wine / CrossOver engine (`$CX_ROOT`) via **Preferences → System Integration → Wine Engine Root**, or place the engine inside `CrossOver.app/Contents/SharedSupport/CrossOver`.

### Option 2: Build from Source

**Requirements:** macOS 13+ on Apple Silicon, Rosetta 2, Rust (`rustc 1.85+`, 2024 edition), and an open-source Wine / CrossOver engine (`$CX_ROOT`).

```bash
git clone https://github.com/KawaseDev/crossover-rs.git
cd crossover-rs

# Run all unit tests
RUSTFLAGS="-D warnings" cargo test --workspace

# Build optimized release binary and package .app bundle
./scripts/bundle-app.sh

# Launch
open "target/release/CrossOver Rust.app"
```

Engine auto-discovery checks these paths in order:
1. `Preferences → System Integration → Wine Engine Root`
2. `CX_ROOT` environment variable
3. Bundled `Contents/SharedSupport/CrossOver`
4. `~/Applications/CrossOver.app/Contents/SharedSupport/CrossOver`
5. `/Applications/CrossOver.app/Contents/SharedSupport/CrossOver`

---

## Contributing

**PRs are welcome.** Bug fixes, CrossTie recipe edge cases, Wine/controller tweaks, localization support, and UI polish are all appreciated.

1. Fork the repo and create a branch from `main`.
2. Keep changes scoped to the right crate (`cx-core`, `cx-engine`, `cx-catalog`, or `cx-app`).
3. Verify zero warnings and green tests before opening a PR:
   ```bash
   RUSTFLAGS="-D warnings" cargo test --workspace
   cargo build --release
   ```
4. Open a pull request describing what changed and how you tested it.

---

## Disclaimer & License

This project is an independent Rust reimplementation of the macOS frontend and bottle tooling around the open-source Wine / DXVK / DXMT / MoltenVK stack. Release archives contain only original Rust code and do not distribute proprietary CodeWeavers binaries, artwork, or licensing components.

Licensed under the [MIT License](LICENSE).

<div align="center">
  <sub>made by kawase</sub>
</div>
