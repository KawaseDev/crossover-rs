# Contributing to CrossOver-RS

Pull requests, bug reports, recipe fixes, and UI polish are all welcome.

## Workspace Map

- `crates/cx-core` — Bottle models, INI (`cxbottle.conf`/`cxmenu.conf`) & Wine `.reg` parsers, preferences, logging presets, GitHub Releases auto-updater.
- `crates/cx-engine` — Direct `wineloader`/`wineserver` execution, bottle lifecycle, `cxmanip.exe` IPC, `cxassoc`/`cxwinassoc`, `.cxarchive`, publish/upgrade, per-app Mach-O `.app` & Dock launchers.
- `crates/cx-catalog` — Streaming `<c4p>`/`.tie` XML parser, icon cache, `AppDetector`, `CdDetector`, RSA signature verification (`tie.pub`), installer DAG.
- `crates/cx-app` — Native macOS AppKit UI (`objc2-app-kit`), views, menu bar, drag-and-drop, auxiliary windows & popovers.

## Local Development

```bash
# Run all unit tests with warnings denied
RUSTFLAGS="-D warnings" cargo test --workspace

# Build optimized release binary
cargo build --release

# Package local .app bundle
./scripts/bundle-app.sh

# Package clean redistribution .app + .zip (used by GitHub Releases)
./scripts/bundle-app.sh --dist
```

## Guidelines

- Keep PRs focused and scoped to the relevant crate.
- Never commit proprietary CodeWeavers binaries, `.icns` files, or `Assets.car`.
- Keep commits short, lowercase, and scoped (e.g. `fix(engine): ...`, `feat(app): ...`).
