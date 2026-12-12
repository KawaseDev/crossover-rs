use anyhow::{Context, Result, anyhow};
use cx_core::{
    AppPreferences, BottleInfo, CustomEngineProfile, CxIni, EnginePaths, RunOptions, UserPaths,
    default_log_path,
};
use std::collections::HashMap;
use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

/// Direct Rust driver for the Wine / DXVK / DXMT / GPTK / MoltenVK runtime.
#[derive(Debug, Clone)]
pub struct WineEngine {
    pub engine: EnginePaths,
    pub user: UserPaths,
}

/// Captured output from executing a Wine command or wrapper.
#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub status_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub log_file: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct ResolvedRuntime {
    bin_dir: PathBuf,
    wineloader: PathBuf,
    wineserver: PathBuf,
    winewrapper: Option<PathBuf>,
    dll_path: String,
    lib64_path: Option<PathBuf>,
}

impl WineEngine {
    pub fn new(engine: EnginePaths, user: UserPaths) -> Self {
        Self { engine, user }
    }

    pub fn discover(prefs: &AppPreferences) -> Option<Self> {
        let engine = EnginePaths::discover(prefs.engine_root.as_deref())?;
        let user = UserPaths::from_prefs(prefs);
        Some(Self { engine, user })
    }

    /// Resolve either a bottle's custom `[Wine] EngineRoot` (Proton / Custom Wine / GPTK)
    /// or the default discovered CrossOver engine.
    fn resolve_runtime(&self, bottle_dir: &Path, is_64bit: bool) -> ResolvedRuntime {
        let conf_path = bottle_dir.join("cxbottle.conf");
        if let Ok(ini) = CxIni::load(&conf_path) {
            if let Some(custom_root) = ini
                .get("Wine", "EngineRoot")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Ok(profile) = CustomEngineProfile::inspect_directory(Path::new(custom_root))
                {
                    let dll_path = profile.dll_path_string(is_64bit);
                    return ResolvedRuntime {
                        bin_dir: profile.bin_dir(),
                        wineloader: profile.wineloader,
                        wineserver: profile.wineserver,
                        winewrapper: profile.winewrapper,
                        dll_path,
                        lib64_path: profile.lib64_path,
                    };
                }
            }
        }

        let wrapper = self.engine.winewrapper();
        ResolvedRuntime {
            bin_dir: self.engine.bin_dir(),
            wineloader: self.engine.wineloader(),
            wineserver: self.engine.wineserver(),
            winewrapper: wrapper.is_file().then_some(wrapper),
            dll_path: self.engine.wine_dll_path(is_64bit),
            lib64_path: self
                .engine
                .cx_root
                .join("lib64")
                .is_dir()
                .then(|| self.engine.cx_root.join("lib64")),
        }
    }

    /// Construct the complete environment map required to drive `wineloader` / `wineserver`
    /// for a given bottle (respecting per-bottle custom Wine/Proton engines) without any Perl/Python.
    pub fn build_wine_env(
        &self,
        bottle_name: &str,
        bottle_dir: &Path,
        is_64bit: bool,
        extra_env: &[(String, String)],
        log_channels: Option<&str>,
    ) -> HashMap<String, String> {
        let mut env_map: HashMap<String, String> = env::vars().collect();
        let rt = self.resolve_runtime(bottle_dir, is_64bit);

        let bin_dir = rt.bin_dir;
        let new_path = match env_map.get("PATH") {
            Some(existing) if !existing.is_empty() => {
                format!("{}:{}", bin_dir.display(), existing)
            }
            _ => bin_dir.to_string_lossy().into_owned(),
        };

        let wineloader = rt.wineloader.to_string_lossy().into_owned();
        env_map.insert(
            "CX_ROOT".into(),
            self.engine.cx_root.to_string_lossy().into_owned(),
        );
        env_map.insert(
            "CX_HOME".into(),
            self.user.cx_home.to_string_lossy().into_owned(),
        );
        env_map.insert("CX_BOTTLE".into(), bottle_name.to_string());
        env_map.insert(
            "WINEPREFIX".into(),
            bottle_dir.to_string_lossy().into_owned(),
        );
        env_map.insert("PATH".into(), new_path);
        env_map.insert("WINELOADER".into(), wineloader.clone());
        env_map.insert("CX_WINELOADER".into(), wineloader);
        env_map.insert(
            "WINESERVER".into(),
            rt.wineserver.to_string_lossy().into_owned(),
        );
        if !rt.dll_path.is_empty() {
            env_map.insert("WINEDLLPATH".into(), rt.dll_path);
        }
        if let Some(ref wrapper) = rt.winewrapper {
            env_map.insert(
                "WINEWRAPPER".into(),
                wrapper.to_string_lossy().into_owned(),
            );
        }
        if let Some(ref lib64) = rt.lib64_path {
            let lib64_s = lib64.to_string_lossy().into_owned();
            let merged_dyld = match env_map.get("DYLD_FALLBACK_LIBRARY_PATH") {
                Some(prev) if !prev.is_empty() => format!("{}:{}", lib64_s, prev),
                _ => lib64_s,
            };
            env_map.insert("DYLD_FALLBACK_LIBRARY_PATH".into(), merged_dyld);
        }
        env_map.insert(
            "CX_APPLEGPTK_LIBD3DSHARED_PATH".into(),
            self.engine
                .gptk_libd3dshared()
                .to_string_lossy()
                .into_owned(),
        );
        env_map.insert(
            "GST_PLUGIN_SYSTEM_PATH".into(),
            self.engine
                .gstreamer_plugins()
                .to_string_lossy()
                .into_owned(),
        );
        env_map.insert(
            "GST_REGISTRY".into(),
            self.user
                .gstreamer_registry()
                .to_string_lossy()
                .into_owned(),
        );
        env_map.insert("DOTNET_EnableWriteXorExecute".into(), "0".into());
        env_map.insert("ROSETTA_ADVERTISE_AVX".into(), "1".into());

        let debug_val = log_channels
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("-all");
        env_map.insert("WINEDEBUG".into(), debug_val.to_string());

        // Apply bottle-level [EnvironmentVariables] from cxbottle.conf
        let conf_path = bottle_dir.join("cxbottle.conf");
        if let Ok(ini) = CxIni::load(&conf_path) {
            for (k, v) in ini.section_entries("EnvironmentVariables") {
                if k == "CX_BOTTLE" || k == "WINEPREFIX" {
                    continue;
                }
                if k == "ROSETTA_ADVERTISE_AVX" {
                    let trimmed = v.trim();
                    if trimmed.is_empty() || trimmed == "0" {
                        env_map.remove("ROSETTA_ADVERTISE_AVX");
                    } else {
                        env_map.insert(k, v);
                    }
                } else {
                    env_map.insert(k, v);
                }
            }
        }

        // If explicit log_channels were requested, ensure they win over cxbottle.conf WINEDEBUG
        if let Some(ch) = log_channels.map(str::trim).filter(|s| !s.is_empty()) {
            env_map.insert("WINEDEBUG".into(), ch.to_string());
        }

        // Apply explicit caller overrides last
        for (k, v) in extra_env {
            if k == "ROSETTA_ADVERTISE_AVX" {
                let trimmed = v.trim();
                if trimmed.is_empty() || trimmed == "0" {
                    env_map.remove("ROSETTA_ADVERTISE_AVX");
                } else {
                    env_map.insert(k.clone(), v.clone());
                }
            } else {
                env_map.insert(k.clone(), v.clone());
            }
        }

        env_map
    }

    /// Invoke `$CX_ROOT/bin/wineloader $CX_ROOT/lib/wine/x86_64-windows/winewrapper.exe <mode_args...>`.
    pub fn run_wine_wrapper(
        &self,
        bottle: &BottleInfo,
        mode_args: &[&str],
        extra_env: &[(String, String)],
        log_channels: Option<&str>,
        log_file: Option<&Path>,
        wait: bool,
    ) -> Result<ExecOutput> {
        let env_map = self.build_wine_env(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            extra_env,
            log_channels,
        );

        let rt = self.resolve_runtime(&bottle.path, !bottle.is_32bit);
        let mut cmd = Command::new(&rt.wineloader);
        if let Some(ref wrapper) = rt.winewrapper {
            cmd.arg(wrapper);
            cmd.args(mode_args);
        } else {
            // Custom Wine / Proton engine without CrossOver's winewrapper.exe:
            // strip wrapper-specific flags and pass the command directly to wine/wine64.
            let mut is_start = false;
            let mut workdir: Option<&str> = None;
            let mut after_sep: Vec<&str> = Vec::new();
            let mut i = 0;
            while i < mode_args.len() {
                match mode_args[i] {
                    "--" => {
                        after_sep.extend_from_slice(&mode_args[i + 1..]);
                        break;
                    }
                    "--start" => is_start = true,
                    "--workdir" => {
                        if let Some(wd) = mode_args.get(i + 1) {
                            workdir = Some(wd);
                            i += 1;
                        }
                    }
                    "--run" | "--new-console" | "--no-quotes" | "--no-convert" => {}
                    _ => {}
                }
                i += 1;
            }
            if let Some(wd) = workdir {
                if Path::new(wd).is_dir() {
                    cmd.current_dir(wd);
                }
            }
            if is_start {
                cmd.arg("start");
                cmd.arg("/unix");
            }
            cmd.args(&after_sep);
        }
        cmd.env_clear();
        cmd.envs(&env_map);

        execute_command(cmd, log_file, wait)
    }

    /// Execute a command inside a bottle using `RunOptions` (handling `--start`, `--workdir`,
    /// `--new-console`, `--run`, custom env vars, and `.cxlog` capture).
    pub fn run_command(
        &self,
        bottle: &BottleInfo,
        opts: &RunOptions,
        wait: bool,
    ) -> Result<ExecOutput> {
        if opts.command.trim().is_empty() {
            return Err(anyhow!("Command cannot be empty"));
        }

        let mut args: Vec<String> = Vec::new();
        if let Some(ref wd) = opts.workdir {
            if !wd.trim().is_empty() {
                args.push("--workdir".into());
                args.push(wd.clone());
            }
        }
        if opts.new_console {
            args.push("--new-console".into());
        }
        if opts.use_start {
            args.push("--start".into());
        } else {
            args.push("--run".into());
        }
        args.push("--".into());
        args.push(opts.command.clone());
        args.extend(opts.extra_args.iter().cloned());

        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let log_channels = {
            let trimmed = opts.log_channels.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };
        let log_path_owned = if opts.create_log_file {
            Some(
                opts.log_file_path
                    .clone()
                    .unwrap_or_else(|| default_log_path(&self.user.logs_dir, &bottle.name)),
            )
        } else {
            None
        };

        self.run_wine_wrapper(
            bottle,
            &arg_refs,
            &opts.env_vars,
            log_channels,
            log_path_owned.as_deref(),
            wait,
        )
    }

    /// Run a Wine utility or Windows executable via `wineloader` (through `winewrapper.exe --run --`
    /// when present, or directly via `wineloader`).
    pub fn run_wl_app(
        &self,
        bottle_name: &str,
        bottle_dir: &Path,
        is_64bit: bool,
        app: &str,
        args: &[&str],
        extra_env: &[(String, String)],
        wait: bool,
    ) -> Result<ExecOutput> {
        let env_map = self.build_wine_env(bottle_name, bottle_dir, is_64bit, extra_env, None);

        let rt = self.resolve_runtime(bottle_dir, is_64bit);
        let mut cmd = Command::new(&rt.wineloader);
        if let Some(ref wrapper) = rt.winewrapper {
            cmd.arg(wrapper);
            cmd.arg("--run");
            cmd.arg("--");
        }
        cmd.arg(app);
        cmd.args(args);
        cmd.env_clear();
        cmd.envs(&env_map);

        execute_command(cmd, None, wait)
    }

    /// Run `wineserver` (default or custom engine) with the given arguments for a bottle.
    pub fn run_wineserver(
        &self,
        bottle_dir: &Path,
        is_64bit: bool,
        args: &[&str],
    ) -> Result<ExitStatus> {
        let bottle_name = bottle_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("default");
        let rt = self.resolve_runtime(bottle_dir, is_64bit);
        let env_map = self.build_wine_env(bottle_name, bottle_dir, is_64bit, &[], None);

        let status = Command::new(&rt.wineserver)
            .args(args)
            .env_clear()
            .envs(&env_map)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .with_context(|| {
                format!(
                    "running wineserver {:?} for {}",
                    args,
                    bottle_dir.display()
                )
            })?;
        Ok(status)
    }

    /// Pipe a `.reg` script into `regedit.exe -` for a bottle.
    pub(crate) fn run_regedit_stdin(
        &self,
        bottle: &BottleInfo,
        reg_script: &str,
    ) -> Result<ExecOutput> {
        let rt = self.resolve_runtime(&bottle.path, !bottle.is_32bit);
        let env_map = self.build_wine_env(&bottle.name, &bottle.path, !bottle.is_32bit, &[], None);

        let mut cmd = Command::new(&rt.wineloader);
        if let Some(ref wrapper) = rt.winewrapper {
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

        let output = child.wait_with_output().context("waiting for regedit.exe")?;
        Ok(ExecOutput {
            status_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            log_file: None,
        })
    }
}

fn execute_command(
    mut cmd: Command,
    log_file: Option<&Path>,
    wait: bool,
) -> Result<ExecOutput> {
    if let Some(path) = log_file {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating log directory {}", parent.display()))?;
        }
        let file = File::create(path)
            .with_context(|| format!("creating log file {}", path.display()))?;

        if !wait {
            let file_err = file
                .try_clone()
                .context("duplicating log file handle for stderr")?;
            cmd.stdin(Stdio::null())
                .stdout(Stdio::from(file))
                .stderr(Stdio::from(file_err));
            cmd.spawn().context("spawning detached Wine process")?;
            return Ok(ExecOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                log_file: Some(path.to_path_buf()),
            });
        }

        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("spawning Wine process")?;

        let log_shared = Arc::new(Mutex::new(file));
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let log_out = Arc::clone(&log_shared);
        let out_handle = thread::spawn(move || -> Vec<u8> {
            let mut captured = Vec::new();
            if let Some(mut reader) = stdout_pipe {
                let mut buf = [0u8; 4096];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    captured.extend_from_slice(&buf[..n]);
                    if let Ok(mut f) = log_out.lock() {
                        let _ = f.write_all(&buf[..n]);
                    }
                }
            }
            captured
        });

        let log_err = Arc::clone(&log_shared);
        let err_handle = thread::spawn(move || -> Vec<u8> {
            let mut captured = Vec::new();
            if let Some(mut reader) = stderr_pipe {
                let mut buf = [0u8; 4096];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    captured.extend_from_slice(&buf[..n]);
                    if let Ok(mut f) = log_err.lock() {
                        let _ = f.write_all(&buf[..n]);
                    }
                }
            }
            captured
        });

        let status = child.wait().context("waiting for Wine process")?;
        // Give pipe readers a short grace window to flush output, then return even if
        // a detached Wine child (e.g. winedevice.exe / steamwebhelper.exe) inherited the FDs.
        let out_bytes = join_with_timeout(out_handle, std::time::Duration::from_millis(250));
        let err_bytes = join_with_timeout(err_handle, std::time::Duration::from_millis(250));
        if let Ok(mut f) = log_shared.lock() {
            let _ = f.flush();
        }

        return Ok(ExecOutput {
            status_code: status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
            log_file: Some(path.to_path_buf()),
        });
    }

    if !wait {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn().context("spawning detached Wine process")?;
        return Ok(ExecOutput {
            status_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            log_file: None,
        });
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("spawning Wine process")?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let out_buf_t = Arc::clone(&out_buf);
    let err_buf_t = Arc::clone(&err_buf);

    let out_handle = thread::spawn(move || {
        if let Some(mut reader) = stdout_pipe {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut b) = out_buf_t.lock() {
                    b.extend_from_slice(&chunk[..n]);
                }
            }
        }
    });
    let err_handle = thread::spawn(move || {
        if let Some(mut reader) = stderr_pipe {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut b) = err_buf_t.lock() {
                    b.extend_from_slice(&chunk[..n]);
                }
            }
        }
    });

    let status = child.wait().context("waiting for Wine process")?;
    wait_thread_bounded(out_handle, std::time::Duration::from_millis(250));
    wait_thread_bounded(err_handle, std::time::Duration::from_millis(250));

    let out_bytes = out_buf.lock().map(|b| b.clone()).unwrap_or_default();
    let err_bytes = err_buf.lock().map(|b| b.clone()).unwrap_or_default();

    Ok(ExecOutput {
        status_code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
        log_file: None,
    })
}

fn join_with_timeout(handle: thread::JoinHandle<Vec<u8>>, timeout: std::time::Duration) -> Vec<u8> {
    let deadline = std::time::Instant::now() + timeout;
    while !handle.is_finished() && std::time::Instant::now() < deadline {
        thread::sleep(std::time::Duration::from_millis(10));
    }
    if handle.is_finished() {
        handle.join().unwrap_or_default()
    } else {
        Vec::new()
    }
}

fn wait_thread_bounded(handle: thread::JoinHandle<()>, timeout: std::time::Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while !handle.is_finished() && std::time::Instant::now() < deadline {
        thread::sleep(std::time::Duration::from_millis(10));
    }
    if handle.is_finished() {
        let _ = handle.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn make_test_engine(root: &Path) -> WineEngine {
        let cx_root = root.join("CrossOver");
        let cx_home = root.join("cx_home");
        let bottles_dir = cx_home.join("Bottles");
        fs::create_dir_all(cx_root.join("bin")).unwrap();
        fs::create_dir_all(&bottles_dir).unwrap();
        WineEngine {
            engine: EnginePaths {
                cx_root,
                app_resources: None,
            },
            user: UserPaths {
                home: root.join("home"),
                cx_home: cx_home.clone(),
                bottles_dir,
                managed_bottles_dirs: vec![],
                programs_dir: root.join("Applications/CrossOver"),
                tie_dir: cx_home.join("tie"),
                installer_cache_dir: root.join("cache"),
                logs_dir: root.join("logs"),
            },
        }
    }

    #[test]
    fn build_wine_env_core_and_overrides() {
        let tmp = env::temp_dir().join(format!("cx-engine-env-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let we = make_test_engine(&tmp);

        let bottle_dir = we.user.bottles_dir.join("Gaming");
        fs::create_dir_all(&bottle_dir).unwrap();
        let conf = r#"[Bottle]
"Template" = "win10_64"

[EnvironmentVariables]
"CX_BOTTLE" = "HIJACKED"
"WINEPREFIX" = "/evil/path"
"WINEMSYNC" = "1"
"CX_GRAPHICS_BACKEND" = "d3dmetal"
"ROSETTA_ADVERTISE_AVX" = "0"
"CUSTOM_VAR" = "from_conf"
"#;
        fs::write(bottle_dir.join("cxbottle.conf"), conf).unwrap();

        let env_map = we.build_wine_env("Gaming", &bottle_dir, true, &[], None);
        assert_eq!(env_map.get("CX_BOTTLE").map(String::as_str), Some("Gaming"));
        assert_eq!(
            env_map.get("WINEPREFIX").map(String::as_str),
            Some(bottle_dir.to_string_lossy().as_ref())
        );
        assert_eq!(env_map.get("WINEDEBUG").map(String::as_str), Some("-all"));
        assert_eq!(
            env_map.get("DOTNET_EnableWriteXorExecute").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            env_map.get("CX_GRAPHICS_BACKEND").map(String::as_str),
            Some("d3dmetal")
        );
        assert_eq!(
            env_map.get("CUSTOM_VAR").map(String::as_str),
            Some("from_conf")
        );
        assert!(
            !env_map.contains_key("ROSETTA_ADVERTISE_AVX"),
            "ROSETTA_ADVERTISE_AVX=0 in cxbottle.conf must remove the var"
        );
        assert!(
            env_map
                .get("WINEDLLPATH")
                .unwrap()
                .contains("x86_64-windows")
        );

        // Now test extra_env override and log_channels
        let env_override = we.build_wine_env(
            "Gaming",
            &bottle_dir,
            false,
            &[
                ("CUSTOM_VAR".into(), "from_extra".into()),
                ("ROSETTA_ADVERTISE_AVX".into(), "1".into()),
            ],
            Some("+d3d,+err"),
        );
        assert_eq!(
            env_override.get("WINEDEBUG").map(String::as_str),
            Some("+d3d,+err")
        );
        assert_eq!(
            env_override.get("CUSTOM_VAR").map(String::as_str),
            Some("from_extra")
        );
        assert_eq!(
            env_override.get("ROSETTA_ADVERTISE_AVX").map(String::as_str),
            Some("1")
        );
        assert!(
            !env_override
                .get("WINEDLLPATH")
                .unwrap()
                .contains("x86_64-windows")
        );

        // Extra env empty ROSETTA_ADVERTISE_AVX removes it even when default is 1
        let bottle_dir2 = we.user.bottles_dir.join("Clean");
        fs::create_dir_all(&bottle_dir2).unwrap();
        let env_default = we.build_wine_env("Clean", &bottle_dir2, true, &[], None);
        assert_eq!(
            env_default.get("ROSETTA_ADVERTISE_AVX").map(String::as_str),
            Some("1")
        );
        let env_removed = we.build_wine_env(
            "Clean",
            &bottle_dir2,
            true,
            &[("ROSETTA_ADVERTISE_AVX".into(), "".into())],
            None,
        );
        assert!(!env_removed.contains_key("ROSETTA_ADVERTISE_AVX"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
