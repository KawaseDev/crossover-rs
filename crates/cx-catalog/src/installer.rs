use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use bzip2::read::BzDecoder;
use cx_core::{BottleInfo, BottleTemplate, RunOptions};
use cx_engine::{ExecOutput, WineEngine};
use flate2::read::GzDecoder;
use glob::{MatchOptions, Pattern};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use zip::ZipArchive;

use crate::catalog::SoftwareCatalog;
use crate::parser::{AppProfile, FileCopySpec, InstallProfile, LnkSpec, RegistryEntry};

/// Source of the Windows installer for an installation job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallerSource {
    AutoDownload(String),
    Steam(String),
    LocalFile(PathBuf),
    None,
}

/// Target bottle selection for an installation job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetBottleChoice {
    Existing(String),
    New {
        name: String,
        template: BottleTemplate,
    },
}

/// Full configuration for executing a CrossTie application install.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallRequest {
    pub app: AppProfile,
    pub source: InstallerSource,
    pub target_bottle: TargetBottleChoice,
    pub extra_env: Vec<(String, String)>,
    pub create_log_file: bool,
    pub log_channels: String,
    pub log_file_path: Option<PathBuf>,
}

/// Progress update emitted during `execute_install`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallProgress {
    pub fraction: f64,
    pub step_text: String,
    pub log_line: Option<String>,
}

impl InstallProgress {
    fn new(fraction: f64, step_text: impl Into<String>, log_line: Option<String>) -> Self {
        Self {
            fraction: fraction.clamp(0.0, 1.0),
            step_text: step_text.into(),
            log_line,
        }
    }
}

/// RAII cleanup guard for temporary extraction directories inside a bottle.
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn cleanup_now(self) {
        let _ = fs::remove_dir_all(&self.path);
        std::mem::forget(self);
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    TarGz,
    TarBz2,
    Tar,
    Cab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DispatchKind {
    Msi,
    Msp,
    Msu,
    Font,
    Executable,
}

/// Outcome of preparing/unpacking an installer file (archive, self-extractor, or direct file).
enum PreparedInstaller {
    /// Dispatch this resolved installer file via `dispatch_installer`.
    Dispatch { path: PathBuf, unpacked: bool },
    /// Installation was already completed during extraction/copying (e.g., fonts installed
    /// directly into `drive_c/windows/Fonts/`, `<filestocopy>` + `:stop:`, or SFX ran
    /// directly via Wine without extracting). Still run pre/post registry tweaks.
    Completed { summary_log: String },
}

/// Execute the full CrossOver `AIEScheduler` + `AIECore` installation pipeline in pure Rust.
pub fn execute_install(
    engine: &WineEngine,
    catalog: &SoftwareCatalog,
    req: &InstallRequest,
    cancel: Arc<AtomicBool>,
    mut on_progress: impl FnMut(InstallProgress),
) -> Result<String> {
    check_cancelled(&cancel)?;

    let emit = |on_progress: &mut dyn FnMut(InstallProgress),
                fraction: f64,
                step: &str,
                log: Option<String>| {
        on_progress(InstallProgress::new(fraction, step, log));
    };

    // -------------------------------------------------------------------------
    // Step 1: Resolve target bottle (0.00 -> 0.15)
    // -------------------------------------------------------------------------
    let mut bottle = match &req.target_bottle {
        TargetBottleChoice::New { name, template } => {
            emit(
                &mut on_progress,
                0.02,
                &format!("Creating bottle '{}'...", name),
                Some(format!(
                    "Creating new {} bottle '{}' for {} ({})",
                    template.display_name(),
                    name,
                    req.app.name,
                    req.app.appid
                )),
            );
            let mut create_env = Vec::new();
            if !req.app.appid.trim().is_empty() {
                create_env.push(("CX_BOTTLE_CREATOR_APPID".to_string(), req.app.appid.clone()));
            }
            let mut bottle_step_frac: f64 = 0.04;
            let bottle = engine
                .create_bottle(name, *template, None, &create_env, &mut |msg| {
                    bottle_step_frac = (bottle_step_frac + 0.025).min(0.14);
                    on_progress(InstallProgress::new(
                        bottle_step_frac,
                        msg,
                        Some(msg.to_string()),
                    ));
                })
                .with_context(|| format!("creating bottle '{}'", name))?;
            check_cancelled(&cancel)?;
            bottle
        }
        TargetBottleChoice::Existing(name) => {
            emit(
                &mut on_progress,
                0.05,
                &format!("Loading bottle '{}'...", name),
                Some(format!("Target bottle: existing '{}'", name)),
            );
            let bottle = load_existing_bottle(engine, name)?;
            check_cancelled(&cancel)?;
            bottle
        }
    };

    emit(
        &mut on_progress,
        0.15,
        &format!("Bottle '{}' ready.", bottle.name),
        Some(format!(
            "Using bottle '{}' ({}, {})",
            bottle.name,
            bottle.template.display_name(),
            bottle.path.display()
        )),
    );

    // -------------------------------------------------------------------------
    // Step 2: Resolve and install transitive dependencies (0.15 -> 0.35)
    // -------------------------------------------------------------------------
    let deps = catalog.resolve_dependencies(&req.app.appid);
    let mut installed_dep_count = 0usize;
    if !deps.is_empty() {
        let total = deps.len();
        emit(
            &mut on_progress,
            0.16,
            &format!("Resolving {} dependency item(s)...", total),
            Some(format!(
                "Resolved {} transitive dependency item(s) for {}",
                total, req.app.name
            )),
        );

        for (idx, dep) in deps.iter().enumerate() {
            check_cancelled(&cancel)?;
            let base_frac = 0.16 + (0.19 * (idx as f64 / total as f64));
            let next_frac = 0.16 + (0.19 * ((idx + 1) as f64 / total as f64));

            if is_dependency_installed(&bottle, dep) {
                emit(
                    &mut on_progress,
                    next_frac,
                    &format!("Skipping already-installed dependency '{}'...", dep.name),
                    Some(format!(
                        "Skipping dependency '{}' ({}): already installed in bottle.",
                        dep.name, dep.appid
                    )),
                );
                continue;
            }

            let dep_url = select_download_url(dep, !bottle.is_32bit);
            match dep_url {
                Some(url) => {
                    emit(
                        &mut on_progress,
                        base_frac,
                        &format!("Installing dependency '{}' ({}/{})...", dep.name, idx + 1, total),
                        Some(format!(
                            "Installing dependency '{}' ({}) from {}",
                            dep.name, dep.appid, url
                        )),
                    );
                    match run_dependency_install(
                        engine,
                        &bottle,
                        dep,
                        &url,
                        &cancel,
                        base_frac,
                        next_frac,
                        &mut on_progress,
                    ) {
                        Ok(()) => {
                            installed_dep_count += 1;
                        }
                        Err(err) => {
                            if cancel.load(Ordering::SeqCst) {
                                return Err(err);
                            }
                            emit(
                                &mut on_progress,
                                next_frac,
                                &format!("Dependency '{}' failed; continuing...", dep.name),
                                Some(format!(
                                    "Warning: dependency '{}' ({}) failed: {}",
                                    dep.name, dep.appid, err
                                )),
                            );
                        }
                    }
                }
                None => {
                    // Apply any registry/DLL tweaks even if there is no downloadable installer.
                    let has_tweaks = !dep.install_profile.pre_install_registry.is_empty()
                        || !dep.install_profile.post_install_registry.is_empty()
                        || !dep.install_profile.pre_rm_fake_dlls.is_empty()
                        || !dep.install_profile.post_register_dlls.is_empty();
                    if has_tweaks {
                        emit(
                            &mut on_progress,
                            base_frac,
                            &format!("Applying tweaks for dependency '{}'...", dep.name),
                            Some(format!(
                                "Applying registry/DLL configuration for '{}' (no download URL).",
                                dep.name
                            )),
                        );
                        let dep_env = assemble_install_env(&dep.install_profile, &[]);
                        let _ = apply_pre_install_setup(
                            engine,
                            &bottle,
                            &dep.install_profile,
                            &dep_env,
                            &cancel,
                            |line| {
                                on_progress(InstallProgress::new(
                                    base_frac,
                                    format!("Configuring '{}'...", dep.name),
                                    Some(line),
                                ));
                            },
                        );
                        let _ = apply_post_install_tweaks(
                            engine,
                            &bottle,
                            dep,
                            &dep_env,
                            &cancel,
                            |line| {
                                on_progress(InstallProgress::new(
                                    next_frac,
                                    format!("Finalizing '{}'...", dep.name),
                                    Some(line),
                                ));
                            },
                        );
                    } else {
                        emit(
                            &mut on_progress,
                            next_frac,
                            &format!("Skipping dependency '{}' (no download URL)...", dep.name),
                            Some(format!(
                                "Skipping dependency '{}' ({}): no download URL specified.",
                                dep.name, dep.appid
                            )),
                        );
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Step 3: Obtain installer file (0.35 -> 0.55)
    // -------------------------------------------------------------------------
    check_cancelled(&cancel)?;
    let mut temp_guard: Option<TempDirGuard> = None;
    let mut log_file_created: Option<PathBuf> = None;

    let obtained_file: Option<PathBuf> = match &req.source {
        InstallerSource::LocalFile(path) => {
            emit(
                &mut on_progress,
                0.40,
                "Verifying local installer file...",
                Some(format!("Using local installer: {}", path.display())),
            );
            if !path.is_file() {
                return Err(anyhow!(
                    "Local installer file does not exist: {}",
                    path.display()
                ));
            }
            emit(
                &mut on_progress,
                0.55,
                "Local installer verified.",
                None,
            );
            Some(path.clone())
        }
        InstallerSource::AutoDownload(url) => {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                return Err(anyhow!("AutoDownload URL cannot be empty."));
            }
            let downloaded = download_installer_cached(
                &engine.user.installer_cache_dir,
                trimmed,
                &req.app,
                &cancel,
                0.35,
                0.55,
                &mut on_progress,
            )?;
            Some(downloaded)
        }
        InstallerSource::Steam(steam_id) => {
            let sid = steam_id.trim();
            if sid.is_empty() {
                return Err(anyhow!("Steam App ID cannot be empty."));
            }
            // Step 5 pre-install tweaks before launching Steam install URL
            let env_vars = assemble_install_env(&req.app.install_profile, &req.extra_env);
            apply_pre_install_setup(
                engine,
                &bottle,
                &req.app.install_profile,
                &env_vars,
                &cancel,
                |line| {
                    on_progress(InstallProgress::new(
                        0.45,
                        "Preparing bottle for Steam install...",
                        Some(line),
                    ));
                },
            )?;
            emit(
                &mut on_progress,
                0.60,
                &format!("Launching Steam install for App ID {}...", sid),
                Some(format!("Dispatching steam://install/{}", sid)),
            );
            let output = launch_steam_install(engine, &bottle, sid, &env_vars, req, &cancel)?;
            if output.log_file.is_some() {
                log_file_created = output.log_file;
            }
            emit(
                &mut on_progress,
                0.85,
                "Steam install request completed.",
                Some(format!(
                    "Steam install command exited with status {}.",
                    output.status_code
                )),
            );
            None
        }
        InstallerSource::None => {
            emit(
                &mut on_progress,
                0.55,
                "No installer file required; applying bottle configuration...",
                Some("InstallerSource::None — skipping download and installer dispatch.".into()),
            );
            None
        }
    };

    // -------------------------------------------------------------------------
    // Step 4, 5, 6: Unpack archive, pre-install setup, dispatch installer
    // -------------------------------------------------------------------------
    if let Some(installer_raw_path) = obtained_file {
        check_cancelled(&cancel)?;

        // Step 4: Unpack archives or self-extracting installers if applicable (0.55 -> 0.65)
        let (prepared, guard) = prepare_installer(
            engine,
            &bottle,
            &installer_raw_path,
            &req.app.install_profile,
            &req.extra_env,
            "cx_install",
            &cancel,
            |line| {
                on_progress(InstallProgress::new(
                    0.60,
                    format!("Preparing {} installer...", req.app.name),
                    Some(line),
                ));
            },
        )?;
        temp_guard = guard;

        // Step 5: Pre-install setup (0.65 -> 0.72)
        check_cancelled(&cancel)?;
        emit(
            &mut on_progress,
            0.66,
            "Applying pre-install registry and environment setup...",
            None,
        );
        let env_vars = assemble_install_env(&req.app.install_profile, &req.extra_env);
        apply_pre_install_setup(
            engine,
            &bottle,
            &req.app.install_profile,
            &env_vars,
            &cancel,
            |line| {
                on_progress(InstallProgress::new(
                    0.69,
                    "Applying pre-install setup...",
                    Some(line),
                ));
            },
        )?;

        // Step 6: Dispatch installer by extension / installer_treat_as (0.72 -> 0.88)
        check_cancelled(&cancel)?;
        match prepared {
            PreparedInstaller::Completed { summary_log } => {
                emit(
                    &mut on_progress,
                    0.88,
                    "Installer step completed.",
                    Some(summary_log),
                );
            }
            PreparedInstaller::Dispatch {
                path: resolved_installer,
                unpacked: unpacked_from_archive,
            } => {
                let treat_as = if unpacked_from_archive {
                    None
                } else {
                    req.app.install_profile.installer_treat_as.as_deref()
                };
                let dispatch_kind = detect_dispatch_kind(&resolved_installer, treat_as);

                emit(
                    &mut on_progress,
                    0.74,
                    &format!("Running {} installer...", req.app.name),
                    Some(format!(
                        "Dispatching {:?} installer: {}",
                        dispatch_kind,
                        resolved_installer.display()
                    )),
                );

                let output = dispatch_installer(
                    engine,
                    &bottle,
                    &resolved_installer,
                    dispatch_kind,
                    treat_as,
                    &req.app.install_profile.installer_options,
                    &env_vars,
                    req.create_log_file,
                    &req.log_channels,
                    req.log_file_path.as_deref(),
                    &cancel,
                    |line| {
                        on_progress(InstallProgress::new(
                            0.80,
                            format!("Installing {}...", req.app.name),
                            Some(line),
                        ));
                    },
                )?;

                if let Some(out) = output {
                    if out.log_file.is_some() {
                        log_file_created = out.log_file;
                    }
                    if !is_installer_success_code(out.status_code) {
                        return Err(anyhow!(
                            "Installer for '{}' failed with exit code {}{}",
                            req.app.name,
                            out.status_code,
                            format_stderr_suffix(&out.stderr)
                        ));
                    }
                    emit(
                        &mut on_progress,
                        0.88,
                        "Installer process finished.",
                        Some(format!(
                            "Installer exited with code {}.",
                            out.status_code
                        )),
                    );
                } else {
                    emit(
                        &mut on_progress,
                        0.88,
                        "Installer step completed.",
                        None,
                    );
                }
            }
        }
    } else if matches!(req.source, InstallerSource::None) {
        // Apply pre-install tweaks even when InstallerSource::None
        let env_vars = assemble_install_env(&req.app.install_profile, &req.extra_env);
        apply_pre_install_setup(
            engine,
            &bottle,
            &req.app.install_profile,
            &env_vars,
            &cancel,
            |line| {
                on_progress(InstallProgress::new(
                    0.70,
                    "Applying pre-install setup...",
                    Some(line),
                ));
            },
        )?;
    }

    // -------------------------------------------------------------------------
    // Step 7: Post-install actions (0.88 -> 0.96)
    // -------------------------------------------------------------------------
    check_cancelled(&cancel)?;
    let post_env = assemble_install_env(&req.app.install_profile, &req.extra_env);
    apply_post_install_tweaks(engine, &bottle, &req.app, &post_env, &cancel, |line| {
        on_progress(InstallProgress::new(
            0.91,
            "Running post-install actions...",
            Some(line),
        ));
    })?;

    check_cancelled(&cancel)?;
    emit(
        &mut on_progress,
        0.94,
        "Syncing bottle menus and rebuilding macOS launchers...",
        Some("Syncing bottle Start Menu entries...".into()),
    );
    match engine.sync_bottle_menus(&bottle) {
        Ok(launchers) => {
            bottle.launchers = launchers;
        }
        Err(err) => {
            emit(
                &mut on_progress,
                0.95,
                "Menu sync warning (continuing)...",
                Some(format!("Warning: sync_bottle_menus failed: {}", err)),
            );
        }
    }

    let rebuilt_count = match engine.rebuild_programs_folder(std::slice::from_ref(&bottle)) {
        Ok(count) => count,
        Err(err) => {
            emit(
                &mut on_progress,
                0.96,
                "Launcher rebuild warning (continuing)...",
                Some(format!("Warning: rebuild_programs_folder failed: {}", err)),
            );
            0
        }
    };

    // -------------------------------------------------------------------------
    // Step 8: Clean up temp extraction folder and return summary (0.96 -> 1.00)
    // -------------------------------------------------------------------------
    if let Some(guard) = temp_guard.take() {
        emit(
            &mut on_progress,
            0.98,
            "Cleaning up temporary installation files...",
            Some(format!("Removing temp directory {}", guard.path().display())),
        );
        guard.cleanup_now();
    }

    let mut summary = format!(
        "Installed '{}' into bottle '{}' ({} launcher(s) synced, {} macOS bundle(s) rebuilt)",
        req.app.name,
        bottle.name,
        bottle.launchers.len(),
        rebuilt_count
    );
    if installed_dep_count > 0 {
        summary.push_str(&format!(
            " with {} dependency item(s)",
            installed_dep_count
        ));
    }
    if let Some(ref log_path) = log_file_created {
        summary.push_str(&format!("; log: {}", log_path.display()));
    }
    summary.push('.');

    emit(
        &mut on_progress,
        1.0,
        "Installation complete.",
        Some(summary.clone()),
    );

    Ok(summary)
}

// =============================================================================
// Public Helper Utilities
// =============================================================================

/// Build a Windows Registry Editor Version 5.00 `.reg` file from CrossTie `RegistryEntry` items.
pub fn build_reg_file_content(entries: &[RegistryEntry]) -> String {
    let mut out = String::from("Windows Registry Editor Version 5.00\r\n");
    if entries.is_empty() {
        return out;
    }

    // Group entries by normalized key while preserving first-seen key ordering.
    let mut groups: Vec<(String, Vec<&RegistryEntry>)> = Vec::new();
    let mut key_positions: HashMap<String, usize> = HashMap::new();

    for entry in entries {
        let norm_key = normalize_registry_key(&entry.key);
        if norm_key.is_empty() {
            continue;
        }
        if let Some(&idx) = key_positions.get(&norm_key) {
            groups[idx].1.push(entry);
        } else {
            let idx = groups.len();
            key_positions.insert(norm_key.clone(), idx);
            groups.push((norm_key, vec![entry]));
        }
    }

    for (key, items) in groups {
        out.push_str("\r\n[");
        out.push_str(&key);
        out.push_str("]\r\n");

        for entry in items {
            let name_trimmed = entry.value_name.trim();
            if name_trimmed.is_empty() || name_trimmed == "@" {
                out.push_str("@=");
            } else {
                out.push('"');
                out.push_str(&escape_reg_string(name_trimmed));
                out.push_str("\"=");
            }
            out.push_str(&format_reg_value(&entry.value_type, &entry.data));
            out.push_str("\r\n");
        }
    }

    out
}

/// Recursively compute total size in bytes of all files in `cache_dir`.
pub fn installer_cache_size_bytes(cache_dir: &Path) -> u64 {
    if !cache_dir.exists() {
        return 0;
    }
    let mut total = 0u64;
    for entry in WalkDir::new(cache_dir).follow_links(false).into_iter().flatten() {
        if entry.file_type().is_file()
            && let Ok(meta) = entry.metadata()
        {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Delete all cached installer files and subdirectories inside `cache_dir` (keeping `cache_dir` itself).
pub fn clear_installer_cache(cache_dir: &Path) -> Result<()> {
    if !cache_dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(cache_dir)
        .with_context(|| format!("reading installer cache directory {}", cache_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            fs::remove_dir_all(&path)
                .with_context(|| format!("removing cached directory {}", path.display()))?;
        } else {
            fs::remove_file(&path)
                .with_context(|| format!("removing cached file {}", path.display()))?;
        }
    }
    Ok(())
}

/// Format a byte count into a human-readable string (e.g. `"512 B"`, `"1.5 KB"`, `"24.3 MB"`, `"1.25 GB"`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    if bytes < 1024 {
        format!("{} B", bytes)
    } else if (bytes as f64) < MB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else if (bytes as f64) < GB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{:.2} GB", bytes as f64 / GB)
    }
}

// =============================================================================
// Internal Pipeline Helpers
// =============================================================================

fn check_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        return Err(anyhow!("Installation cancelled by user."));
    }
    Ok(())
}

fn load_existing_bottle(engine: &WineEngine, name: &str) -> Result<BottleInfo> {
    let default_name = fs::read_link(engine.user.default_bottle_symlink())
        .ok()
        .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(ToString::to_string));

    let private_dir = engine.user.bottles_dir.join(name);
    if private_dir.is_dir() {
        return engine.load_bottle(name, &private_dir, false, default_name.as_deref());
    }

    for managed_dir in &engine.user.managed_bottles_dirs {
        let candidate = managed_dir.join(name);
        if candidate.is_dir() {
            return engine.load_bottle(name, &candidate, true, None);
        }
    }

    Err(anyhow!(
        "Bottle '{}' was not found in {}",
        name,
        engine.user.bottles_dir.display()
    ))
}

fn is_dependency_installed(bottle: &BottleInfo, dep: &AppProfile) -> bool {
    if crate::detector::AppDetector::is_app_installed(dep, bottle) {
        return true;
    }
    let dep_name = dep.name.trim();
    if dep_name.is_empty() {
        return false;
    }
    bottle.installed_software.iter().any(|sw| {
        let disp = sw.display_name.trim();
        !disp.is_empty() && disp.eq_ignore_ascii_case(dep_name)
    })
}

fn select_download_url(app: &AppProfile, is_64bit: bool) -> Option<String> {
    let primary = if is_64bit {
        app.download_url64.as_deref().or(app.download_url.as_deref())
    } else {
        app.download_url.as_deref().or(app.download_url64.as_deref())
    };
    primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

#[allow(clippy::too_many_arguments)]
fn run_dependency_install(
    engine: &WineEngine,
    bottle: &BottleInfo,
    dep: &AppProfile,
    url: &str,
    cancel: &Arc<AtomicBool>,
    start_frac: f64,
    end_frac: f64,
    on_progress: &mut impl FnMut(InstallProgress),
) -> Result<()> {
    check_cancelled(cancel)?;
    let mid_frac = start_frac + (end_frac - start_frac) * 0.45;
    let downloaded = download_installer_cached(
        &engine.user.installer_cache_dir,
        url,
        dep,
        cancel,
        start_frac,
        mid_frac,
        on_progress,
    )?;

    check_cancelled(cancel)?;
    let (prepared, mut temp_guard) = prepare_installer(
        engine,
        bottle,
        &downloaded,
        &dep.install_profile,
        &[],
        "cx_dep",
        cancel,
        |line| {
            on_progress(InstallProgress::new(
                mid_frac,
                format!("Preparing dependency '{}'...", dep.name),
                Some(line),
            ));
        },
    )?;

    let env_vars = assemble_install_env(&dep.install_profile, &[]);
    apply_pre_install_setup(
        engine,
        bottle,
        &dep.install_profile,
        &env_vars,
        cancel,
        |line| {
            on_progress(InstallProgress::new(
                mid_frac,
                format!("Preparing dependency '{}'...", dep.name),
                Some(line),
            ));
        },
    )?;

    match prepared {
        PreparedInstaller::Completed { summary_log } => {
            on_progress(InstallProgress::new(
                mid_frac + (end_frac - mid_frac) * 0.75,
                format!("Installed dependency '{}'.", dep.name),
                Some(summary_log),
            ));
        }
        PreparedInstaller::Dispatch {
            path: resolved_installer,
            unpacked: unpacked_from_archive,
        } => {
            let treat_as = if unpacked_from_archive {
                None
            } else {
                dep.install_profile.installer_treat_as.as_deref()
            };
            let dispatch_kind = detect_dispatch_kind(&resolved_installer, treat_as);
            let options = if !dep.install_profile.installer_silent_options.is_empty() {
                &dep.install_profile.installer_silent_options
            } else {
                &dep.install_profile.installer_options
            };

            if let Some(out) = dispatch_installer(
                engine,
                bottle,
                &resolved_installer,
                dispatch_kind,
                treat_as,
                options,
                &env_vars,
                false,
                "",
                None,
                cancel,
                |line| {
                    on_progress(InstallProgress::new(
                        mid_frac + (end_frac - mid_frac) * 0.5,
                        format!("Installing dependency '{}'...", dep.name),
                        Some(line),
                    ));
                },
            )? && !is_installer_success_code(out.status_code)
            {
                return Err(anyhow!(
                    "Dependency '{}' exited with code {}{}",
                    dep.name,
                    out.status_code,
                    format_stderr_suffix(&out.stderr)
                ));
            }
        }
    }

    apply_post_install_tweaks(engine, bottle, dep, &env_vars, cancel, |line| {
        on_progress(InstallProgress::new(
            end_frac,
            format!("Finalizing dependency '{}'...", dep.name),
            Some(line),
        ));
    })?;

    if let Some(guard) = temp_guard.take() {
        guard.cleanup_now();
    }

    Ok(())
}

fn download_installer_cached(
    cache_dir: &Path,
    url: &str,
    app: &AppProfile,
    cancel: &Arc<AtomicBool>,
    start_frac: f64,
    end_frac: f64,
    on_progress: &mut impl FnMut(InstallProgress),
) -> Result<PathBuf> {
    check_cancelled(cancel)?;
    fs::create_dir_all(cache_dir)
        .with_context(|| format!("creating installer cache directory {}", cache_dir.display()))?;

    let filename = derive_cache_filename(url, app);
    let dest_path = cache_dir.join(&filename);

    let cached_hit = [
        dest_path.clone(),
        cache_dir.join(format!("{}.exe", filename)),
        cache_dir.join(format!("{}.msi", filename)),
        cache_dir.join(format!("{}.zip", filename)),
        cache_dir.join(format!("{}.cab", filename)),
    ]
    .into_iter()
    .find(|p| fs::metadata(p).map(|m| m.is_file() && m.len() > 0).unwrap_or(false));

    if let Some(hit) = cached_hit {
        let len = fs::metadata(&hit).map(|m| m.len()).unwrap_or(0);
        on_progress(InstallProgress::new(
            end_frac,
            format!("Using cached installer '{}'...", filename),
            Some(format!(
                "Reusing cached installer {} ({})",
                hit.display(),
                format_bytes(len)
            )),
        ));
        return Ok(hit);
    }

    let part_path = cache_dir.join(format!("{}.part", filename));
    let _ = fs::remove_file(&part_path);

    on_progress(InstallProgress::new(
        start_frac,
        format!("Downloading '{}'...", app.name),
        Some(format!("Downloading {} -> {}", url, dest_path.display())),
    ));

    let mut child = Command::new("/usr/bin/curl")
        .arg("-fL")
        .arg("--progress-bar")
        .arg("-o")
        .arg(&part_path)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawning /usr/bin/curl for {}", url))?;

    let stderr_pipe = child.stderr.take();
    let (tx, rx) = mpsc::channel::<f64>();
    let stderr_thread = thread::spawn(move || -> String {
        let mut collected = String::new();
        if let Some(mut reader) = stderr_pipe {
            let mut buf = [0u8; 512];
            let mut chunk_buf = String::new();
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&buf[..n]);
                collected.push_str(&text);
                chunk_buf.push_str(&text);
                if let Some(pct) = parse_curl_percent(&chunk_buf) {
                    let _ = tx.send(pct);
                }
                if chunk_buf.len() > 256 {
                    let keep_from = chunk_buf.len().saturating_sub(64);
                    if chunk_buf.is_char_boundary(keep_from) {
                        chunk_buf = chunk_buf[keep_from..].to_string();
                    } else {
                        chunk_buf.clear();
                    }
                }
            }
        }
        collected
    });

    let mut last_pct: f64 = 0.0;
    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_thread.join();
            let _ = fs::remove_file(&part_path);
            return Err(anyhow!("Installation cancelled by user."));
        }

        while let Ok(pct) = rx.try_recv() {
            if (pct - last_pct).abs() >= 1.0 {
                last_pct = pct;
                let frac = start_frac + (end_frac - start_frac) * (pct / 100.0).clamp(0.0, 1.0);
                on_progress(InstallProgress::new(
                    frac,
                    format!("Downloading '{}' ({:.0}%)...", app.name, pct),
                    None,
                ));
            }
        }

        match child.try_wait()? {
            Some(status) => break status,
            None => thread::sleep(Duration::from_millis(80)),
        }
    };

    let stderr_text = stderr_thread.join().unwrap_or_default();

    if !status.success() {
        let _ = fs::remove_file(&part_path);
        return Err(anyhow!(
            "Failed to download {} (curl exit {}){}",
            url,
            status.code().unwrap_or(-1),
            format_stderr_suffix(&stderr_text)
        ));
    }

    let size = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        let _ = fs::remove_file(&part_path);
        return Err(anyhow!("Downloaded file from {} was empty.", url));
    }

    // If the redirect URL had no file extension (e.g. `.../redirect/steamMSI` -> `SteamSetup.exe`),
    // sniff magic bytes so Wine receives the proper `.exe` / `.msi` / `.zip` / `.cab` extension.
    let final_path = if dest_path.extension().is_none() {
        if let Some(ext) = sniff_installer_extension(&part_path) {
            cache_dir.join(format!("{}.{}", filename, ext))
        } else {
            dest_path
        }
    } else {
        dest_path
    };

    fs::rename(&part_path, &final_path).with_context(|| {
        format!(
            "moving downloaded installer {} to {}",
            part_path.display(),
            final_path.display()
        )
    })?;

    on_progress(InstallProgress::new(
        end_frac,
        format!("Downloaded '{}' ({})", filename, format_bytes(size)),
        Some(format!(
            "Download complete: {} ({})",
            final_path.display(),
            format_bytes(size)
        )),
    ));

    Ok(final_path)
}

fn sniff_installer_extension(path: &Path) -> Option<&'static str> {
    let mut file = File::open(path).ok()?;
    let mut magic = [0u8; 8];
    let n = file.read(&mut magic).ok()?;
    if n >= 2 && &magic[..2] == b"MZ" {
        return Some("exe");
    }
    if n >= 8 && magic[..8] == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] {
        return Some("msi");
    }
    if n >= 4 && &magic[..4] == b"PK\x03\x04" {
        return Some("zip");
    }
    if n >= 4 && &magic[..4] == b"MSCF" {
        return Some("cab");
    }
    None
}

fn derive_cache_filename(url: &str, app: &AppProfile) -> String {
    let without_frag = url.split('#').next().unwrap_or(url);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let raw_seg = without_query
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or("installer.bin");

    let sanitized: String = raw_seg
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();

    let hash = fnv1a_64(url.as_bytes());
    let short_hash = format!("{:08x}", (hash & 0xffff_ffff) as u32);

    // If URL path segment has no extension, check if `installer_treat_as` provides one.
    let base_name = if !sanitized.contains('.') {
        if let Some(treat) = app.install_profile.installer_treat_as.as_deref() {
            let trimmed = treat.trim();
            if trimmed.starts_with('.') {
                format!("{}{}", sanitized, trimmed)
            } else if let Some(ext) = Path::new(trimmed).extension().and_then(|e| e.to_str()) {
                format!("{}.{}", sanitized, ext)
            } else {
                sanitized
            }
        } else {
            sanitized
        }
    } else {
        sanitized
    };

    format!("{}_{}", short_hash, base_name)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn parse_curl_percent(text: &str) -> Option<f64> {
    // Curl `--progress-bar` prints lines like `########  42.3%`
    let idx = text.rfind('%')?;
    let prefix = &text[..idx];
    let num_start = prefix
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let val = prefix[num_start..].trim().parse::<f64>().ok()?;
    if (0.0..=100.0).contains(&val) {
        Some(val)
    } else {
        None
    }
}

fn detect_archive_kind(path: &Path, treat_as: Option<&str>) -> Option<ArchiveKind> {
    if let Some(treat) = treat_as
        && let Some(kind) = archive_kind_from_name(treat)
    {
        return Some(kind);
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && let Some(kind) = archive_kind_from_name(name)
    {
        return Some(kind);
    }

    // Sniff magic bytes for extensionless redirect downloads.
    let mut file = File::open(path).ok()?;
    let mut magic = [0u8; 8];
    let n = file.read(&mut magic).ok()?;
    let slice = &magic[..n];
    if slice.len() >= 4 && &slice[..4] == b"PK\x03\x04" {
        return Some(ArchiveKind::Zip);
    }
    if slice.len() >= 2 && slice[0] == 0x1f && slice[1] == 0x8b {
        return Some(ArchiveKind::TarGz);
    }
    if slice.len() >= 3 && &slice[..3] == b"BZh" {
        return Some(ArchiveKind::TarBz2);
    }
    if slice.len() >= 4 && &slice[..4] == b"MSCF" {
        return Some(ArchiveKind::Cab);
    }

    None
}

fn archive_kind_from_name(name: &str) -> Option<ArchiveKind> {
    let lower = name.trim().to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(ArchiveKind::TarGz)
    } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") {
        Some(ArchiveKind::TarBz2)
    } else if lower.ends_with(".tar") {
        Some(ArchiveKind::Tar)
    } else if lower.ends_with(".zip") {
        Some(ArchiveKind::Zip)
    } else if lower.ends_with(".cab") {
        Some(ArchiveKind::Cab)
    } else {
        None
    }
}

fn unpack_archive(
    archive_path: &Path,
    dest_dir: &Path,
    kind: ArchiveKind,
    cx_root: Option<&Path>,
    cancel: &Arc<AtomicBool>,
) -> Result<()> {
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("creating extraction directory {}", dest_dir.display()))?;

    match kind {
        ArchiveKind::Zip => unpack_zip_safely(archive_path, dest_dir, cancel),
        ArchiveKind::TarGz => {
            let file = File::open(archive_path)
                .with_context(|| format!("opening tar.gz {}", archive_path.display()))?;
            let decoder = GzDecoder::new(BufReader::new(file));
            unpack_tar_safely(tar::Archive::new(decoder), dest_dir, cancel)
        }
        ArchiveKind::TarBz2 => {
            let file = File::open(archive_path)
                .with_context(|| format!("opening tar.bz2 {}", archive_path.display()))?;
            let decoder = BzDecoder::new(BufReader::new(file));
            unpack_tar_safely(tar::Archive::new(decoder), dest_dir, cancel)
        }
        ArchiveKind::Tar => {
            let file = File::open(archive_path)
                .with_context(|| format!("opening tar {}", archive_path.display()))?;
            unpack_tar_safely(tar::Archive::new(BufReader::new(file)), dest_dir, cancel)
        }
        ArchiveKind::Cab => unpack_cab(archive_path, dest_dir, cx_root, cancel),
    }
}

fn unpack_zip_safely(archive_path: &Path, dest_dir: &Path, cancel: &AtomicBool) -> Result<()> {
    let file = File::open(archive_path)
        .with_context(|| format!("opening zip archive {}", archive_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("reading zip archive {}", archive_path.display()))?;

    for i in 0..archive.len() {
        check_cancelled(cancel)?;
        let mut entry = archive.by_index(i)?;
        let Some(rel_path) = entry.enclosed_name() else {
            continue;
        };
        let target = dest_dir.join(&rel_path);

        if entry.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)
                .with_context(|| format!("creating extracted file {}", target.display()))?;
            std::io::copy(&mut entry, &mut out)?;
        }
    }

    Ok(())
}

fn unpack_tar_safely<R: Read>(
    mut archive: tar::Archive<R>,
    dest_dir: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    for entry_res in archive.entries()? {
        check_cancelled(cancel)?;
        let mut entry = entry_res?;
        let rel = entry.path()?.into_owned();
        if !is_safe_relative_path(&rel) {
            continue;
        }
        let target = dest_dir.join(&rel);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.header().entry_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            entry.unpack(&target)?;
        }
    }
    Ok(())
}

fn is_safe_relative_path(path: &Path) -> bool {
    if path.is_absolute() {
        return false;
    }
    for comp in path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    true
}

fn unpack_cab(
    archive_path: &Path,
    dest_dir: &Path,
    cx_root: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<()> {
    unpack_cab_with_opts(archive_path, dest_dir, cx_root, false, cancel)
}

fn unpack_cab_with_opts(
    archive_path: &Path,
    dest_dir: &Path,
    cx_root: Option<&Path>,
    lowercase: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    let cabextract_bin = cx_root
        .map(|root| root.join("bin/cabextract"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("cabextract"));

    let mut cmd = Command::new(&cabextract_bin);
    cmd.arg("-q");
    if lowercase {
        cmd.arg("-L");
    }
    cmd.arg("-d")
        .arg(dest_dir)
        .arg(archive_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawning {} for {}", cabextract_bin.display(), archive_path.display()))?;

    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("Installation cancelled by user."));
        }
        match child.try_wait()? {
            Some(status) => break status,
            None => thread::sleep(Duration::from_millis(50)),
        }
    };

    if !status.success() {
        let output = child.wait_with_output().ok();
        let stderr = output
            .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
            .unwrap_or_default();
        return Err(anyhow!(
            "cabextract failed (exit {}){}",
            status.code().unwrap_or(-1),
            format_stderr_suffix(&stderr)
        ));
    }

    Ok(())
}

fn is_self_extracting_profile(profile: &InstallProfile) -> bool {
    profile.self_extract_threshold.is_some()
        || !profile.self_extract_options.is_empty()
        || !profile.self_extract_silent_options.is_empty()
}

fn is_exe_file(path: &Path, treat_as: Option<&str>) -> bool {
    if let Some(treat) = treat_as {
        let lower = treat.trim().to_ascii_lowercase();
        if lower.ends_with(".exe") {
            return true;
        }
    }
    if path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("exe"))
        .unwrap_or(false)
    {
        return true;
    }
    sniff_installer_extension(path) == Some("exe")
}

fn dir_has_any_file(dir: &Path) -> bool {
    WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .flatten()
        .any(|e| e.file_type().is_file())
}

fn is_font_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            ext.eq_ignore_ascii_case("ttf")
                || ext.eq_ignore_ascii_case("otf")
                || ext.eq_ignore_ascii_case("ttc")
        })
        .unwrap_or(false)
}

fn collect_font_files(dir: &Path) -> Vec<PathBuf> {
    let mut fonts: Vec<PathBuf> = WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file() && is_font_file(e.path()))
        .map(|e| e.path().to_path_buf())
        .collect();
    fonts.sort_by(|a, b| {
        a.to_string_lossy()
            .to_ascii_lowercase()
            .cmp(&b.to_string_lossy().to_ascii_lowercase())
    });
    fonts
}

fn all_extracted_files_are_fonts(dir: &Path) -> bool {
    let mut saw_file = false;
    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        if entry.file_type().is_file() {
            saw_file = true;
            if !is_font_file(entry.path()) {
                return false;
            }
        }
    }
    saw_file
}

fn copy_all_fonts_to_bottle(
    bottle: &BottleInfo,
    extract_dir: &Path,
    mut log: impl FnMut(String),
) -> Result<usize> {
    let fonts = collect_font_files(extract_dir);
    let fonts_dir = bottle.drive_c().join("windows/Fonts");
    fs::create_dir_all(&fonts_dir)
        .with_context(|| format!("creating Fonts directory {}", fonts_dir.display()))?;
    let mut installed = 0usize;
    for font_path in fonts {
        let Some(fname) = font_path.file_name() else {
            continue;
        };
        let dest = fonts_dir.join(fname);
        fs::copy(&font_path, &dest).with_context(|| {
            format!(
                "copying font {} to {}",
                font_path.display(),
                dest.display()
            )
        })?;
        log(format!(
            "Installed font '{}' into {}",
            fname.to_string_lossy(),
            fonts_dir.display()
        ));
        installed += 1;
    }
    Ok(installed)
}

fn unix_to_z_win_path(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let win_rest = abs.to_string_lossy().replace('/', "\\");
    format!("Z:\\{}", win_rest.trim_start_matches('\\'))
}

fn replace_extract_dir_placeholder(arg: &str, extract_dir_win: &str) -> String {
    const NEEDLE: &str = "%extractdir%";
    let lower = arg.to_ascii_lowercase();
    if !lower.contains(NEEDLE) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + extract_dir_win.len());
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(NEEDLE) {
        out.push_str(&arg[pos..pos + rel]);
        out.push_str(extract_dir_win);
        pos += rel + NEEDLE.len();
    }
    out.push_str(&arg[pos..]);
    out
}

fn resolve_bottle_user_dir(drive_c: &Path) -> String {
    let users_dir = drive_c.join("users");
    if let Ok(entries) = fs::read_dir(&users_dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir()
                && let Some(name) = entry.file_name().to_str()
                && !name.eq_ignore_ascii_case("Public")
                && !name.starts_with('.')
            {
                return format!("users/{}", name);
            }
        }
    }
    "users/crossover".to_string()
}

/// Resolve a CrossTie `<filestocopy><dst>` path (expanding `%WinDir%`, `%System32%`,
/// `%ProgramFiles%`, `%SystemDrive%`, `%AppData%`, etc.) to a host path inside `bottle.drive_c()`.
/// Returns `(resolved_path, dst_hint_is_dir)`.
pub(crate) fn resolve_bottle_dst_path(bottle: &BottleInfo, raw_dst: &str) -> (PathBuf, bool) {
    let trimmed = raw_dst.trim();
    let trailing_sep = trimmed.ends_with('/') || trimmed.ends_with('\\');
    let norm = trimmed.replace('\\', "/");
    let drive_c = bottle.drive_c();

    let user_profile_rel = resolve_bottle_user_dir(&drive_c);
    let pf_rel = if !bottle.is_32bit && drive_c.join("Program Files (x86)").is_dir() {
        "Program Files (x86)"
    } else {
        "Program Files"
    };

    let (base_rel, rest, is_known_dir_var): (&str, &str, bool) = if norm.starts_with('%') {
        if let Some(end_pct) = norm[1..].find('%') {
            let var_name = &norm[1..1 + end_pct];
            let remainder = norm[2 + end_pct..].trim_start_matches('/');
            if var_name.eq_ignore_ascii_case("appdata") {
                let appdata_rel = format!("{}/AppData/Roaming", user_profile_rel);
                return finish_bottle_dst_path(
                    &drive_c,
                    &appdata_rel,
                    remainder,
                    trailing_sep,
                    true,
                );
            }
            let mapped = match var_name.to_ascii_lowercase().as_str() {
                "windir" | "systemroot" | "windows" => Some("windows"),
                "system32" | "winsysdir" | "winsysdir64" => Some("windows/system32"),
                "syswow64" => Some("windows/syswow64"),
                "programfiles" => Some(pf_rel),
                "programfiles64" => Some("Program Files"),
                "programfiles32" | "programfiles(x86)" => Some("Program Files (x86)"),
                "systemdrive" => Some(""),
                "temp" | "tmp" => Some("windows/temp"),
                "userprofile" => Some(user_profile_rel.as_str()),
                "allusersprofile" | "programdata" => Some("ProgramData"),
                "startmenu" => Some("ProgramData/Microsoft/Windows/Start Menu/Programs"),
                _ => None,
            };
            if let Some(m) = mapped {
                (m, remainder, true)
            } else {
                ("", norm.as_str(), false)
            }
        } else {
            ("", norm.as_str(), false)
        }
    } else if norm.len() >= 2
        && norm.as_bytes()[0].eq_ignore_ascii_case(&b'c')
        && norm.as_bytes()[1] == b':'
    {
        let remainder = norm[2..].trim_start_matches('/');
        ("", remainder, remainder.is_empty())
    } else {
        ("", norm.trim_start_matches('/'), false)
    };

    finish_bottle_dst_path(&drive_c, base_rel, rest, trailing_sep, is_known_dir_var)
}

fn finish_bottle_dst_path(
    drive_c: &Path,
    base_rel: &str,
    rest: &str,
    trailing_sep: bool,
    is_known_dir_var: bool,
) -> (PathBuf, bool) {
    let mut path = drive_c.to_path_buf();
    let mut segments: Vec<String> = Vec::new();
    for seg in base_rel.split('/').chain(rest.split('/')) {
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        segments.push(seg.to_string());
    }
    if segments.len() >= 2
        && segments[0].eq_ignore_ascii_case("windows")
        && segments[1].eq_ignore_ascii_case("fonts")
    {
        segments[0] = "windows".to_string();
        segments[1] = "Fonts".to_string();
    }
    for seg in &segments {
        path.push(seg);
    }

    let is_fonts_dir = segments.len() == 2
        && segments[0].eq_ignore_ascii_case("windows")
        && segments[1].eq_ignore_ascii_case("Fonts");
    let dst_hint_dir = trailing_sep || (is_known_dir_var && rest.is_empty()) || is_fonts_dir;
    (path, dst_hint_dir)
}

fn copy_file_to_target(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating destination directory {}", parent.display()))?;
    }
    fs::copy(src, dst)
        .with_context(|| format!("copying {} to {}", src.display(), dst.display()))?;
    Ok(())
}

/// Copy files matching `<filestocopy>` specs from `source_dir` into the bottle.
pub(crate) fn execute_files_to_copy(
    bottle: &BottleInfo,
    source_dir: &Path,
    source_installer: Option<&Path>,
    specs: &[FileCopySpec],
    mut log: impl FnMut(String),
) -> Result<usize> {
    if specs.is_empty() {
        return Ok(0);
    }

    let mut all_files: Vec<(usize, String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(source_dir).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path().to_path_buf();
        let Ok(rel) = path.strip_prefix(source_dir) else {
            continue;
        };
        let rel_norm = rel.to_string_lossy().replace('\\', "/");
        let depth = rel.components().count();
        all_files.push((depth, rel_norm, path));
    }
    all_files.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
    });

    let match_opts = MatchOptions {
        case_sensitive: false,
        require_literal_separator: false,
        require_literal_leading_dot: false,
    };

    let mut copied = 0usize;

    for spec in specs {
        let raw_glob = spec.glob.trim();
        let raw_dst = spec.dst.trim();
        if raw_glob.is_empty() || raw_dst.is_empty() {
            continue;
        }

        let (dst_path, dst_hint_dir) = resolve_bottle_dst_path(bottle, raw_dst);

        if raw_glob.eq_ignore_ascii_case(":installer:") {
            if let Some(inst) = source_installer
                && inst.is_file()
            {
                let target = if dst_hint_dir || dst_path.is_dir() {
                    let fname = inst
                        .file_name()
                        .unwrap_or_else(|| std::ffi::OsStr::new("installer"));
                    dst_path.join(fname)
                } else {
                    dst_path
                };
                copy_file_to_target(inst, &target)?;
                log(format!(
                    "Copied installer {} -> {}",
                    inst.display(),
                    target.display()
                ));
                copied += 1;
            }
            continue;
        }

        let glob_norm = raw_glob
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_string();
        if glob_norm.is_empty() {
            continue;
        }

        // Recursive copy of entire extracted tree (`*`)
        if glob_norm == "*" {
            if all_files.len() == 1
                && !dst_hint_dir
                && !dst_path.is_dir()
                && dst_path.extension().is_some()
            {
                let src = &all_files[0].2;
                copy_file_to_target(src, &dst_path)?;
                log(format!("Copied {} -> {}", src.display(), dst_path.display()));
                copied += 1;
            } else {
                for (_, rel_norm, src) in &all_files {
                    let target = dst_path.join(rel_norm);
                    copy_file_to_target(src, &target)?;
                    copied += 1;
                }
                if !all_files.is_empty() {
                    log(format!(
                        "Copied {} file(s) from archive into {}",
                        all_files.len(),
                        dst_path.display()
                    ));
                }
            }
            continue;
        }

        // Subdirectory recursive copy (`subdir/*`)
        if let Some(dir_prefix) = glob_norm.strip_suffix("/*")
            && !dir_prefix.contains('*')
            && !dir_prefix.contains('?')
            && !dir_prefix.contains('[')
        {
            let prefix_lower = format!("{}/", dir_prefix.to_ascii_lowercase());
            let mut sub_copied = 0usize;
            for (_, rel_norm, src) in &all_files {
                let rel_lower = rel_norm.to_ascii_lowercase();
                if rel_lower.starts_with(&prefix_lower) {
                    let sub_rel = &rel_norm[prefix_lower.len()..];
                    if sub_rel.is_empty() {
                        continue;
                    }
                    let target = dst_path.join(sub_rel);
                    copy_file_to_target(src, &target)?;
                    copied += 1;
                    sub_copied += 1;
                }
            }
            if sub_copied > 0 {
                log(format!(
                    "Copied {} file(s) from '{}' into {}",
                    sub_copied,
                    dir_prefix,
                    dst_path.display()
                ));
            }
            continue;
        }

        // Standard case-insensitive file / wildcard match
        let has_slash = glob_norm.contains('/');
        let has_wild = glob_norm.contains('*') || glob_norm.contains('?') || glob_norm.contains('[');
        let pattern = if has_wild {
            Pattern::new(&glob_norm).ok()
        } else {
            None
        };

        let mut matched: Vec<&PathBuf> = Vec::new();
        for (_, rel_norm, path) in &all_files {
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let target_str = if has_slash { rel_norm.as_str() } else { file_name };
            let is_match = if let Some(ref pat) = pattern {
                pat.matches_with(target_str, match_opts)
            } else {
                target_str.eq_ignore_ascii_case(&glob_norm)
            };
            if is_match {
                matched.push(path);
            }
        }

        if !matched.is_empty() {
            let target_is_dir = dst_hint_dir || dst_path.is_dir() || matched.len() > 1;
            for src in matched {
                let target = if target_is_dir {
                    let fname = src
                        .file_name()
                        .unwrap_or_else(|| std::ffi::OsStr::new("file"));
                    dst_path.join(fname)
                } else {
                    dst_path.clone()
                };
                copy_file_to_target(src, &target)?;
                log(format!(
                    "Copied '{}' -> {}",
                    src.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file"),
                    target.display()
                ));
                copied += 1;
            }
        } else if !has_wild {
            // Check if glob matched a subdirectory inside `source_dir`
            let prefix_lower = format!("{}/", glob_norm.to_ascii_lowercase());
            let dir_name = glob_norm.rsplit('/').next().unwrap_or(&glob_norm);
            let mut sub_copied = 0usize;
            for (_, rel_norm, src) in &all_files {
                let rel_lower = rel_norm.to_ascii_lowercase();
                if rel_lower.starts_with(&prefix_lower) {
                    let sub_rel = &rel_norm[prefix_lower.len()..];
                    let target = if dst_hint_dir || dst_path.is_dir() {
                        dst_path.join(dir_name).join(sub_rel)
                    } else {
                        dst_path.join(sub_rel)
                    };
                    copy_file_to_target(src, &target)?;
                    copied += 1;
                    sub_copied += 1;
                }
            }
            if sub_copied > 0 {
                log(format!(
                    "Copied directory '{}' ({} file(s)) into {}",
                    glob_norm,
                    sub_copied,
                    dst_path.display()
                ));
            }
        }
    }

    Ok(copied)
}

fn finalize_extracted_dir(
    bottle: &BottleInfo,
    extract_dir: &Path,
    source_path: &Path,
    profile: &InstallProfile,
    mut log: impl FnMut(String),
) -> Result<PreparedInstaller> {
    let copied_count = execute_files_to_copy(
        bottle,
        extract_dir,
        Some(source_path),
        &profile.files_to_copy,
        &mut log,
    )?;

    if profile
        .installer_globs
        .iter()
        .any(|g| g.trim().eq_ignore_ascii_case(":stop:"))
    {
        return Ok(PreparedInstaller::Completed {
            summary_log: format!(
                "Copied {} file(s) from '{}' (installer stopped per CrossTie profile).",
                copied_count,
                source_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("archive")
            ),
        });
    }

    let located = find_installer_in_dir(
        extract_dir,
        &profile.installer_globs,
        &profile.local_installer_globs,
    );

    let has_fonts = !collect_font_files(extract_dir).is_empty();
    let is_font_install = match &located {
        Some(path) => is_font_file(path) || all_extracted_files_are_fonts(extract_dir),
        None => has_fonts,
    };

    if is_font_install {
        let installed_fonts = copy_all_fonts_to_bottle(bottle, extract_dir, &mut log)?;
        return Ok(PreparedInstaller::Completed {
            summary_log: format!(
                "Installed {} font file(s) directly into bottle Fonts folder.",
                installed_fonts
            ),
        });
    }

    if let Some(path) = located {
        log(format!("Found unpacked installer: {}", path.display()));
        return Ok(PreparedInstaller::Dispatch {
            path,
            unpacked: true,
        });
    }

    if copied_count > 0 {
        return Ok(PreparedInstaller::Completed {
            summary_log: format!(
                "Copied {} file(s) from extracted archive into bottle.",
                copied_count
            ),
        });
    }

    Err(anyhow!(
        "No installer executable found inside archive {}",
        source_path.display()
    ))
}

#[allow(clippy::too_many_arguments)]
fn prepare_installer(
    engine: &WineEngine,
    bottle: &BottleInfo,
    installer_raw_path: &Path,
    profile: &InstallProfile,
    extra_env: &[(String, String)],
    temp_prefix: &str,
    cancel: &Arc<AtomicBool>,
    mut log: impl FnMut(String),
) -> Result<(PreparedInstaller, Option<TempDirGuard>)> {
    check_cancelled(cancel)?;

    // 1. Standard archive (.zip, .cab, .tar.gz, .tar.bz2, .tar)
    if let Some(archive_kind) =
        detect_archive_kind(installer_raw_path, profile.installer_treat_as.as_deref())
    {
        let ts = unix_timestamp_millis();
        let extract_dir = bottle
            .drive_c()
            .join("windows/temp")
            .join(format!("{}_{}", temp_prefix, ts));
        fs::create_dir_all(&extract_dir).with_context(|| {
            format!(
                "creating temp extraction directory {}",
                extract_dir.display()
            )
        })?;
        let guard = TempDirGuard::new(extract_dir.clone());

        log(format!(
            "Extracting {:?} archive {} into {}",
            archive_kind,
            installer_raw_path.display(),
            extract_dir.display()
        ));

        unpack_archive(
            installer_raw_path,
            &extract_dir,
            archive_kind,
            Some(&engine.engine.cx_root),
            cancel,
        )?;
        check_cancelled(cancel)?;

        let prepared =
            finalize_extracted_dir(bottle, &extract_dir, installer_raw_path, profile, &mut log)?;
        return Ok((prepared, Some(guard)));
    }

    // 2. Self-extracting .exe (e.g. Microsoft Core Fonts CAB SFX or Wine SFX)
    if is_exe_file(installer_raw_path, profile.installer_treat_as.as_deref())
        && is_self_extracting_profile(profile)
    {
        let ts = unix_timestamp_millis();
        let extract_dir = bottle
            .drive_c()
            .join("windows/temp")
            .join(format!("cx_sfx_{}", ts));
        fs::create_dir_all(&extract_dir).with_context(|| {
            format!(
                "creating self-extract temp directory {}",
                extract_dir.display()
            )
        })?;
        let guard = TempDirGuard::new(extract_dir.clone());

        log(format!(
            "Extracting self-extracting executable {} into {}",
            installer_raw_path.display(),
            extract_dir.display()
        ));

        // Fast zero-GUI path: try cabextract -q -L -d <extract_dir> <exe> first.
        let cab_extracted = match unpack_cab_with_opts(
            installer_raw_path,
            &extract_dir,
            Some(&engine.engine.cx_root),
            true,
            cancel,
        ) {
            Ok(()) => dir_has_any_file(&extract_dir),
            Err(err) => {
                if cancel.load(Ordering::SeqCst) {
                    return Err(err);
                }
                log(format!(
                    "cabextract could not unpack '{}' ({}); falling back to Wine self-extraction...",
                    installer_raw_path.display(),
                    err
                ));
                false
            }
        };

        if cab_extracted {
            log(format!(
                "Extracted '{}' silently via cabextract.",
                installer_raw_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("installer.exe")
            ));
        } else {
            // Fallback: run the .exe under Wine with self_extract_options + self_extract_silent_options,
            // replacing %ExtractDir% with the Windows Z:\... path of extract_dir.
            check_cancelled(cancel)?;
            let z_extract_dir = unix_to_z_win_path(&extract_dir);
            let mut sfx_args: Vec<String> = Vec::with_capacity(
                profile.self_extract_options.len() + profile.self_extract_silent_options.len(),
            );
            for opt in profile
                .self_extract_options
                .iter()
                .chain(profile.self_extract_silent_options.iter())
            {
                sfx_args.push(replace_extract_dir_placeholder(opt, &z_extract_dir));
            }
            let env_vars = assemble_install_env(profile, extra_env);
            let win_exe = unix_to_win_path(bottle, installer_raw_path);
            let opts = RunOptions {
                bottle: bottle.name.clone(),
                command: win_exe,
                extra_args: sfx_args,
                workdir: Some(unix_to_win_path(bottle, &extract_dir)),
                env_vars,
                create_log_file: false,
                log_channels: String::new(),
                log_file_path: None,
                use_start: false,
                new_console: false,
            };
            let out = run_cancellable_wine_command(engine, bottle, opts, cancel)?;
            if !dir_has_any_file(&extract_dir) {
                if !is_installer_success_code(out.status_code) {
                    return Err(anyhow!(
                        "Self-extracting installer '{}' failed with exit code {}{}",
                        installer_raw_path.display(),
                        out.status_code,
                        format_stderr_suffix(&out.stderr)
                    ));
                }
                return Ok((
                    PreparedInstaller::Completed {
                        summary_log: format!(
                            "Self-extracting installer completed directly (exit code {}).",
                            out.status_code
                        ),
                    },
                    Some(guard),
                ));
            }
        }

        check_cancelled(cancel)?;
        let prepared =
            finalize_extracted_dir(bottle, &extract_dir, installer_raw_path, profile, &mut log)?;
        return Ok((prepared, Some(guard)));
    }

    // 3. Direct non-archive installer file (handle any `:installer:` files_to_copy if present)
    if profile
        .files_to_copy
        .iter()
        .any(|f| f.glob.trim().eq_ignore_ascii_case(":installer:"))
    {
        let parent_dir = installer_raw_path
            .parent()
            .unwrap_or_else(|| Path::new("."));
        let copied = execute_files_to_copy(
            bottle,
            parent_dir,
            Some(installer_raw_path),
            &profile.files_to_copy,
            &mut log,
        )?;
        if profile
            .installer_globs
            .iter()
            .any(|g| g.trim().eq_ignore_ascii_case(":stop:"))
        {
            return Ok((
                PreparedInstaller::Completed {
                    summary_log: format!("Copied {} installer file(s) into bottle.", copied),
                },
                None,
            ));
        }
    }

    Ok((
        PreparedInstaller::Dispatch {
            path: installer_raw_path.to_path_buf(),
            unpacked: false,
        },
        None,
    ))
}

/// Locate an installer inside an extracted directory using `installer_globs` (and `local_installer_globs`),
/// falling back to the first `.exe` or `.msi` found.
pub(crate) fn find_installer_in_dir(
    dir: &Path,
    installer_globs: &[String],
    local_installer_globs: &[String],
) -> Option<PathBuf> {
    let mut files: Vec<(usize, String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path().to_path_buf();
        let Ok(rel) = path.strip_prefix(dir) else {
            continue;
        };
        let rel_norm = rel.to_string_lossy().replace('\\', "/");
        let depth = rel.components().count();
        files.push((depth, rel_norm, path));
    }

    // Deterministic ordering: shallowest first, then case-insensitive relative path.
    files.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
    });

    let match_opts = MatchOptions {
        case_sensitive: false,
        require_literal_separator: false,
        require_literal_leading_dot: false,
    };

    // 1. Try explicit installer_globs, then local_installer_globs.
    for glob_list in [installer_globs, local_installer_globs] {
        for raw_glob in glob_list {
            let g = raw_glob.trim().replace('\\', "/");
            if g.is_empty() {
                continue;
            }
            let has_slash = g.contains('/');
            let has_wild = g.contains('*') || g.contains('?') || g.contains('[');
            let pattern = if has_wild {
                Pattern::new(&g).ok()
            } else {
                None
            };

            for (_, rel_norm, path) in &files {
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                let target = if has_slash {
                    rel_norm.as_str()
                } else {
                    file_name
                };
                let matched = if let Some(ref pat) = pattern {
                    pat.matches_with(target, match_opts)
                } else {
                    target.eq_ignore_ascii_case(&g)
                };
                if matched {
                    return Some(path.clone());
                }
            }
        }
    }

    // 2. Fallback: first `.exe` or `.msi` (preferring setup/install-named executables).
    let mut exe_msi: Vec<&(usize, String, PathBuf)> = files
        .iter()
        .filter(|(_, _, p)| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("msi"))
                .unwrap_or(false)
        })
        .collect();

    exe_msi.sort_by_key(|(depth, rel_norm, p)| {
        let fname = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let setup_rank: u8 = if fname.starts_with("setup") || fname.starts_with("install") {
            0
        } else {
            1
        };
        (setup_rank, *depth, rel_norm.to_ascii_lowercase())
    });

    exe_msi.first().map(|(_, _, p)| p.clone())
}

fn detect_dispatch_kind(path: &Path, treat_as: Option<&str>) -> DispatchKind {
    if let Some(treat) = treat_as
        && let Some(kind) = dispatch_kind_from_name(treat)
    {
        return kind;
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && let Some(kind) = dispatch_kind_from_name(name)
    {
        return kind;
    }

    // Magic-byte sniffing fallback for extensionless files (e.g. redirect URLs).
    if let Ok(mut file) = File::open(path) {
        let mut magic = [0u8; 8];
        if let Ok(n) = file.read(&mut magic) {
            let slice = &magic[..n];
            // OLE Compound Document -> .msi / .msp
            if slice.len() >= 8 && slice == b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1" {
                return DispatchKind::Msi;
            }
            // TrueType / OpenType / TTC font
            if slice.len() >= 4
                && (&slice[..4] == b"\x00\x01\x00\x00"
                    || &slice[..4] == b"OTTO"
                    || &slice[..4] == b"ttcf")
            {
                return DispatchKind::Font;
            }
            // PE executable ("MZ")
            if slice.len() >= 2 && &slice[..2] == b"MZ" {
                return DispatchKind::Executable;
            }
        }
    }

    DispatchKind::Executable
}

fn dispatch_kind_from_name(name: &str) -> Option<DispatchKind> {
    let lower = name.trim().to_ascii_lowercase();
    if lower.ends_with(".msi") {
        Some(DispatchKind::Msi)
    } else if lower.ends_with(".msp") {
        Some(DispatchKind::Msp)
    } else if lower.ends_with(".msu") {
        Some(DispatchKind::Msu)
    } else if lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc") {
        Some(DispatchKind::Font)
    } else if lower.ends_with(".exe")
        || lower.ends_with(".com")
        || lower.ends_with(".bat")
        || lower.ends_with(".cmd")
    {
        Some(DispatchKind::Executable)
    } else {
        None
    }
}

fn assemble_install_env(
    profile: &InstallProfile,
    extra_env: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env_map: Vec<(String, String)> = Vec::new();
    let mut dll_override_parts: Vec<String> = Vec::new();

    for (dll, mode) in &profile.dll_overrides {
        let dll = dll.trim();
        let mode = mode.trim();
        if !dll.is_empty() {
            dll_override_parts.push(format!("{}={}", dll, mode));
        }
    }

    let mut upsert = |k: &str, v: &str| {
        if k.eq_ignore_ascii_case("WINEDLLOVERRIDES") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                dll_override_parts.push(trimmed.to_string());
            }
            return;
        }
        if let Some(existing) = env_map.iter_mut().find(|(ek, _)| ek == k) {
            existing.1 = v.to_string();
        } else {
            env_map.push((k.to_string(), v.to_string()));
        }
    };

    for (k, v) in &profile.pre_install_env {
        upsert(k, v);
    }
    for (k, v) in &profile.installer_env {
        upsert(k, v);
    }
    for (k, v) in extra_env {
        upsert(k, v);
    }

    if !dll_override_parts.is_empty() {
        env_map.push((
            "WINEDLLOVERRIDES".to_string(),
            dll_override_parts.join(";"),
        ));
    }

    env_map
}

fn apply_pre_install_setup(
    engine: &WineEngine,
    bottle: &BottleInfo,
    profile: &InstallProfile,
    env_vars: &[(String, String)],
    cancel: &Arc<AtomicBool>,
    mut log: impl FnMut(String),
) -> Result<()> {
    check_cancelled(cancel)?;

    // 1. Apply pre_install_registry entries via temporary .reg file -> regedit.exe -
    if !profile.pre_install_registry.is_empty() {
        log(format!(
            "Applying {} pre-install registry entry/entries...",
            profile.pre_install_registry.len()
        ));
        let reg_content = build_reg_file_content(&profile.pre_install_registry);
        let temp_dir = bottle.drive_c().join("windows/temp");
        let _ = fs::create_dir_all(&temp_dir);
        let reg_file_path = temp_dir.join(format!("cx_pre_reg_{}.reg", unix_timestamp_millis()));
        let _ = fs::write(&reg_file_path, &reg_content);

        let res = run_regedit_pipe(engine, bottle, &reg_content, env_vars, cancel);
        let _ = fs::remove_file(&reg_file_path);

        match res {
            Ok(out) if out.status_code == 0 => {
                log("Pre-install registry applied.".into());
            }
            Ok(out) => {
                log(format!(
                    "Warning: pre-install regedit exited with code {}{}",
                    out.status_code,
                    format_stderr_suffix(&out.stderr)
                ));
            }
            Err(err) => {
                if cancel.load(Ordering::SeqCst) {
                    return Err(err);
                }
                log(format!("Warning: pre-install regedit failed: {}", err));
            }
        }
    }

    // 2. Remove pre_rm_fake_dlls from system32 / syswow64
    if !profile.pre_rm_fake_dlls.is_empty() {
        let dirs = [
            bottle.drive_c().join("windows/system32"),
            bottle.drive_c().join("windows/syswow64"),
        ];
        for dll in &profile.pre_rm_fake_dlls {
            check_cancelled(cancel)?;
            let dll_trimmed = dll.trim();
            if dll_trimmed.is_empty() {
                continue;
            }
            let with_ext = if dll_trimmed.to_ascii_lowercase().ends_with(".dll") {
                dll_trimmed.to_string()
            } else {
                format!("{}.dll", dll_trimmed)
            };

            for dir in &dirs {
                if !dir.is_dir() {
                    continue;
                }
                if let Some(found) = find_file_case_insensitive(dir, &with_ext)
                    .or_else(|| find_file_case_insensitive(dir, dll_trimmed))
                    && fs::remove_file(&found).is_ok()
                {
                    log(format!("Removed fake DLL: {}", found.display()));
                }
            }
        }
    }

    Ok(())
}

fn find_file_case_insensitive(dir: &Path, filename: &str) -> Option<PathBuf> {
    let direct = dir.join(filename);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && name.eq_ignore_ascii_case(filename)
            && entry.path().is_file()
        {
            return Some(entry.path());
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn dispatch_installer(
    engine: &WineEngine,
    bottle: &BottleInfo,
    installer_path: &Path,
    kind: DispatchKind,
    treat_as: Option<&str>,
    installer_options: &[String],
    env_vars: &[(String, String)],
    create_log_file: bool,
    log_channels: &str,
    log_file_path: Option<&Path>,
    cancel: &Arc<AtomicBool>,
    mut log: impl FnMut(String),
) -> Result<Option<ExecOutput>> {
    check_cancelled(cancel)?;

    match kind {
        DispatchKind::Font => {
            let fonts_dir = bottle.drive_c().join("windows/Fonts");
            fs::create_dir_all(&fonts_dir)
                .with_context(|| format!("creating Fonts directory {}", fonts_dir.display()))?;
            let target_name = treat_as
                .map(str::trim)
                .filter(|t| !t.is_empty() && !t.starts_with('.'))
                .and_then(|t| Path::new(t).file_name().and_then(|n| n.to_str()))
                .map(ToString::to_string)
                .or_else(|| {
                    installer_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| "font.ttf".to_string());
            let dest = fonts_dir.join(&target_name);
            fs::copy(installer_path, &dest).with_context(|| {
                format!(
                    "copying font {} to {}",
                    installer_path.display(),
                    dest.display()
                )
            })?;
            log(format!("Installed font '{}' into {}", target_name, fonts_dir.display()));
            Ok(None)
        }
        DispatchKind::Msi => {
            let win_path = unix_to_win_path(bottle, installer_path);
            let mut extra_args = vec!["/i".to_string(), win_path];
            extra_args.extend(installer_options.iter().cloned());
            let opts = RunOptions {
                bottle: bottle.name.clone(),
                command: "msiexec.exe".to_string(),
                extra_args,
                workdir: installer_path
                    .parent()
                    .map(|p| unix_to_win_path(bottle, p)),
                env_vars: env_vars.to_vec(),
                create_log_file,
                log_channels: log_channels.to_string(),
                log_file_path: log_file_path.map(Path::to_path_buf),
                use_start: false,
                new_console: false,
            };
            let out = run_cancellable_wine_command(engine, bottle, opts, cancel)?;
            Ok(Some(out))
        }
        DispatchKind::Msp => {
            let win_path = unix_to_win_path(bottle, installer_path);
            let mut extra_args = vec!["/p".to_string(), win_path];
            extra_args.extend(installer_options.iter().cloned());
            let opts = RunOptions {
                bottle: bottle.name.clone(),
                command: "msiexec.exe".to_string(),
                extra_args,
                workdir: installer_path
                    .parent()
                    .map(|p| unix_to_win_path(bottle, p)),
                env_vars: env_vars.to_vec(),
                create_log_file,
                log_channels: log_channels.to_string(),
                log_file_path: log_file_path.map(Path::to_path_buf),
                use_start: false,
                new_console: false,
            };
            let out = run_cancellable_wine_command(engine, bottle, opts, cancel)?;
            Ok(Some(out))
        }
        DispatchKind::Msu => {
            let win_path = unix_to_win_path(bottle, installer_path);
            let mut extra_args = vec![win_path];
            extra_args.extend(installer_options.iter().cloned());
            let opts = RunOptions {
                bottle: bottle.name.clone(),
                command: "wusa.exe".to_string(),
                extra_args,
                workdir: installer_path
                    .parent()
                    .map(|p| unix_to_win_path(bottle, p)),
                env_vars: env_vars.to_vec(),
                create_log_file,
                log_channels: log_channels.to_string(),
                log_file_path: log_file_path.map(Path::to_path_buf),
                use_start: false,
                new_console: false,
            };
            let out = run_cancellable_wine_command(engine, bottle, opts, cancel)?;
            Ok(Some(out))
        }
        DispatchKind::Executable => {
            let win_path = unix_to_win_path(bottle, installer_path);
            let opts = RunOptions {
                bottle: bottle.name.clone(),
                command: win_path,
                extra_args: installer_options.to_vec(),
                workdir: installer_path
                    .parent()
                    .map(|p| unix_to_win_path(bottle, p)),
                env_vars: env_vars.to_vec(),
                create_log_file,
                log_channels: log_channels.to_string(),
                log_file_path: log_file_path.map(Path::to_path_buf),
                use_start: false,
                new_console: true,
            };
            let out = run_cancellable_wine_command(engine, bottle, opts, cancel)?;
            Ok(Some(out))
        }
    }
}

fn launch_steam_install(
    engine: &WineEngine,
    bottle: &BottleInfo,
    steam_id: &str,
    env_vars: &[(String, String)],
    req: &InstallRequest,
    cancel: &Arc<AtomicBool>,
) -> Result<ExecOutput> {
    let steam_url = format!("steam://install/{}", steam_id);
    let helper_candidates = [
        engine.engine.cx_root.join("lib/wine/x86_64-windows/steamurlhelper.exe"),
        engine.engine.cx_root.join("lib/wine/i386-windows/steamurlhelper.exe"),
        bottle.drive_c().join("windows/system32/steamurlhelper.exe"),
    ];

    let opts = if helper_candidates.iter().any(|p| p.is_file()) {
        RunOptions {
            bottle: bottle.name.clone(),
            command: "steamurlhelper.exe".to_string(),
            extra_args: vec![steam_url],
            workdir: None,
            env_vars: env_vars.to_vec(),
            create_log_file: req.create_log_file,
            log_channels: req.log_channels.clone(),
            log_file_path: req.log_file_path.clone(),
            use_start: false,
            new_console: false,
        }
    } else {
        RunOptions {
            bottle: bottle.name.clone(),
            command: "cmd.exe".to_string(),
            extra_args: vec!["/c".to_string(), "start".to_string(), steam_url],
            workdir: None,
            env_vars: env_vars.to_vec(),
            create_log_file: req.create_log_file,
            log_channels: req.log_channels.clone(),
            log_file_path: req.log_file_path.clone(),
            use_start: false,
            new_console: false,
        }
    };

    run_cancellable_wine_command(engine, bottle, opts, cancel)
}

fn apply_post_install_tweaks(
    engine: &WineEngine,
    bottle: &BottleInfo,
    app: &AppProfile,
    env_vars: &[(String, String)],
    cancel: &Arc<AtomicBool>,
    mut log: impl FnMut(String),
) -> Result<()> {
    let profile = &app.install_profile;

    // 1. Simulated Windows reboot
    if profile.post_install_reboot {
        check_cancelled(cancel)?;
        log("Simulating Windows reboot...".into());
        if let Err(err) = engine.simulate_reboot(bottle) {
            log(format!("Warning: simulate_reboot failed: {}", err));
        }
    }

    // 2. Register DLLs via regsvr32.exe /s <dll>
    for dll in &profile.post_register_dlls {
        check_cancelled(cancel)?;
        let dll_trimmed = dll.trim();
        if dll_trimmed.is_empty() {
            continue;
        }
        log(format!("Registering DLL '{}'...", dll_trimmed));
        match engine.run_wl_app(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            "regsvr32.exe",
            &["/s", dll_trimmed],
            env_vars,
            true,
        ) {
            Ok(out) if out.status_code == 0 => {}
            Ok(out) => {
                log(format!(
                    "Warning: regsvr32 '{}' exited with code {}{}",
                    dll_trimmed,
                    out.status_code,
                    format_stderr_suffix(&out.stderr)
                ));
            }
            Err(err) => {
                log(format!("Warning: regsvr32 '{}' failed: {}", dll_trimmed, err));
            }
        }
    }

    // 3. Apply post_install_registry via regedit.exe -
    if !profile.post_install_registry.is_empty() {
        check_cancelled(cancel)?;
        log(format!(
            "Applying {} post-install registry entry/entries...",
            profile.post_install_registry.len()
        ));
        let reg_content = build_reg_file_content(&profile.post_install_registry);
        match run_regedit_pipe(engine, bottle, &reg_content, env_vars, cancel) {
            Ok(out) if out.status_code == 0 => {
                log("Post-install registry applied.".into());
            }
            Ok(out) => {
                log(format!(
                    "Warning: post-install regedit exited with code {}{}",
                    out.status_code,
                    format_stderr_suffix(&out.stderr)
                ));
            }
            Err(err) => {
                if cancel.load(Ordering::SeqCst) {
                    return Err(err);
                }
                log(format!("Warning: post-install regedit failed: {}", err));
            }
        }
    }

    // 4. Create launchers for lnk_files via engine.save_command_as_launcher
    for lnk in &profile.lnk_files {
        check_cancelled(cancel)?;
        if lnk.target.trim().is_empty() {
            continue;
        }
        let name = derive_lnk_name(lnk, &app.name);
        let target = expand_windows_placeholders(bottle, &lnk.target);
        let workdir_expanded = expand_windows_placeholders(bottle, &lnk.workdir);
        let workdir_opt = if workdir_expanded.trim().is_empty() {
            None
        } else {
            Some(workdir_expanded.as_str())
        };
        log(format!("Creating launcher '{}' -> {}", name, target));
        if let Err(err) = engine.save_command_as_launcher(
            bottle,
            &name,
            &target,
            lnk.args.trim(),
            workdir_opt,
        ) {
            log(format!("Warning: failed to create launcher '{}': {}", name, err));
        }
    }

    Ok(())
}

fn run_cancellable_wine_command(
    engine: &WineEngine,
    bottle: &BottleInfo,
    opts: RunOptions,
    cancel: &Arc<AtomicBool>,
) -> Result<ExecOutput> {
    check_cancelled(cancel)?;

    let engine_clone = engine.clone();
    let bottle_clone = bottle.clone();
    let (tx, rx) = mpsc::channel::<Result<ExecOutput>>();

    thread::spawn(move || {
        let res = engine_clone.run_command(&bottle_clone, &opts, true);
        let _ = tx.send(res);
    });

    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = engine.force_quit_bottle(bottle);
            return Err(anyhow!("Installation cancelled by user."));
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(anyhow!("Wine command worker terminated unexpectedly."));
            }
        }
    }
}

fn run_regedit_pipe(
    engine: &WineEngine,
    bottle: &BottleInfo,
    reg_script: &str,
    extra_env: &[(String, String)],
    cancel: &Arc<AtomicBool>,
) -> Result<ExecOutput> {
    check_cancelled(cancel)?;

    let env_map = engine.build_wine_env(
        &bottle.name,
        &bottle.path,
        !bottle.is_32bit,
        extra_env,
        None,
    );

    let mut cmd = Command::new(engine.engine.wineloader());
    let wrapper = engine.engine.winewrapper();
    if wrapper.is_file() {
        cmd.arg(wrapper);
        cmd.arg("--run");
        cmd.arg("--");
    }
    cmd.arg("regedit.exe");
    cmd.arg("-");
    cmd.env_clear();
    cmd.envs(&env_map);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawning regedit.exe for bottle '{}'", bottle.name))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(reg_script.as_bytes())
            .context("writing .reg script to regedit stdin")?;
    }

    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("Installation cancelled by user."));
        }
        match child.try_wait()? {
            Some(_) => break,
            None => thread::sleep(Duration::from_millis(50)),
        }
    }

    let output = child.wait_with_output().context("collecting regedit.exe output")?;
    Ok(ExecOutput {
        status_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        log_file: None,
    })
}

fn unix_to_win_path(bottle: &BottleInfo, path: &Path) -> String {
    let drive_c = bottle.drive_c();
    if let Ok(rel) = path.strip_prefix(&drive_c) {
        let joined = rel.to_string_lossy().replace('/', "\\");
        return format!("C:\\{}", joined.trim_start_matches('\\'));
    }

    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let win_rest = abs.to_string_lossy().replace('/', "\\");
    format!("Z:\\{}", win_rest.trim_start_matches('\\'))
}

fn derive_lnk_name(lnk: &LnkSpec, fallback: &str) -> String {
    let raw = lnk.shortcut.trim();
    if raw.is_empty() {
        return fallback.to_string();
    }
    let last = raw
        .rsplit(['/', '\\'])
        .find(|s| !s.trim().is_empty())
        .unwrap_or(fallback)
        .trim();
    let stripped = last
        .strip_suffix(".lnk")
        .or_else(|| last.strip_suffix(".LNK"))
        .unwrap_or(last);
    if stripped.is_empty() {
        fallback.to_string()
    } else {
        stripped.to_string()
    }
}

fn expand_windows_placeholders(bottle: &BottleInfo, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let pf_default = if !bottle.is_32bit && bottle.drive_c().join("Program Files (x86)").is_dir() {
        "C:\\Program Files (x86)"
    } else {
        "C:\\Program Files"
    };
    let expanded = trimmed
        .replace("%ProgramFiles64%", "C:\\Program Files")
        .replace("%ProgramFiles32%", "C:\\Program Files (x86)")
        .replace("%ProgramFiles(x86)%", "C:\\Program Files (x86)")
        .replace("%ProgramFiles%", pf_default)
        .replace("%SystemRoot%", "C:\\windows")
        .replace("%Windows%", "C:\\windows")
        .replace("%System32%", "C:\\windows\\system32")
        .replace(
            "%StartMenu%",
            "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs",
        );
    expanded.replace('/', "\\")
}

fn is_installer_success_code(code: i32) -> bool {
    // 0 = ERROR_SUCCESS, 3010 = ERROR_SUCCESS_REBOOT_REQUIRED, 1641 = ERROR_SUCCESS_REBOOT_INITIATED
    code == 0 || code == 3010 || code == 1641
}

fn format_stderr_suffix(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        let preview: String = trimmed.chars().take(400).collect();
        format!(": {}", preview)
    }
}

fn unix_timestamp_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

// =============================================================================
// Registry Formatting Helpers
// =============================================================================

fn normalize_registry_key(raw: &str) -> String {
    let cleaned = raw.trim().replace('/', "\\");
    let trimmed = cleaned.trim_matches('\\');
    if trimmed.is_empty() {
        return String::new();
    }

    let (hive, rest) = match trimmed.split_once('\\') {
        Some((h, r)) => (h, Some(r)),
        None => (trimmed, None),
    };

    let full_hive = match hive.to_ascii_uppercase().as_str() {
        "HKCU" | "HKEY_CURRENT_USER" => "HKEY_CURRENT_USER",
        "HKLM" | "HKEY_LOCAL_MACHINE" => "HKEY_LOCAL_MACHINE",
        "HKCR" | "HKEY_CLASSES_ROOT" => "HKEY_CLASSES_ROOT",
        "HKU" | "HKEY_USERS" => "HKEY_USERS",
        "HKCC" | "HKEY_CURRENT_CONFIG" => "HKEY_CURRENT_CONFIG",
        _ => hive,
    };

    match rest {
        Some(r) if !r.is_empty() => format!("{}\\{}", full_hive, r),
        _ => full_hive.to_string(),
    }
}

fn escape_reg_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn format_reg_value(value_type: &str, data: &str) -> String {
    let vt = value_type.trim().to_ascii_uppercase();
    match vt.as_str() {
        "REG_DWORD" | "DWORD" => {
            let cleaned = data
                .trim()
                .strip_prefix("dword:")
                .unwrap_or(data.trim())
                .trim();
            let parsed = if let Some(hex_str) = cleaned
                .strip_prefix("0x")
                .or_else(|| cleaned.strip_prefix("0X"))
            {
                u32::from_str_radix(hex_str, 16).ok()
            } else {
                u32::from_str_radix(cleaned, 16)
                    .ok()
                    .or_else(|| cleaned.parse::<u32>().ok())
            };
            match parsed {
                Some(v) => format!("dword:{:08x}", v),
                None => format!("dword:{}", cleaned),
            }
        }
        "REG_BINARY" | "BINARY" => {
            let cleaned = data.trim().strip_prefix("hex:").unwrap_or(data.trim());
            format!("hex:{}", cleaned)
        }
        "REG_EXPAND_SZ" => {
            let cleaned = data
                .trim()
                .strip_prefix("hex(2):")
                .unwrap_or(data.trim());
            if is_hex_byte_list(cleaned) {
                format!("hex(2):{}", cleaned)
            } else {
                format!("hex(2):{}", encode_utf16le_hex(cleaned, false))
            }
        }
        "REG_MULTI_SZ" => {
            let cleaned = data
                .trim()
                .strip_prefix("hex(7):")
                .unwrap_or(data.trim());
            if is_hex_byte_list(cleaned) {
                format!("hex(7):{}", cleaned)
            } else {
                format!("hex(7):{}", encode_utf16le_hex(cleaned, true))
            }
        }
        "DELETE" => "-".to_string(),
        _ => format!("\"{}\"", escape_reg_string(data)),
    }
}

fn is_hex_byte_list(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    s.split(',')
        .all(|tok| {
            let t = tok.trim();
            t.len() == 2 && t.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

fn encode_utf16le_hex(s: &str, multi: bool) -> String {
    let mut bytes: Vec<u8> = Vec::with_capacity((s.len() + 2) * 2);
    if multi {
        for part in s.split('\n') {
            for unit in part.encode_utf16() {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            bytes.extend_from_slice(&[0u8, 0u8]);
        }
        bytes.extend_from_slice(&[0u8, 0u8]);
    } else {
        for unit in s.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&[0u8, 0u8]);
    }
    bytes
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<Vec<_>>()
        .join(",")
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "{}-{}-{}",
            prefix,
            std::process::id(),
            unix_timestamp_millis()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn build_reg_file_content_formats_hives_types_and_groups() {
        let entries = vec![
            RegistryEntry {
                key: r"HKCU\Software\Valve\Steam".into(),
                value_name: "DisableHW".into(),
                value_type: "REG_DWORD".into(),
                data: "1".into(),
            },
            RegistryEntry {
                key: "HKEY_CURRENT_USER/Software/Valve/Steam".into(),
                value_name: "InstallPath".into(),
                value_type: "REG_SZ".into(),
                data: r#"C:\Program Files\"Steam""#.into(),
            },
            RegistryEntry {
                key: r"HKLM\Software\TestApp".into(),
                value_name: "".into(),
                value_type: "REG_SZ".into(),
                data: "DefaultVal".into(),
            },
            RegistryEntry {
                key: r"HKLM\Software\TestApp".into(),
                value_name: "RawData".into(),
                value_type: "REG_BINARY".into(),
                data: "de,ad,be,ef".into(),
            },
            RegistryEntry {
                key: r"HKLM\Software\TestApp".into(),
                value_name: "ExpandVal".into(),
                value_type: "REG_EXPAND_SZ".into(),
                data: "A".into(),
            },
        ];

        let reg = build_reg_file_content(&entries);
        assert!(reg.starts_with("Windows Registry Editor Version 5.00\r\n"));
        // Both HKCU and HKEY_CURRENT_USER/Software/Valve/Steam must be grouped under one section.
        assert_eq!(
            reg.matches("[HKEY_CURRENT_USER\\Software\\Valve\\Steam]").count(),
            1
        );
        assert!(reg.contains("\"DisableHW\"=dword:00000001\r\n"));
        assert!(reg.contains("\"InstallPath\"=\"C:\\\\Program Files\\\\\\\"Steam\\\"\"\r\n"));
        assert!(reg.contains("[HKEY_LOCAL_MACHINE\\Software\\TestApp]\r\n"));
        assert!(reg.contains("@=\"DefaultVal\"\r\n"));
        assert!(reg.contains("\"RawData\"=hex:de,ad,be,ef\r\n"));
        assert!(reg.contains("\"ExpandVal\"=hex(2):41,00,00,00\r\n"));
    }

    #[test]
    fn format_bytes_covers_all_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MB");
        assert_eq!(format_bytes(5 * 1024 * 1024 + 512 * 1024), "5.5 MB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.00 GB");
        assert_eq!(format_bytes(2_684_354_560), "2.50 GB");
    }

    #[test]
    fn zip_extraction_and_glob_installer_detection() {
        let root = unique_temp_dir("cx-catalog-zip-test");
        let zip_path = root.join("bundle.zip");
        let extract_dir = root.join("unpacked");

        // Create a zip containing nested files and multiple executables.
        {
            let file = File::create(&zip_path).expect("create zip");
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();

            writer.start_file("readme.txt", opts).unwrap();
            writer.write_all(b"hello").unwrap();

            writer.start_file("bin/helper.exe", opts).unwrap();
            writer.write_all(b"MZhelper").unwrap();

            writer.start_file("installer/MyApp_Setup_2026.EXE", opts).unwrap();
            writer.write_all(b"MZsetup").unwrap();

            writer.start_file("installer/extra.msi", opts).unwrap();
            writer.write_all(b"msi").unwrap();

            writer.finish().unwrap();
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let kind = detect_archive_kind(&zip_path, None);
        assert_eq!(kind, Some(ArchiveKind::Zip));

        unpack_archive(&zip_path, &extract_dir, ArchiveKind::Zip, None, &cancel)
            .expect("unpack zip");

        // 1. Case-insensitive wildcard glob match
        let matched = find_installer_in_dir(
            &extract_dir,
            &["*setup*.exe".to_string()],
            &[],
        )
        .expect("should match setup glob");
        assert_eq!(
            matched.file_name().and_then(|n| n.to_str()),
            Some("MyApp_Setup_2026.EXE")
        );

        // 2. Relative-path glob match
        let matched_rel = find_installer_in_dir(
            &extract_dir,
            &["installer/*.msi".to_string()],
            &[],
        )
        .expect("should match relative path glob");
        assert_eq!(
            matched_rel.file_name().and_then(|n| n.to_str()),
            Some("extra.msi")
        );

        // 3. Fallback when no globs match -> finds an .exe/.msi
        let fallback = find_installer_in_dir(&extract_dir, &[], &[])
            .expect("should fall back to exe/msi");
        assert!(fallback.is_file());
        let ext = fallback
            .extension()
            .and_then(|e| e.to_str())
            .unwrap()
            .to_ascii_lowercase();
        assert!(ext == "exe" || ext == "msi");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn installer_cache_size_and_clear() {
        let cache = unique_temp_dir("cx-catalog-cache-test");
        let missing = cache.join("does-not-exist");
        assert_eq!(installer_cache_size_bytes(&missing), 0);
        clear_installer_cache(&missing).expect("clear nonexistent cache is ok");

        fs::write(cache.join("a.exe"), vec![0u8; 1000]).unwrap();
        let nested = cache.join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("b.msi"), vec![1u8; 2500]).unwrap();

        assert_eq!(installer_cache_size_bytes(&cache), 3500);

        clear_installer_cache(&cache).expect("clear cache");
        assert!(cache.is_dir(), "cache root dir should still exist");
        assert_eq!(installer_cache_size_bytes(&cache), 0);

        let _ = fs::remove_dir_all(&cache);
    }

    #[test]
    fn files_to_copy_and_font_extraction_install_silently_without_wine() {
        let root = unique_temp_dir("cx-catalog-sfx-fonts");
        let bottle_dir = root.join("bottle");
        fs::create_dir_all(bottle_dir.join("drive_c/windows/system32")).unwrap();

        let bottle = BottleInfo {
            name: "FontTest".to_string(),
            path: bottle_dir.clone(),
            bottle_id: "FontTest".to_string(),
            template: BottleTemplate::Win10_64,
            wine_arch: "win64".to_string(),
            version: "26.3.0".to_string(),
            timestamp: String::new(),
            is_published: false,
            is_32bit: false,
            needs_upgrade: false,
            is_running: false,
            is_busy: false,
            status: String::new(),
            creator_appid: None,
            settings: cx_core::BottleSettings::default(),
            launchers: Vec::new(),
            control_panels: Vec::new(),
            installed_software: Vec::new(),
        };

        // 1. Simulated Microsoft Core Fonts CAB extraction (lowercase output from cabextract -L)
        let sfx_extract = root.join("sfx_extract");
        fs::create_dir_all(&sfx_extract).unwrap();
        fs::write(sfx_extract.join("trebuc.ttf"), b"\x00\x01\x00\x00reg").unwrap();
        fs::write(sfx_extract.join("trebucbd.ttf"), b"\x00\x01\x00\x00bold").unwrap();
        fs::write(sfx_extract.join("trebucbi.ttf"), b"\x00\x01\x00\x00bi").unwrap();
        fs::write(sfx_extract.join("trebucit.ttf"), b"\x00\x01\x00\x00it").unwrap();
        fs::write(sfx_extract.join("fontinst.exe"), b"MZfake").unwrap();
        fs::write(sfx_extract.join("helper.dll"), b"MZdll").unwrap();

        let profile = InstallProfile {
            installer_globs: vec!["trebuc.ttf".to_string()],
            self_extract_threshold: Some(330),
            self_extract_options: vec!["/T:%ExtractDir%".to_string(), "/C".to_string()],
            self_extract_silent_options: vec!["/Q".to_string()],
            files_to_copy: vec![
                FileCopySpec {
                    glob: "Trebucbd.ttf".to_string(),
                    dst: "%WinDir%/fonts/".to_string(),
                },
                FileCopySpec {
                    glob: "trebucbi.ttf".to_string(),
                    dst: "%WinDir%/fonts/".to_string(),
                },
                FileCopySpec {
                    glob: "trebucit.ttf".to_string(),
                    dst: "%WinDir%/fonts/".to_string(),
                },
                FileCopySpec {
                    glob: "helper.dll".to_string(),
                    dst: "%System32%".to_string(),
                },
            ],
            ..InstallProfile::default()
        };

        let result = finalize_extracted_dir(
            &bottle,
            &sfx_extract,
            &root.join("trebuc32.exe"),
            &profile,
            |_| {},
        )
        .expect("finalize Core Fonts SFX dir");
        assert!(
            matches!(result, PreparedInstaller::Completed { .. }),
            "Core Fonts SFX should complete silently without launching fontinst.exe"
        );

        let fonts_dir = bottle.drive_c().join("windows/Fonts");
        assert!(fonts_dir.join("trebuc.ttf").is_file());
        assert!(fonts_dir.join("trebucbd.ttf").is_file());
        assert!(fonts_dir.join("trebucbi.ttf").is_file());
        assert!(fonts_dir.join("trebucit.ttf").is_file());
        assert!(bottle.drive_c().join("windows/system32/helper.dll").is_file());

        // 2. Simulated SourceHanSansTC.zip archive containing nested .otf fonts and no .exe/.msi
        let zip_extract = root.join("zip_extract");
        fs::create_dir_all(zip_extract.join("OTF/TraditionalChinese")).unwrap();
        fs::write(
            zip_extract.join("OTF/TraditionalChinese/SourceHanSansTC-Regular.otf"),
            b"OTTOreg",
        )
        .unwrap();
        fs::write(
            zip_extract.join("OTF/TraditionalChinese/SourceHanSansTC-Bold.otf"),
            b"OTTObold",
        )
        .unwrap();
        fs::write(zip_extract.join("LICENSE.txt"), b"OFL").unwrap();

        let zip_profile = InstallProfile {
            installer_globs: vec!["SourceHanSansTC/SourceHanSansTC-Regular.otf".to_string()],
            files_to_copy: vec![FileCopySpec {
                glob: "OTF/TraditionalChinese/SourceHanSansTC-Bold.otf".to_string(),
                dst: "%WinDir%/fonts/".to_string(),
            }],
            ..InstallProfile::default()
        };

        let zip_result = finalize_extracted_dir(
            &bottle,
            &zip_extract,
            &root.join("SourceHanSansTC.zip"),
            &zip_profile,
            |_| {},
        )
        .expect("finalize SourceHanSans font zip dir");
        assert!(
            matches!(zip_result, PreparedInstaller::Completed { .. }),
            "Font zip archive should complete silently"
        );
        assert!(fonts_dir.join("SourceHanSansTC-Regular.otf").is_file());
        assert!(fonts_dir.join("SourceHanSansTC-Bold.otf").is_file());

        // 3. %ExtractDir% replacement and Z:\ path formatting
        let z_path = unix_to_z_win_path(Path::new("/tmp/cx_sfx_123"));
        assert_eq!(z_path, r"Z:\tmp\cx_sfx_123");
        assert_eq!(
            replace_extract_dir_placeholder("/T:%ExtractDir%", &z_path),
            r"/T:Z:\tmp\cx_sfx_123"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
