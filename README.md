<div align="center">

<img src="docs/logo.png" width="164" alt="CrossOver-RS logo" />

# CrossOver-RS

**Native macOS AppKit remake of CrossOver 26.3 written from scratch in pure Rust.**  
Zero Python. Zero Perl. Zero WebView. One 4.5 MB arm64 binary driving the open-source Wine / D3DMetal / DXMT / DXVK / MoltenVK stack directly.

> **Entirely built by Gemini Neon.**

[![Release](https://img.shields.io/github/v/release/KawaseDev/crossover-rs?style=flat-square&color=f97316)](https://github.com/KawaseDev/crossover-rs/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/KawaseDev/crossover-rs/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/KawaseDev/crossover-rs/actions/workflows/ci.yml)
[![Built by Gemini Neon](https://img.shields.io/badge/built%20by-Gemini%20Neon-8b5cf6?style=flat-square)](https://github.com/KawaseDev/crossover-rs)
[![Rust](https://img.shields.io/badge/rust-2024-orange?style=flat-square&logo=rust)](https://www.rust-lang.org)
[![macOS](https://img.shields.io/badge/macOS-Apple%20Silicon-111111?style=flat-square&logo=apple)](https://www.apple.com/macos)
[![AppKit](https://img.shields.io/badge/UI-objc2--app--kit-0a84ff?style=flat-square)](https://github.com/madsmtm/objc2)
[![PRs Welcome](https://img.shields.io/badge/PRs-welcome-2ea043?style=flat-square)](CONTRIBUTING.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-eab308?style=flat-square)](LICENSE)

[Download Latest Release](https://github.com/KawaseDev/crossover-rs/releases/latest) · [Screenshots](#screenshots) · [Comparison](#crossover-263-vs-crossover-rs) · [Architecture](#architecture) · [Install](#install) · [Gaming Tips](#gaming--tuning-tips) · [Contributing](#contributing)

</div>

---

## Screenshots

<div align="center">

**Bottle Inspector & Native AppKit UI**  
<img src="docs/screenshots/bottle-view.png" width="840" alt="CrossOver-RS Bottle Detail View" />

<br />

**Live CrossTie Installer Pipeline (Steam + Dependencies + Logs)**  
<img src="docs/screenshots/installer-view.png" width="840" alt="CrossOver-RS Live Installer" />

<br />

**Silent Hill f (Unreal Engine 5 / DX12 via D3DMetal + MetalFX) — Stable 60–80 FPS**  
<img src="docs/screenshots/silent-hill-f.png" width="840" alt="Silent Hill f running via CrossOver-RS" />

</div>

---

## CrossOver 26.3 vs CrossOver-RS

CrossOver ships an Objective-C shell layered over 50 Python 3.13 bytecode modules and 39 Perl scripts. CrossOver-RS drops the entire scripting stack and reimplements the frontend, bottle manager, CrossTie catalog, and installer DAG in pure Rust while staying compatible with CrossOver 26.3 bottle formats (`cxbottle.conf`, `cxmenu.conf`, `cxassoc.conf`, Wine `.reg`, `.cxarchive`, `<c4p>`/`.tie`).

| Capability | Official CrossOver 26.3 | CrossOver-RS |
| :--- | :--- | :--- |
| Frontend UI | Objective-C / AppKit (`.nib`) | Pure Rust / native AppKit (`objc2-app-kit`, macOS Liquid Glass + Dark/Light) |
| Management backend | 50 Python `.pyc` + 39 Perl `.pm`/CLI scripts | **Pure Rust** (direct `wineloader` / `wineserver` exec, zero Python/Perl) |
| Release binary size (`arm64`) | ~70 MB (app + Python 3.13 framework) | **4.5 MB** |
| Full `crossover.tie` parse (23.7 MB / 4,460 apps) | ~1–2 s (Python XML) | **42 ms** (streaming `quick-xml`) |
| Wine / DXVK / DXMT / D3DMetal / MoltenVK | Open-source engine (`$CX_ROOT`) | Reuses open-source engine directly |
| Standalone per-app Dock & Spotlight launchers | Signed `Menu Helper` XPC bundles | Native arm64 Mach-O bundles in `~/Applications/<App> (CrossOver).app` + Dock pinning |
| Auto-updater | Sparkle (CodeWeavers feed) | Built-in **GitHub Releases** updater with in-place binary swap & relaunch |
| Commercial trial / activation DRM | Included | Removed |

---

## Architecture

```mermaid
flowchart LR
    UI["cx-app<br/>(Native AppKit / objc2)"] --> Core["cx-core<br/>(Models, INI, .reg, Prefs, GitHub Updater)"]
    UI --> Catalog["cx-catalog<br/>(CrossTie XML, Icon Cache, AppDetector, CdDetector, Installer DAG)"]
    UI --> Engine["cx-engine<br/>(Direct Wine Runner, Bottle CRUD, cxmanip IPC, cxassoc, .cxarchive, Mach-O Launchers)"]
    Catalog --> Engine
    Engine --> Runtime["Open-Source Engine ($CX_ROOT)<br/>wineloader · wineserver · D3DMetal · DXMT · DXVK · MoltenVK"]
```

```text
crossover-rs/
├── crates/
│   ├── cx-core/      # Bottle models, lossless INI & Wine .reg parsers, prefs, 12 logging presets, GitHub auto-updater
│   ├── cx-engine/    # Direct wineloader/wineserver runner, bottle ops, cxmanip IPC, cxassoc, publish, .cxarchive, .app/Dock launchers
│   ├── cx-catalog/   # Streaming <c4p>/.tie parser, icon cache, AppDetector, CdDetector, RSA verifier (tie.pub), installer DAG
│   └── cx-app/       # Native AppKit UI (objc2-app-kit), views, 7-menu bar, Dock menu, drag-and-drop, sheets & popovers
├── assets/
│   └── CrossOverRS.icns
├── docs/
│   ├── logo.png
│   └── screenshots/
└── scripts/
    └── bundle-app.sh # Packages local or redistribution-safe (--dist) macOS .app bundles & release zips
```

---

## Features

- **Direct Wine runtime (`cx-engine`)**: Spawns `wineloader`, `wineserver`, and `winewrapper.exe` directly with full `CX_*` / `WINE*` / `GST_*` / Rosetta AVX setup and bounded pipe draining so installers finish immediately even when background daemons (`steamwebhelper.exe`, `winedevice.exe`) stay open.
- **Full bottle lifecycle**: Create (`crossover.inf` across all 13 Windows 64-bit & 32-bit templates), duplicate, rename, delete, quit, force quit, simulate reboot, repair, publish system-wide, upgrade published bottles, Open C: Drive, and Open Shell in Terminal.
- **Per-bottle graphics & sync**: Live switches for `Graphics` (`Auto`, `D3DMetal`, `DXMT`, `DXVK`, `Wine`), `Vulkan` (`MoltenVK`, `MTLVK`), `DLSS` (MetalFX / NVEXT), `MSync` (`WINEMSYNC`), `High Resolution Mode` (`RetinaMode` + `LogPixels`), and `Preview`.
- **Per-app macOS Spotlight & Dock launchers**: Right-click any app tile in Home or a bottle to toggle `App Entry (Spotlight / Applications)` (`~/Applications/<App> (CrossOver).app`, signed arm64 Mach-O) and `Keep in Dock` with live bottle settings lookup.
- **CrossTie / C4P installer engine (`cx-catalog`)**: 2-column Popular Applications grid with live CodeWeavers icon caching, transitive dependency resolution, silent CAB/Core Fonts extraction (`cabextract` + `<filestocopy>`), `.zip`/`.tar.*`/`.cab` unpacking, pre/post registry & DLL overrides, `AppDetector` missing-dependency checks, `CdDetector` folder/disc AutoPlay, and OpenSSL RSA verification against `tie.pub`.
- **Archives, IPC & associations**: `.cxarchive` tar.gz export and magic-byte gzip/bzip2/tar restore, persistent `cxmanip.exe` IPC client, `assocscan.exe` / `cxwinassoc` file associations + per-bottle helper bundles, Start Menu sync (`winemenubuilder.exe`), Control Panel discovery (`cxcplinfo.exe`), and squircle-masked `.icns` synthesis.
- **Built-in GitHub Releases auto-updater**: Checks `KawaseDev/crossover-rs` releases automatically on launch (toggleable in Preferences) or via **CrossOver → Check for Updates…**, displays release notes, downloads the macOS arm64 zip, swaps the binary in-place without touching your Wine engine or bottles, re-signs, and relaunches.

---

## Install

### Option 1: GitHub Releases (Recommended)
1. Download `CrossOver-RS-v*-macos-arm64.zip` from [Releases](https://github.com/KawaseDev/crossover-rs/releases/latest).
2. Unzip and move `CrossOver.app` to `/Applications` or `~/Applications`.
3. Point it at your open-source Wine / CrossOver engine (`$CX_ROOT`) in **Preferences → System Integration → Wine Engine Root**, or clone your engine into `CrossOver.app/Contents/SharedSupport/CrossOver`.

### Option 2: Build from Source

**Requirements:** macOS 13+ on Apple Silicon, Rosetta 2, Rust (`rustc 1.85+`, 2024 edition), and an open-source Wine / CrossOver engine (`$CX_ROOT`).

```bash
git clone https://github.com/KawaseDev/crossover-rs.git
cd crossover-rs

# Run all 43 unit tests with warnings denied
RUSTFLAGS="-D warnings" cargo test --workspace

# Build optimized release binary and package .app bundle
./scripts/bundle-app.sh

# Launch
open "target/release/CrossOver Rust.app"
```

Engine auto-discovery checks these locations in order:
1. `Preferences → System Integration → Wine Engine Root`
2. `CX_ROOT` environment variable
3. Bundled `Contents/SharedSupport/CrossOver`
4. `~/Applications/CrossOver.app/Contents/SharedSupport/CrossOver`
5. `/Applications/CrossOver.app/Contents/SharedSupport/CrossOver`

---

## Gaming & Tuning Tips

<details>
<summary><b>Unlock Full Native Retina Resolution (UE5 / DX12 Games)</b></summary>

By default, Wine reports 2× scaled logical points (e.g. `1512 × 982` on a 14" MacBook Pro).
1. Select your bottle → **ADVANCED SETTINGS** → turn **High Resolution Mode** ON (`RetinaMode = y`, `LogPixels = 192`).
2. For DX12 / Unreal Engine 5 games like *Silent Hill f*, set **Graphics → `D3DMetal`**, **MSync → `On`**, and **DLSS → `On`** (enables MetalFX).
3. If Steam's own Chromium UI feels heavy at 2× Retina (Valve disables GPU acceleration on Steam's webviews under Wine), turn off **Steam → Settings → Interface → Scale text and icons to match monitor settings** — Steam becomes snappy while games keep full native Retina resolution.

</details>

<details>
<summary><b>Enable Apple's Metal Performance HUD (FPS & Frametime Graph)</b></summary>

- **Per-launch**: Right-click any app tile → **Run with Options…** → **Add Environment Variable…** → **Metal Performance HUD** (`MTL_HUD_ENABLED=1`).
- **Always-on for a bottle**: Add `"MTL_HUD_ENABLED" = "1"` under `[EnvironmentVariables]` in `cxbottle.conf`.
- **In-game shortcuts**: `Shift + F9` toggles HUD visibility, `Shift + F7` cycles compact vs full graph.

</details>

<details>
<summary><b>Using 2.4GHz USB Dongle Controllers (e.g. GameSir G7 Pro) on macOS</b></summary>

macOS has no built-in USB driver for legacy Xbox 360 X-Input dongles.
1. Switch the controller's dongle into **DInput / HID mode** (on the GameSir G7 Pro: hold **Share + Menu** for 3s so macOS `IOHIDDevice` detects `3537:1022`).
2. In your bottle's `HKLM\System\CurrentControlSet\Services\winebus`, set `"Enable SDL"=dword:00000000`, `"DisableHidraw"=dword:00000000`, and allowlist your VID/PID under `...\Services\winebus\Devices\<vid>/<pid>` with `"Hidraw"=dword:00000001`.
3. In Steam → **Settings → Controller**, enable **Steam Input for generic controllers**, map your inputs under **Details → Setup Device Inputs**, and set **Enable Steam Input** on your game.

</details>

---

## Roadmap

- [x] 1-to-1 native AppKit UI (`Home`, `BottleView`, 2-column `Install`, 7-menu bar, drag-and-drop, all sheets & popovers)
- [x] Direct `wineloader` / `wineserver` runtime with zero Python/Perl
- [x] Fast streaming `crossover.tie` parser + silent CAB/Core Fonts installer
- [x] `cxmanip.exe` IPC, `cxassoc`/`cxwinassoc`, `.cxarchive`, published bottles, squircle `.icns`
- [x] Per-app native Mach-O Spotlight & Dock launchers
- [x] Built-in GitHub Releases auto-updater + CI/release workflows
- [ ] One-click **Metal Performance HUD** toggle in Bottle Advanced Settings
- [ ] One-click **HID Controller Unlock** UI helper in Control Panels
- [ ] Multi-language localization (`.lproj` strings)
- [ ] Direct `CxManipClient` connection pool for instant registry edits without spawning `regedit.exe`

---

## Contributing

**PRs are welcome.** Check out [CONTRIBUTING.md](CONTRIBUTING.md) for the crate layout and local build steps. Before opening a PR, run:

```bash
RUSTFLAGS="-D warnings" cargo test --workspace
cargo build --release
```

---

## Disclaimer & License

This project is an independent pure-Rust reimplementation of the macOS frontend and bottle tooling around the open-source Wine / DXVK / DXMT / MoltenVK stack. Public release archives contain only original Rust code and original artwork — no proprietary CodeWeavers binaries, assets, or licensing components are distributed.

Licensed under the [MIT License](LICENSE).

<div align="center">
  <sub>made by kawase · built by Gemini Neon</sub>
</div>
