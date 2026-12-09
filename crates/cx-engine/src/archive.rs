use anyhow::{Context, Result, anyhow};
use bzip2::read::BzDecoder;
use cx_core::{BottleInfo, CxIni, validate_bottle_name};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::bottle_ops::{is_valid_bottle_dir, read_default_bottle_name};
use crate::runtime::WineEngine;

enum ArchiveFormat {
    Gzip,
    Bzip2,
    PlainTar,
}

impl WineEngine {
    /// Export a bottle to a `.cxarchive` (gzip-compressed tar with a single top-level
    /// `<bottle.name>/` directory, excluding `files`, `desktopdata`, and `.wineserver`).
    pub fn export_bottle_archive(&self, bottle: &BottleInfo, dest: &Path) -> Result<()> {
        let _ = self.quit_bottle(bottle);

        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating archive directory {}", parent.display()))?;
        }

        let file = File::create(dest)
            .with_context(|| format!("creating archive file {}", dest.display()))?;
        let encoder = GzEncoder::new(file, Compression::default());
        let mut builder = tar::Builder::new(encoder);
        builder.follow_symlinks(false);

        let top = Path::new(&bottle.name);
        builder
            .append_dir(top, &bottle.path)
            .context("appending bottle root directory to archive")?;

        for entry in WalkDir::new(&bottle.path).follow_links(false) {
            let entry = entry?;
            let rel = match entry.path().strip_prefix(&bottle.path) {
                Ok(r) if !r.as_os_str().is_empty() => r,
                _ => continue,
            };

            if let Some(first) = rel.components().next() {
                let name = first.as_os_str();
                if name == "files" || name == "desktopdata" || name == ".wineserver" {
                    continue;
                }
            }

            let archive_path = top.join(rel);
            builder
                .append_path_with_name(entry.path(), &archive_path)
                .with_context(|| format!("archiving {}", entry.path().display()))?;
        }

        let encoder = builder.into_inner().context("finalizing tar stream")?;
        encoder.finish().context("finishing gzip compression")?;
        Ok(())
    }

    /// Restore a bottle from a `.cxarchive` (auto-detecting gzip, bzip2, or plain tar from
    /// magic bytes), place it at `<bottles_dir>/<bottle_name>`, update `BottleID` if renamed,
    /// clear stale `desktopdata`, refresh Wine symlinks, and sync menus.
    pub fn restore_bottle_archive(
        &self,
        archive_path: &Path,
        bottle_name: &str,
    ) -> Result<BottleInfo> {
        let bottle_name = bottle_name.trim();
        validate_bottle_name(bottle_name).map_err(|e| anyhow!(e))?;

        fs::create_dir_all(&self.user.bottles_dir)?;
        let dest_dir = self.user.bottles_dir.join(bottle_name);
        if dest_dir.exists() {
            return Err(anyhow!("A bottle named '{}' already exists.", bottle_name));
        }

        let mut file = File::open(archive_path)
            .with_context(|| format!("opening archive {}", archive_path.display()))?;
        let format = detect_archive_format(&mut file)?;
        file.seek(SeekFrom::Start(0))?;

        let tmp_dir = self
            .user
            .bottles_dir
            .join(format!(".restore-tmp-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp_dir)?;

        let unpack_result: Result<()> = match format {
            ArchiveFormat::Gzip => {
                let decoder = GzDecoder::new(BufReader::new(file));
                unpack_tar_safely(tar::Archive::new(decoder), &tmp_dir)
            }
            ArchiveFormat::Bzip2 => {
                let decoder = BzDecoder::new(BufReader::new(file));
                unpack_tar_safely(tar::Archive::new(decoder), &tmp_dir)
            }
            ArchiveFormat::PlainTar => {
                unpack_tar_safely(tar::Archive::new(BufReader::new(file)), &tmp_dir)
            }
        };

        if let Err(err) = unpack_result {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(err.context("extracting bottle archive"));
        }

        let (bottle_root, orig_name) = match locate_extracted_bottle_root(&tmp_dir) {
            Ok(found) => found,
            Err(err) => {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Err(err);
            }
        };

        if bottle_root == tmp_dir {
            fs::rename(&tmp_dir, &dest_dir)
                .with_context(|| format!("moving extracted bottle to {}", dest_dir.display()))?;
        } else {
            let move_res = fs::rename(&bottle_root, &dest_dir);
            let _ = fs::remove_dir_all(&tmp_dir);
            move_res.with_context(|| {
                format!("moving extracted bottle to {}", dest_dir.display())
            })?;
        }

        // Remove any stale desktopdata
        let desktopdata = dest_dir.join("desktopdata");
        if desktopdata.exists() {
            let _ = fs::remove_dir_all(&desktopdata);
        }

        // Generate fresh BottleID if name changed or BottleID is absent
        let conf_path = dest_dir.join("cxbottle.conf");
        let mut ini = if conf_path.is_file() {
            CxIni::load(&conf_path).unwrap_or_default()
        } else {
            CxIni::default()
        };
        let name_changed = orig_name.as_deref() != Some(bottle_name);
        let missing_id = ini
            .get("Bottle", "BottleID")
            .map(|s| s.trim().is_empty())
            .unwrap_or(true);
        if name_changed || missing_id {
            ini.set("Bottle", "BottleID", &Uuid::new_v4().to_string());
            ini.save(&conf_path)?;
        }

        let default_name = read_default_bottle_name(&self.user.default_bottle_symlink());
        let bottle = self.load_bottle(bottle_name, &dest_dir, false, default_name.as_deref())?;

        // Refresh Wine symlinks and sync menus when real Wine binaries are present
        if self.engine.wineloader().is_file() {
            let _ = self.run_wl_app(
                bottle_name,
                &dest_dir,
                !bottle.is_32bit,
                "rundll32.exe",
                &["shell32.dll,wine_update_symbolic_links"],
                &[],
                true,
            );
            let _ = self.sync_bottle_menus(&bottle);
            let _ = self.run_wineserver(&dest_dir, !bottle.is_32bit, &["-w"]);
            return self.load_bottle(bottle_name, &dest_dir, false, default_name.as_deref());
        }

        Ok(bottle)
    }
}

fn detect_archive_format(file: &mut File) -> Result<ArchiveFormat> {
    let mut magic = [0u8; 3];
    let n = file.read(&mut magic)?;
    if n >= 2 && magic[0] == 0x1f && magic[1] == 0x8b {
        Ok(ArchiveFormat::Gzip)
    } else if n >= 3 && &magic[0..3] == b"BZh" {
        Ok(ArchiveFormat::Bzip2)
    } else {
        Ok(ArchiveFormat::PlainTar)
    }
}

fn unpack_tar_safely<R: Read>(mut archive: tar::Archive<R>, dest: &Path) -> Result<()> {
    for entry in archive.entries()? {
        let mut entry = entry?;
        let rel_path = entry.path()?.into_owned();

        // Guard against path traversal (`..` or absolute paths)
        for comp in rel_path.components() {
            match comp {
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(anyhow!(
                        "Refusing to extract unsafe archive path: {}",
                        rel_path.display()
                    ));
                }
                _ => {}
            }
        }

        entry.unpack_in(dest)?;
    }
    Ok(())
}

fn locate_extracted_bottle_root(tmp_dir: &Path) -> Result<(PathBuf, Option<String>)> {
    if is_valid_bottle_dir(tmp_dir) {
        return Ok((tmp_dir.to_path_buf(), None));
    }

    let mut subdirs = Vec::new();
    for entry in fs::read_dir(tmp_dir)?.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') || name_str == "__MACOSX" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if is_valid_bottle_dir(&path) {
                return Ok((path, Some(name_str.to_string())));
            }
            subdirs.push((path, name_str.to_string()));
        }
    }

    if subdirs.len() == 1 {
        let (path, name) = subdirs.into_iter().next().unwrap();
        return Ok((path, Some(name)));
    }

    Err(anyhow!(
        "Archive does not contain a valid CrossOver bottle (missing system.reg or cxbottle.conf)."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bzip2::write::BzEncoder;
    use cx_core::{EnginePaths, UserPaths};
    use std::env;
    use std::os::unix::fs as unix_fs;

    fn make_mock_engine(root: &Path) -> WineEngine {
        let bottles_dir = root.join("Bottles");
        fs::create_dir_all(&bottles_dir).unwrap();
        WineEngine::new(
            EnginePaths {
                cx_root: root.join("cx_root"),
                app_resources: None,
            },
            UserPaths {
                home: root.join("home"),
                cx_home: root.join("cx_home"),
                bottles_dir,
                managed_bottles_dirs: vec![],
                programs_dir: root.join("Apps"),
                tie_dir: root.join("tie"),
                installer_cache_dir: root.join("cache"),
                logs_dir: root.join("logs"),
            },
        )
    }

    fn create_mock_bottle(engine: &WineEngine, name: &str) -> BottleInfo {
        let dir = engine.user.bottles_dir.join(name);
        fs::create_dir_all(dir.join("drive_c/windows")).unwrap();
        fs::create_dir_all(dir.join("dosdevices")).unwrap();
        fs::create_dir_all(dir.join("desktopdata/cxmenu")).unwrap();
        fs::create_dir_all(dir.join("files")).unwrap();

        fs::write(
            dir.join("system.reg"),
            "WINE REGISTRY Version 2\n#arch=win64\n",
        )
        .unwrap();
        fs::write(
            dir.join("cxbottle.conf"),
            "[Bottle]\n\"BottleID\" = \"orig-bottle-id\"\n\"Template\" = \"win10_64\"\n\"WineArch\" = \"win64\"\n\n[EnvironmentVariables]\n\"WINEMSYNC\" = \"1\"\n",
        )
        .unwrap();
        fs::write(dir.join("drive_c/windows/test.txt"), "hello wine").unwrap();
        fs::write(dir.join("desktopdata/cxmenu/stale.txt"), "should be excluded").unwrap();
        fs::write(dir.join("files/excluded.txt"), "should be excluded").unwrap();
        unix_fs::symlink("../drive_c", dir.join("dosdevices/c:")).unwrap();

        engine.load_bottle(name, &dir, false, None).unwrap()
    }

    #[test]
    fn archive_export_and_restore_roundtrip() {
        let tmp = env::temp_dir().join(format!("cx-engine-archive-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let engine = make_mock_engine(&tmp);
        let bottle = create_mock_bottle(&engine, "SourceBottle");

        let archive_path = tmp.join("SourceBottle.cxarchive");
        engine.export_bottle_archive(&bottle, &archive_path).unwrap();
        assert!(archive_path.is_file());

        // Check gzip magic bytes
        let raw = fs::read(&archive_path).unwrap();
        assert_eq!(&raw[0..2], &[0x1f, 0x8b]);

        // Restore under a NEW name -> BottleID must be regenerated, excluded dirs absent
        let restored = engine
            .restore_bottle_archive(&archive_path, "RestoredBottle")
            .unwrap();
        assert_eq!(restored.name, "RestoredBottle");
        assert_ne!(restored.bottle_id, "orig-bottle-id");
        assert!(!restored.bottle_id.is_empty());
        assert_eq!(
            fs::read_to_string(restored.path.join("drive_c/windows/test.txt")).unwrap(),
            "hello wine"
        );
        assert!(!restored.path.join("desktopdata").exists());
        assert!(!restored.path.join("files").exists());
        assert_eq!(
            fs::read_link(restored.path.join("dosdevices/c:")).unwrap(),
            PathBuf::from("../drive_c")
        );

        // Also test bzip2 magic-byte detection and restore
        let bz2_path = tmp.join("BzipBottle.cxarchive");
        {
            let f = File::create(&bz2_path).unwrap();
            let enc = BzEncoder::new(f, bzip2::Compression::default());
            let mut tar_b = tar::Builder::new(enc);
            tar_b.follow_symlinks(false);
            tar_b
                .append_dir_all("BzipSrc", &bottle.path)
                .unwrap();
            tar_b.into_inner().unwrap().finish().unwrap();
        }
        let bz_restored = engine
            .restore_bottle_archive(&bz2_path, "RestoredBzip")
            .unwrap();
        assert_eq!(bz_restored.name, "RestoredBzip");
        assert!(bz_restored.path.join("drive_c/windows/test.txt").is_file());
        // desktopdata must be cleared even if present in bzip2 archive
        assert!(!bz_restored.path.join("desktopdata").exists());

        // Also test plain tar magic-byte detection and restore
        let tar_path = tmp.join("PlainBottle.tar");
        {
            let f = File::create(&tar_path).unwrap();
            let mut tar_b = tar::Builder::new(f);
            tar_b.follow_symlinks(false);
            tar_b
                .append_dir_all("PlainSrc", &bottle.path)
                .unwrap();
            tar_b.finish().unwrap();
        }
        let plain_restored = engine
            .restore_bottle_archive(&tar_path, "RestoredPlain")
            .unwrap();
        assert_eq!(plain_restored.name, "RestoredPlain");
        assert!(plain_restored.path.join("system.reg").is_file());

        let _ = fs::remove_dir_all(&tmp);
    }
}
