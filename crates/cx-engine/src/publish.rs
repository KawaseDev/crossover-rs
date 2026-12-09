use anyhow::{Context, Result, anyhow};
use cx_core::{BottleInfo, CxIni, validate_bottle_name};
use std::env;
use std::fs;
use std::os::unix::fs as unix_fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;
use walkdir::WalkDir;

use crate::runtime::WineEngine;

pub const DEFAULT_MANAGED_BOTTLES_DIR: &str = "/Library/Application Support/CrossOver/Bottles";
const INIT_DLL_OVERRIDES: &str =
    "advpack=b;atl=b;oleaut32=b;rpcrt4=b;shdocvw=b;*iexplore.exe=b";

impl WineEngine {
    /// Return the target directory for published (managed) bottles.
    pub fn managed_bottles_root(&self) -> PathBuf {
        self.user
            .managed_bottles_dirs
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_MANAGED_BOTTLES_DIR))
    }

    /// Publish a private bottle into `/Library/Application Support/CrossOver/Bottles/<publish_name>`
    /// (exact port of `PublishController` + `cxbottle --copy --scope managed`):
    ///
    /// 1. Validates `publish_name` and checks for collisions in the managed bottles directory.
    /// 2. Gracefully shuts down the source bottle.
    /// 3. Stages a clean copy stripping `desktopdata` and `.wineserver`, setting
    ///    `Updater = "wineprefixcreate"` and a fresh `BottleID` in `cxbottle.conf`.
    /// 4. Moves the staged bottle into the system managed directory with macOS admin authorization.
    pub fn publish_bottle(&self, bottle: &BottleInfo, publish_name: &str) -> Result<PathBuf> {
        let publish_name = publish_name.trim();
        validate_bottle_name(publish_name).map_err(|e| anyhow!(e))?;

        let managed_root = self.managed_bottles_root();
        let dest_dir = managed_root.join(publish_name);
        if dest_dir.exists() {
            return Err(anyhow!(
                "A published bottle named '{}' already exists at {}.",
                publish_name,
                dest_dir.display()
            ));
        }

        let _ = self.quit_bottle(bottle);

        let stage_parent = env::temp_dir().join(format!("cx-publish-{}", Uuid::new_v4()));
        let stage_dir = stage_parent.join(publish_name);
        let stage_res = stage_bottle_for_publish(
            &bottle.path,
            &stage_dir,
            &self.engine.product_version(),
            &self.engine.build_timestamp(),
        );
        if let Err(err) = stage_res {
            let _ = fs::remove_dir_all(&stage_parent);
            return Err(err);
        }

        let shell_script = build_publish_install_script(&stage_dir, &managed_root, &dest_dir);
        let exec_res = run_with_admin_privileges(&shell_script);
        // Always clean up staging parent (mv succeeded -> empty parent; failed -> remove staged copy)
        let _ = fs::remove_dir_all(&stage_parent);

        exec_res.with_context(|| {
            format!(
                "publishing bottle '{}' to {}",
                publish_name,
                dest_dir.display()
            )
        })?;

        Ok(dest_dir)
    }

    /// Upgrade published (managed) bottles needing migration (`needs_upgrade == true`)
    /// using macOS admin authorization, re-running `crossover.inf` and bumping timestamps
    /// in `cxbottle.conf` (port of `UpdateController::doUpdateWithAuthorization:`).
    pub fn upgrade_published_bottles(&self, bottle_names: &[String]) -> Result<usize> {
        let mut to_upgrade: Vec<BottleInfo> = Vec::new();

        for raw_name in bottle_names {
            let name = raw_name.trim();
            if name.is_empty() {
                continue;
            }
            if let Some(path) = self.find_managed_bottle_path(name) {
                if let Ok(info) = self.load_bottle(name, &path, true, None) {
                    if info.needs_upgrade {
                        to_upgrade.push(info);
                    }
                }
            }
        }

        if to_upgrade.is_empty() {
            return Ok(0);
        }

        let stage_parent = env::temp_dir().join(format!("cx-upgrade-{}", Uuid::new_v4()));
        fs::create_dir_all(&stage_parent)?;

        let mut scripts: Vec<String> = Vec::with_capacity(to_upgrade.len());
        let engine_ts = self.engine.build_timestamp();
        let engine_ver = self.engine.product_version();

        for (idx, bottle) in to_upgrade.iter().enumerate() {
            // Prepare updated cxbottle.conf with bumped Timestamp & Version in staging dir
            let conf_src = bottle.path.join("cxbottle.conf");
            let mut ini = if conf_src.is_file() {
                CxIni::load(&conf_src).unwrap_or_default()
            } else {
                CxIni::default()
            };
            ini.set("Bottle", "Timestamp", &engine_ts);
            ini.set("Bottle", "Version", &engine_ver);
            let staged_conf = stage_parent.join(format!("cxbottle_{}.conf", idx));
            ini.save(&staged_conf)?;

            scripts.push(self.build_upgrade_bottle_script(bottle, &staged_conf));
        }

        let combined_script = format!("set -e\n{}", scripts.join("\n"));
        let exec_res = run_with_admin_privileges(&combined_script);
        let _ = fs::remove_dir_all(&stage_parent);

        exec_res.context("upgrading published bottles with administrator privileges")?;

        Ok(to_upgrade.len())
    }

    fn find_managed_bottle_path(&self, name: &str) -> Option<PathBuf> {
        let dirs = if self.user.managed_bottles_dirs.is_empty() {
            vec![PathBuf::from(DEFAULT_MANAGED_BOTTLES_DIR)]
        } else {
            self.user.managed_bottles_dirs.clone()
        };
        for dir in dirs {
            let candidate = dir.join(name);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
        None
    }

    fn build_upgrade_bottle_script(&self, bottle: &BottleInfo, staged_conf: &Path) -> String {
        let env_map = self.build_wine_env(
            &bottle.name,
            &bottle.path,
            !bottle.is_32bit,
            &[("WINEDLLOVERRIDES".into(), INIT_DLL_OVERRIDES.into())],
            None,
        );

        let mut env_prefix = String::new();
        for key in [
            "CX_ROOT",
            "CX_HOME",
            "CX_BOTTLE",
            "WINEPREFIX",
            "WINELOADER",
            "CX_WINELOADER",
            "WINESERVER",
            "WINEDLLPATH",
            "WINEWRAPPER",
            "WINEDEBUG",
            "WINEDLLOVERRIDES",
        ] {
            if let Some(val) = env_map.get(key) {
                env_prefix.push_str(&format!("{}={} ", key, sh_quote(val)));
            }
        }

        let wineloader = sh_quote(&self.engine.wineloader().to_string_lossy());
        let wineserver = sh_quote(&self.engine.wineserver().to_string_lossy());
        let wrapper = self.engine.winewrapper();
        let wrapper_prefix = if wrapper.is_file() {
            format!("{} --run -- ", sh_quote(&wrapper.to_string_lossy()))
        } else {
            String::new()
        };
        let inf_path = sh_quote(&self.engine.crossover_inf().to_string_lossy());
        let inf_section = sh_quote(bottle.template.inf_install_section());
        let conf_dest = sh_quote(&bottle.path.join("cxbottle.conf").to_string_lossy());
        let staged_conf_q = sh_quote(&staged_conf.to_string_lossy());
        let bottle_dir_q = sh_quote(&bottle.path.to_string_lossy());

        format!(
            "cp -f {staged} {conf_dest}\n\
             {env}{wl} {wrap}rundll32.exe setupapi.dll,InstallHinfSection {sec} 128 {inf}\n\
             {env}{wl} {wrap}rundll32.exe shell32.dll,wine_update_symbolic_links || true\n\
             {env}{ws} -w || true\n\
             chmod -R a+rX {bdir}\n",
            staged = staged_conf_q,
            conf_dest = conf_dest,
            env = env_prefix,
            wl = wineloader,
            wrap = wrapper_prefix,
            sec = inf_section,
            inf = inf_path,
            ws = wineserver,
            bdir = bottle_dir_q,
        )
    }
}

/// Create a clean staged copy of `src_bottle_dir` ready for publishing as a managed bottle:
/// strips `desktopdata` and `.wineserver`, sets `Updater = "wineprefixcreate"`, and generates
/// a fresh `BottleID` in `cxbottle.conf`.
pub fn stage_bottle_for_publish(
    src_bottle_dir: &Path,
    stage_dir: &Path,
    product_version: &str,
    build_timestamp: &str,
) -> Result<String> {
    if !src_bottle_dir.is_dir() {
        return Err(anyhow!(
            "source bottle directory does not exist: {}",
            src_bottle_dir.display()
        ));
    }
    fs::create_dir_all(stage_dir)
        .with_context(|| format!("creating publish staging dir {}", stage_dir.display()))?;

    for entry in WalkDir::new(src_bottle_dir).follow_links(false) {
        let entry = entry?;
        let rel = match entry.path().strip_prefix(src_bottle_dir) {
            Ok(r) if !r.as_os_str().is_empty() => r,
            _ => continue,
        };

        // Strip per-user desktopdata and transient .wineserver socket state
        if let Some(first) = rel.components().next() {
            let name = first.as_os_str();
            if name == "desktopdata" || name == ".wineserver" {
                continue;
            }
        }

        let target = stage_dir.join(rel);
        let ft = entry.file_type();
        if ft.is_symlink() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let link_target = fs::read_link(entry.path())?;
            unix_fs::symlink(&link_target, &target)?;
        } else if ft.is_dir() {
            fs::create_dir_all(&target)?;
        } else if ft.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }

    let conf_path = stage_dir.join("cxbottle.conf");
    let mut ini = if conf_path.is_file() {
        CxIni::load(&conf_path).unwrap_or_default()
    } else {
        CxIni::default()
    };

    let fresh_id = Uuid::new_v4().to_string();
    ini.set("Bottle", "BottleID", &fresh_id);
    ini.set("Bottle", "Updater", "wineprefixcreate");
    if ini.get("Bottle", "Version").unwrap_or("").is_empty() {
        ini.set("Bottle", "Version", product_version);
    }
    if ini.get("Bottle", "Timestamp").unwrap_or("").is_empty() {
        ini.set("Bottle", "Timestamp", build_timestamp);
    }
    ini.save(&conf_path)?;

    Ok(fresh_id)
}

/// Build the privileged shell script that installs a staged bottle into the managed directory.
pub fn build_publish_install_script(
    stage_dir: &Path,
    managed_root: &Path,
    dest_dir: &Path,
) -> String {
    format!(
        "set -e\nmkdir -p {root}\nif [ -e {dest} ]; then echo 'Destination bottle already exists' >&2; exit 1; fi\nmv {src} {dest}\nchown -R root:admin {dest} 2>/dev/null || true\nchmod -R a+rX {dest}\n",
        root = sh_quote(&managed_root.to_string_lossy()),
        src = sh_quote(&stage_dir.to_string_lossy()),
        dest = sh_quote(&dest_dir.to_string_lossy()),
    )
}

/// Format an AppleScript `do shell script ... with administrator privileges` invocation.
pub fn build_admin_osascript(shell_script: &str) -> String {
    let escaped = shell_script.replace('\\', "\\\\").replace('"', "\\\"");
    format!("do shell script \"{}\" with administrator privileges", escaped)
}

fn run_with_admin_privileges(shell_script: &str) -> Result<()> {
    let applescript = build_admin_osascript(shell_script);
    let output = Command::new("osascript")
        .arg("-e")
        .arg(&applescript)
        .output()
        .context("invoking osascript for administrator privileges")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "Administrator authorization or command failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }
    Ok(())
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cx_core::{EnginePaths, UserPaths};

    #[test]
    fn stages_clean_bottle_copy_with_wineprefixcreate_and_fresh_id() {
        let tmp = env::temp_dir().join(format!("cx-engine-publish-test-{}", Uuid::new_v4()));
        let src = tmp.join("PrivateBottle");
        let stage = tmp.join("Stage/PublishedBottle");

        fs::create_dir_all(src.join("drive_c/windows")).unwrap();
        fs::create_dir_all(src.join("desktopdata/cxmenu")).unwrap();
        fs::create_dir_all(src.join(".wineserver")).unwrap();
        fs::write(src.join("drive_c/windows/win.ini"), "[windows]\n").unwrap();
        fs::write(src.join("desktopdata/cxmenu/stale.plist"), "stale").unwrap();
        fs::write(src.join(".wineserver/lock"), "lock").unwrap();
        fs::write(
            src.join("cxbottle.conf"),
            "[Bottle]\n\"BottleID\" = \"old-id-123\"\n\"Template\" = \"win10_64\"\n",
        )
        .unwrap();

        let new_id =
            stage_bottle_for_publish(&src, &stage, "26.3.0.39832", "20260715T103801Z").unwrap();

        assert_ne!(new_id, "old-id-123");
        assert!(stage.join("drive_c/windows/win.ini").is_file());
        assert!(!stage.join("desktopdata").exists(), "desktopdata must be stripped");
        assert!(!stage.join(".wineserver").exists(), ".wineserver must be stripped");

        let conf = CxIni::load(&stage.join("cxbottle.conf")).unwrap();
        assert_eq!(conf.get("Bottle", "BottleID"), Some(new_id.as_str()));
        assert_eq!(conf.get("Bottle", "Updater"), Some("wineprefixcreate"));
        assert_eq!(conf.get("Bottle", "Version"), Some("26.3.0.39832"));
        assert_eq!(conf.get("Bottle", "Timestamp"), Some("20260715T103801Z"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn publish_rejects_existing_destination_and_invalid_names() {
        let tmp = env::temp_dir().join(format!("cx-engine-publish-col-{}", Uuid::new_v4()));
        let managed = tmp.join("ManagedBottles");
        let priv_dir = tmp.join("Bottles");
        let src_dir = priv_dir.join("Source");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(managed.join("Taken")).unwrap();
        fs::write(src_dir.join("cxbottle.conf"), "[Bottle]\n\"Template\" = \"win10_64\"\n")
            .unwrap();

        let engine = WineEngine::new(
            EnginePaths {
                cx_root: tmp.join("cx"),
                app_resources: None,
            },
            UserPaths {
                home: tmp.join("home"),
                cx_home: tmp.join("cx_home"),
                bottles_dir: priv_dir,
                managed_bottles_dirs: vec![managed.clone()],
                programs_dir: tmp.join("Apps"),
                tie_dir: tmp.join("tie"),
                installer_cache_dir: tmp.join("cache"),
                logs_dir: tmp.join("logs"),
            },
        );
        let bottle = engine.load_bottle("Source", &src_dir, false, None).unwrap();

        // Collision check happens before osascript is ever invoked
        let err = engine.publish_bottle(&bottle, "Taken").unwrap_err();
        assert!(err.to_string().contains("already exists"));

        // Invalid bottle name rejected
        assert!(engine.publish_bottle(&bottle, "default").is_err());
        assert!(engine.publish_bottle(&bottle, "bad/name").is_err());

        // Upgrade with no bottles needing upgrade returns Ok(0) cleanly without admin prompt
        assert_eq!(
            engine
                .upgrade_published_bottles(&["NonExistent".to_string()])
                .unwrap(),
            0
        );

        // Verify install & osascript script quoting
        let script = build_publish_install_script(
            Path::new("/tmp/stage/My'App"),
            &managed,
            &managed.join("My'App"),
        );
        assert!(script.contains("chmod -R a+rX"));
        let osa = build_admin_osascript(&script);
        assert!(osa.contains("with administrator privileges"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
