pub mod catalog;
pub mod detector;
pub mod icons;
pub mod installer;
pub mod parser;
pub mod updater;

pub use catalog::{
    parse_crosstie_url, BottleCompatibility, SoftwareCatalog, TemplateCompatibility,
};
pub use detector::{AppDetector, CdDetector};
pub use icons::{
    fetch_icons_for_appids, icon_index_cache_path, icons_cache_dir, load_or_fetch_icon_index,
    resolve_cached_icons, IconEntry, ICON_INDEX_URL,
};
pub use installer::*;
pub use parser::{
    parse_tie_bytes, parse_tie_bytes_for_version, parse_tie_file, parse_tie_file_for_version,
    parse_version_tuple, AppProfile, CdPattern, FileCopySpec, InstallProfile, LnkSpec, MedalRating,
    RegistryEntry, TieDatabase, DEFAULT_CX_VERSION,
};
pub use updater::{
    split_tie_signature, submit_rating, taste_c4p, update_compatdb, update_crossties,
    verify_signature_with_pubkey, CrossTieTrust, COMPATDB_URL, CREATE_TOKEN_URL,
    DEFAULT_CROSSTIES_URL, RATING_RANK_BASE_URL,
};

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use cx_core::{BottleInfo, BottleSettings, BottleTemplate, ControlPanelEntry, EnginePaths, UserPaths};
    use flate2::write::GzEncoder;
    use flate2::Compression;

    use super::*;

    fn sample_xml() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<c4p>
  <autorun appid="com.codeweavers.c4.206"/>
  <highlightedapps>
    <highlightedapp appid="com.codeweavers.c4.206" platform="Mac"/>
    <highlightedapp appid="com.codeweavers.c4.999" platform="Linux"/>
    <highlightedapp appid="com.codeweavers.c4.100" platform="Mac"/>
  </highlightedapps>
  <disabledlicenses>
    <id>abc123</id>
  </disabledlicenses>
  <applications>
    <app appid="com.codeweavers.c4.206">
      <cxversion product="cxoffice">12.0</cxversion>
      <name>Steam</name>
      <appprofile>
        <description>Old Steam profile</description>
        <category>Games</category>
        <flag>application</flag>
        <bottletemplate>winxp</bottletemplate>
      </appprofile>
    </app>
    <app appid="com.codeweavers.c4.206">
      <cxversion product="cxoffice">26</cxversion>
      <name>Steam</name>
      <name lang="en">Steam</name>
      <name lang="ja">スチーム</name>
      <appprofile>
        <description>&lt;p&gt;Steam is a &lt;b&gt;digital&lt;/b&gt; distribution platform.&lt;br&gt;Play PC games.&lt;/p&gt;</description>
        <description lang="fr">Plateforme Steam</description>
        <medal rating="5" platform="Linux" version="26.2.0" num="10" last="2026-07-01T10:00:00-05:00">gold</medal>
        <medal rating="4" platform="Mac" version="25.0.0" num="100" last="2025-05-01T10:00:00-05:00">silver</medal>
        <medal rating="5" platform="Mac" version="26.2.0" num="1940" last="2026-07-13T08:35:38-05:00">gold</medal>
        <category>Games/Game Tools</category>
        <flag>application</flag>
        <bottletemplate>win10_64</bottletemplate>
        <bottletemplate>win11_64</bottletemplate>
        <steamid>753</steamid>
        <downloadurl>http://crossover.codeweavers.com/redirect/steamMSI</downloadurl>
        <downloadurl64>http://crossover.codeweavers.com/redirect/steam64</downloadurl64>
        <downloadpageurl>https://store.steampowered.com/about/</downloadpageurl>
        <downloadglob>SteamSetup.exe</downloadglob>
        <downloadglob>SteamInstall*.msi</downloadglob>
      </appprofile>
      <installprofile>
        <predependency>com.codeweavers.c4.500</predependency>
        <postdependency>com.codeweavers.c4.600</postdependency>
        <installerglob>setup*.exe</installerglob>
        <localinstallerglob>local.msi</localinstallerglob>
        <installertreatas>.zip</installertreatas>
        <installeroption>/S</installeroption>
        <installersilentoption>/qn</installersilentoption>
        <installerwinver>win10</installerwinver>
        <installerdlloverrides>wininet=b;advpack=n,b</installerdlloverrides>
        <installerenvironment>
          <name>WINE_WAIT_CHILD_PIPE_IGNORE</name>
          <value>steam.exe</value>
        </installerenvironment>
        <preinstallenvironment>
          <name>WINED3DMETAL</name>
          <value>1</value>
        </preinstallenvironment>
        <preinstallregistry>
          <key>HKCU\Software\Valve\Steam</key>
          <value>
            <name>DisableHW</name>
            <data>dword:1</data>
          </value>
        </preinstallregistry>
        <postinstallregistry>
          <key>HKCU\Software\Wine\Direct3D</key>
          <value>
            <name>Renderer</name>
            <data>metal</data>
          </value>
        </postinstallregistry>
        <prermfakedll>d3dcompiler_47.dll</prermfakedll>
        <postregisterdll>quartz.dll</postregisterdll>
        <lnkfile>
          <shortcut>%StartMenu%/Steam</shortcut>
          <target>%ProgramFiles%/Steam/steam.exe</target>
          <workdir>%ProgramFiles%/Steam</workdir>
          <args>-silent</args>
        </lnkfile>
        <postinstallreboot>true</postinstallreboot>
        <installnotes>Visit &lt;a href="https://steampowered.com"&gt;Steam&lt;/a&gt; for help.</installnotes>
        <postinstallurl>https://www.codeweavers.com/tips/steam</postinstallurl>
      </installprofile>
      <installprofile>
        <useif>
          <equal name="locale">ja</equal>
        </useif>
        <predependency>com.codeweavers.c4.9999</predependency>
      </installprofile>
      <cdprofile>
        <cdglob>
          <glob>steam.inf</glob>
        </cdglob>
      </cdprofile>
    </app>
    <app appid="com.codeweavers.c4.206">
      <cxversion product="cxoffice">200.0</cxversion>
      <name>Future Steam</name>
      <appprofile>
        <flag>application</flag>
      </appprofile>
    </app>
    <app appid="com.codeweavers.c4.100">
      <name>Classic App 32</name>
      <appprofile>
        <description>An older 32-bit productivity tool.</description>
        <medal rating="2" platform="Mac" version="24.0.0" num="3" last="2024-01-02T00:00:00Z">bronze</medal>
        <category>Productivity</category>
        <flag>application</flag>
        <bottletemplate>win7</bottletemplate>
      </appprofile>
    </app>
    <app appid="com.codeweavers.c4.500">
      <name>Core Runtime</name>
      <appprofile>
        <flag>component</flag>
      </appprofile>
      <installprofile>
        <predependency>com.codeweavers.c4.501</predependency>
      </installprofile>
    </app>
    <app appid="com.codeweavers.c4.501">
      <name>Base Font</name>
      <appprofile>
        <flag>component</flag>
      </appprofile>
      <installprofile>
        <predependency>com.codeweavers.c4.206</predependency>
      </installprofile>
    </app>
    <app appid="com.codeweavers.c4.600">
      <name>Post Helper</name>
      <appprofile>
        <flag>component</flag>
      </appprofile>
    </app>
  </applications>
</c4p>"#
    }

    fn make_bottle(name: &str, template: BottleTemplate) -> BottleInfo {
        BottleInfo {
            name: name.to_string(),
            path: PathBuf::from(format!("/tmp/{}", name)),
            bottle_id: name.to_string(),
            template,
            wine_arch: template.wine_arch().to_string(),
            version: "26.3.0".to_string(),
            timestamp: String::new(),
            is_published: false,
            is_32bit: !template.is_64bit(),
            needs_upgrade: false,
            is_running: false,
            is_busy: false,
            status: String::new(),
            creator_appid: None,
            settings: BottleSettings::default(),
            launchers: Vec::new(),
            control_panels: ControlPanelEntry::standard_items(),
            installed_software: Vec::new(),
        }
    }

    #[test]
    fn parse_sample_xml_and_all_fields() {
        let db = parse_tie_bytes(sample_xml().as_bytes()).expect("parse sample xml");

        assert_eq!(db.autorun_appid.as_deref(), Some("com.codeweavers.c4.206"));
        assert_eq!(
            db.highlighted_mac_appids,
            vec!["com.codeweavers.c4.206", "com.codeweavers.c4.100"]
        );

        let steam = db
            .apps
            .iter()
            .find(|a| a.appid == "com.codeweavers.c4.206")
            .expect("steam app");
        assert_eq!(steam.name, "Steam");
        assert_eq!(steam.localized_names, vec!["スチーム"]);
        assert!(steam.description.contains("digital distribution platform."));
        assert!(!steam.description.contains("<p>"));
        assert_eq!(steam.categories, vec!["Games/Game Tools"]);
        assert!(steam.is_application());
        assert!(steam.is_tested_and_working());
        assert_eq!(steam.bottle_templates, vec!["win10_64", "win11_64"]);
        assert_eq!(steam.preferred_template(false), BottleTemplate::Win10_64);
        assert_eq!(steam.steam_id.as_deref(), Some("753"));
        assert_eq!(
            steam.download_url.as_deref(),
            Some("http://crossover.codeweavers.com/redirect/steamMSI")
        );
        assert_eq!(
            steam.download_url64.as_deref(),
            Some("http://crossover.codeweavers.com/redirect/steam64")
        );
        assert_eq!(
            steam.download_page_url.as_deref(),
            Some("https://store.steampowered.com/about/")
        );
        assert_eq!(steam.download_globs, vec!["SteamSetup.exe", "SteamInstall*.msi"]);
        assert_eq!(steam.cd_globs, vec!["steam.inf"]);
        assert_eq!(
            steam.c4p_info_url().as_deref(),
            Some("https://www.codeweavers.com/compatibility/crossover/206")
        );

        // Mac medal with newest version (26.2.0) should win over 25.0.0 and Linux.
        let medal = steam.medal.as_ref().expect("steam medal");
        assert_eq!(medal.platform, "Mac");
        assert_eq!(medal.rating, 5);
        assert_eq!(medal.version, "26.2.0");
        assert_eq!(medal.num_ratings, 1940);
        assert_eq!(medal.rating_label(), "Runs Great");
        assert!(!medal.rating_tooltip().is_empty());
        assert_eq!(
            medal.last_tested_message(),
            "Last tested with CrossOver 26.2.0 on Jul 13, 2026"
        );

        // Install profile checks (including skipping ja-only useif predependency 9999)
        let ip = &steam.install_profile;
        assert_eq!(ip.pre_dependencies, vec!["com.codeweavers.c4.500"]);
        assert_eq!(ip.post_dependencies, vec!["com.codeweavers.c4.600"]);
        assert_eq!(ip.installer_globs, vec!["setup*.exe"]);
        assert_eq!(ip.local_installer_globs, vec!["local.msi"]);
        assert_eq!(ip.installer_treat_as.as_deref(), Some(".zip"));
        assert_eq!(ip.installer_options, vec!["/S"]);
        assert_eq!(ip.installer_silent_options, vec!["/qn"]);
        assert_eq!(ip.installer_winver.as_deref(), Some("win10"));
        assert_eq!(
            ip.dll_overrides,
            vec![
                ("wininet".to_string(), "b".to_string()),
                ("advpack".to_string(), "n,b".to_string()),
            ]
        );
        assert_eq!(
            ip.installer_env,
            vec![(
                "WINE_WAIT_CHILD_PIPE_IGNORE".to_string(),
                "steam.exe".to_string()
            )]
        );
        assert_eq!(
            ip.pre_install_env,
            vec![("WINED3DMETAL".to_string(), "1".to_string())]
        );
        assert_eq!(ip.pre_install_registry.len(), 1);
        assert_eq!(ip.pre_install_registry[0].value_type, "REG_DWORD");
        assert_eq!(ip.pre_install_registry[0].data, "1");
        assert_eq!(ip.post_install_registry.len(), 1);
        assert_eq!(ip.post_install_registry[0].value_type, "REG_SZ");
        assert_eq!(ip.post_install_registry[0].data, "metal");
        assert_eq!(ip.pre_rm_fake_dlls, vec!["d3dcompiler_47.dll"]);
        assert_eq!(ip.post_register_dlls, vec!["quartz.dll"]);
        assert_eq!(ip.lnk_files.len(), 1);
        assert_eq!(ip.lnk_files[0].args, "-silent");
        assert!(ip.post_install_reboot);
        assert_eq!(ip.install_notes, "Visit Steam for help.");
        assert_eq!(
            ip.post_install_url.as_deref(),
            Some("https://www.codeweavers.com/tips/steam")
        );

        // 32-bit template preference upgrade when enable_32bit == false
        let app32 = db
            .apps
            .iter()
            .find(|a| a.appid == "com.codeweavers.c4.100")
            .unwrap();
        assert_eq!(app32.preferred_template(true), BottleTemplate::Win7);
        assert_eq!(app32.preferred_template(false), BottleTemplate::Win7_64);
        assert!(!app32.is_tested_and_working());
    }

    #[test]
    fn parse_gzipped_tie_bytes() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(sample_xml().as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();

        let db = parse_tie_bytes(&compressed).expect("parse gzipped bytes");
        assert_eq!(db.apps.len(), 5);
        assert!(db.apps.iter().any(|a| a.appid == "com.codeweavers.c4.206"));
    }

    #[test]
    fn catalog_search_dependencies_matching_and_classification() {
        let db = parse_tie_bytes(sample_xml().as_bytes()).unwrap();
        let catalog = SoftwareCatalog::from_database(db, None);

        // Popular apps (hide_untested filters out rating=2 Classic App 32)
        let pop_all = catalog.popular_apps(false);
        assert_eq!(pop_all.len(), 2);
        let pop_working = catalog.popular_apps(true);
        assert_eq!(pop_working.len(), 1);
        assert_eq!(pop_working[0].appid, "com.codeweavers.c4.206");

        // Search by name, localized name, description, and hide_untested
        assert_eq!(catalog.search("steam", true, 10)[0].appid, "com.codeweavers.c4.206");
        assert_eq!(catalog.search("スチーム", true, 10)[0].appid, "com.codeweavers.c4.206");
        assert_eq!(catalog.search("productivity", false, 10)[0].appid, "com.codeweavers.c4.100");
        assert!(catalog.search("productivity", true, 10).is_empty());

        // Unknown app fallback
        let unknown = catalog.unknown_app();
        assert_eq!(unknown.appid, "com.codeweavers.unknown");
        assert!(unknown.is_unknown_app);

        // Installer glob matching (case-insensitive exact + wildcard)
        let m1 = catalog.match_installer_file(Path::new("/Users/test/Downloads/steamsetup.exe"));
        assert_eq!(m1.len(), 1);
        assert_eq!(m1[0].appid, "com.codeweavers.c4.206");
        let m2 = catalog.match_installer_file(Path::new("/tmp/SteamInstall_2026.MSI"));
        assert_eq!(m2.len(), 1);
        assert_eq!(m2[0].appid, "com.codeweavers.c4.206");

        // Transitive dependency resolution with cycle breaking: 206 -> pre(500 -> pre(501 -> cycle 206)), post(600)
        let deps = catalog.resolve_dependencies("com.codeweavers.c4.206");
        let dep_ids: Vec<&str> = deps.iter().map(|d| d.appid.as_str()).collect();
        assert_eq!(
            dep_ids,
            vec![
                "com.codeweavers.c4.501",
                "com.codeweavers.c4.500",
                "com.codeweavers.c4.600",
            ]
        );

        // Bottle classification for 64-bit-only Steam (win10_64, win11_64)
        let steam = catalog.get_by_appid("com.codeweavers.c4.206").unwrap();
        let b_win11 = make_bottle("Win11", BottleTemplate::Win11_64);
        let b_win10 = make_bottle("Win10", BottleTemplate::Win10_64);
        let b_win7_64 = make_bottle("Win7x64", BottleTemplate::Win7_64);
        let b_win7_32 = make_bottle("Win7x32", BottleTemplate::Win7);
        let bottles = vec![b_win11, b_win10, b_win7_64, b_win7_32];

        let bc = catalog.classify_bottles(steam, &bottles);
        assert_eq!(
            bc.recommended.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
            vec!["Win10", "Win11"] // ordered by Steam's preference (win10_64 then win11_64)
        );
        assert_eq!(
            bc.compatible.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
            vec!["Win7x64"]
        );
        assert_eq!(
            bc.incompatible.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
            vec!["Win7x32"]
        );

        // Template classification
        let tc = catalog.classify_templates(steam, true);
        assert_eq!(
            tc.recommended,
            vec![BottleTemplate::Win10_64, BottleTemplate::Win11_64]
        );
        assert!(tc.compatible.contains(&BottleTemplate::Win7_64));
        assert!(tc.incompatible.contains(&BottleTemplate::Win7));
        assert!(tc.incompatible.contains(&BottleTemplate::Win10));

        // 32-bit app with enable_32bit == false promotes Win7 -> Win7_64 as recommended
        let app32 = catalog.get_by_appid("com.codeweavers.c4.100").unwrap();
        let tc32 = catalog.classify_templates(app32, false);
        assert_eq!(tc32.recommended, vec![BottleTemplate::Win7_64]);
        assert!(tc32.incompatible.is_empty());
    }

    #[test]
    fn parse_crosstie_urls() {
        assert_eq!(
            SoftwareCatalog::parse_crosstie_url(
                "com-codeweavers-crossover-crosstie://com.codeweavers.c4.206"
            )
            .as_deref(),
            Some("com.codeweavers.c4.206")
        );
        assert_eq!(
            SoftwareCatalog::parse_crosstie_url(
                "com-codeweavers-crossover-crosstie://install/com.codeweavers.c4.16467/"
            )
            .as_deref(),
            Some("com.codeweavers.c4.16467")
        );
        assert_eq!(
            SoftwareCatalog::parse_crosstie_url(
                "com-codeweavers-crossover-crosstie://open?appid=com.codeweavers.c4.206"
            )
            .as_deref(),
            Some("com.codeweavers.c4.206")
        );
        assert_eq!(
            SoftwareCatalog::parse_crosstie_url("com-codeweavers-crossover-crosstie://206")
                .as_deref(),
            Some("com.codeweavers.c4.206")
        );
        assert_eq!(
            SoftwareCatalog::parse_crosstie_url("https://example.com/foo"),
            None
        );
        assert_eq!(
            SoftwareCatalog::parse_crosstie_url("com-codeweavers-crossover-crosstie://"),
            None
        );
    }

    #[test]
    fn medal_rating_labels_and_tooltips() {
        for (rating, expected_label) in [
            (5, "Runs Great"),
            (4, "Runs Well"),
            (3, "Limited Functionality"),
            (2, "Installs, Will Not Run"),
            (1, "Will Not Install"),
            (0, "Untested"),
        ] {
            let m = MedalRating {
                platform: "Mac".into(),
                rating,
                version: "26.0".into(),
                num_ratings: 10,
                last_tested: "2026-07-01T00:00:00Z".into(),
            };
            assert_eq!(m.rating_label(), expected_label);
            assert!(!m.rating_tooltip().is_empty());
        }
    }

    #[test]
    fn parse_real_crossover_tie_database() {
        let Some(engine) = EnginePaths::discover(None) else {
            eprintln!("Skipping real crossover.tie test (engine not installed)");
            return;
        };
        let tie_path = engine.crossover_tie();
        if !tie_path.is_file() {
            eprintln!("Skipping real crossover.tie test (file not found)");
            return;
        }

        let start = Instant::now();
        let db = parse_tie_file(&tie_path).expect("parse real crossover.tie");
        let elapsed = start.elapsed();
        eprintln!(
            "Parsed real crossover.tie: {} unique apps, {} highlighted Mac apps in {:?}",
            db.apps.len(),
            db.highlighted_mac_appids.len(),
            elapsed
        );

        assert!(
            db.apps.len() > 4000,
            "expected > 4000 apps, got {}",
            db.apps.len()
        );
        assert!(
            !db.highlighted_mac_appids.is_empty(),
            "expected highlighted Mac apps"
        );

        // Also test loading through SoftwareCatalog with real EnginePaths if available
        let unknown_path = engine.unknown_tie();
        let unknown_app = if unknown_path.is_file() {
            let udb = parse_tie_file(&unknown_path).expect("parse real unknown.tie");
            udb.apps
                .into_iter()
                .find(|a| a.appid == "com.codeweavers.unknown")
        } else {
            None
        };

        let catalog = SoftwareCatalog::from_database(db, unknown_app);
        let popular = catalog.popular_apps(true);
        assert!(!popular.is_empty(), "expected non-empty popular apps");
        eprintln!(
            "Popular Mac apps ({}): {:?}",
            popular.len(),
            popular.iter().map(|a| a.name.as_str()).collect::<Vec<_>>()
        );

        let steam_results = catalog.search("Steam", true, 20);
        assert!(!steam_results.is_empty(), "expected Steam search results");
        let steam = steam_results
            .iter()
            .find(|a| a.appid == "com.codeweavers.c4.206")
            .expect("expected Steam (com.codeweavers.c4.206) in search results");
        assert_eq!(steam_results[0].appid, "com.codeweavers.c4.206");
        assert!(steam.medal.is_some(), "expected Steam to have a medal rating");
        assert!(
            steam.medal.as_ref().unwrap().rating >= 3,
            "expected Steam rating >= 3"
        );
        assert!(
            !steam.bottle_templates.is_empty(),
            "expected Steam to have bottle templates"
        );
        assert_eq!(steam.preferred_template(false), BottleTemplate::Win10_64);

        // Match SteamSetup.exe
        let installer_matches =
            catalog.match_installer_file(Path::new("/Users/test/Downloads/SteamSetup.exe"));
        assert!(
            installer_matches
                .iter()
                .any(|a| a.appid == "com.codeweavers.c4.206"),
            "expected SteamSetup.exe to match Steam"
        );

        // Resolve Steam dependencies cleanly
        let steam_deps = catalog.resolve_dependencies("com.codeweavers.c4.206");
        assert!(!steam_deps.is_empty(), "expected Steam to have dependencies");

        // Verify XML entity unescaping on real data (Quicken Classic: "Productivity/Finance & Accounting")
        if let Some(quicken) = catalog.get_by_appid("com.codeweavers.c4.16467") {
            assert_eq!(quicken.name, "Quicken Classic");
            assert!(
                quicken
                    .categories
                    .iter()
                    .any(|c| c == "Productivity/Finance & Accounting"),
                "expected unescaped '&' in category, got {:?}",
                quicken.categories
            );
        }

        // Verify unknown.tie parsed fields
        let unk = catalog.unknown_app();
        assert_eq!(unk.appid, "com.codeweavers.unknown");
        assert!(unk.is_unknown_app);
        assert!(unk.install_profile.post_install_reboot);
        assert_eq!(unk.medal.as_ref().map(|m| m.rating), Some(0));
        assert_eq!(unk.medal.as_ref().map(|m| m.rating_label()), Some("Untested"));

        // Verify SoftwareCatalog::load works end-to-end if EnginePaths::discover finds CrossOver.app
        if let Some(engine) = EnginePaths::discover(None) {
            let user = UserPaths {
                home: PathBuf::from("/tmp/cx-catalog-test"),
                cx_home: PathBuf::from("/tmp/cx-catalog-test"),
                bottles_dir: PathBuf::from("/tmp/cx-catalog-test/Bottles"),
                managed_bottles_dirs: Vec::new(),
                programs_dir: PathBuf::from("/tmp/cx-catalog-test/Programs"),
                tie_dir: PathBuf::from("/tmp/cx-catalog-test/tie"),
                installer_cache_dir: PathBuf::from("/tmp/cx-catalog-test/cache"),
                logs_dir: PathBuf::from("/tmp/cx-catalog-test/logs"),
            };
            let loaded = SoftwareCatalog::load(&engine, &user).expect("SoftwareCatalog::load");
            assert!(loaded.app_count() > 4000);
            assert_eq!(loaded.unknown_app().appid, "com.codeweavers.unknown");
        }
    }

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cx-catalog-test-{}-{}-{}",
            label,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn parse_detection_cd_and_revoke_fields_from_real_crossover_tie() {
        let Some(engine) = EnginePaths::discover(None) else {
            eprintln!("Skipping real crossover.tie detection parse test (engine not installed)");
            return;
        };
        let tie_path = engine.crossover_tie();
        if !tie_path.is_file() {
            eprintln!("Skipping real crossover.tie detection parse test (file not found)");
            return;
        }

        let db = parse_tie_file(&tie_path).expect("parse real crossover.tie");

        assert!(
            !db.revoked_ranges.is_empty(),
            "expected at least one <revokelist> entry"
        );
        assert!(
            db.revoked_ranges
                .iter()
                .any(|(appid, _)| appid == "com.codeweavers.c4.16342"),
            "expected com.codeweavers.c4.16342 in revoked_ranges, got {:?}",
            db.revoked_ranges
        );

        let with_file_globs = db
            .apps
            .iter()
            .filter(|a| !a.installed_file_globs.is_empty())
            .count();
        let with_display_pats = db
            .apps
            .iter()
            .filter(|a| !a.installed_display_patterns.is_empty())
            .count();
        let with_key_pats = db
            .apps
            .iter()
            .filter(|a| !a.installed_key_patterns.is_empty())
            .count();
        let with_reg_globs = db
            .apps
            .iter()
            .filter(|a| !a.installed_registry_globs.is_empty())
            .count();
        let with_cd_pats = db
            .apps
            .iter()
            .filter(|a| !a.cd_patterns.is_empty())
            .count();
        let with_cd_content_pats = db
            .apps
            .iter()
            .filter(|a| a.cd_patterns.iter().any(|p| !p.patterns.is_empty()))
            .count();

        assert!(with_file_globs > 50, "expected >50 apps with installedfileglob, got {}", with_file_globs);
        assert!(with_display_pats > 100, "expected >100 apps with installeddisplaypattern, got {}", with_display_pats);
        assert!(with_key_pats > 100, "expected >100 apps with installedkeypattern, got {}", with_key_pats);
        assert!(with_reg_globs > 10, "expected >10 apps with installedregistryglob, got {}", with_reg_globs);
        assert!(with_cd_pats > 100, "expected >100 apps with cd_patterns, got {}", with_cd_pats);
        assert!(with_cd_content_pats > 50, "expected >50 apps with cd content patterns, got {}", with_cd_content_pats);
    }

    #[test]
    fn app_detector_files_registry_uninstall_and_missing_deps() {
        let bottle_dir = make_temp_dir("bottle");
        let drive_c = bottle_dir.join("drive_c");
        std::fs::create_dir_all(drive_c.join("Program Files (x86)/Valve/Steam")).unwrap();
        std::fs::write(
            drive_c.join("Program Files (x86)/Valve/Steam/steam.exe"),
            b"MZ",
        )
        .unwrap();
        std::fs::create_dir_all(drive_c.join("windows/system32")).unwrap();
        std::fs::write(drive_c.join("windows/system32/d3dcompiler_47.dll"), b"MZ").unwrap();
        std::fs::create_dir_all(drive_c.join("users/crossover/AppData/Roaming/MyApp")).unwrap();
        std::fs::write(
            drive_c.join("users/crossover/AppData/Roaming/MyApp/config.ini"),
            b"ok=1",
        )
        .unwrap();

        std::fs::write(
            bottle_dir.join("system.reg"),
            r#"WINE REGISTRY Version 2
#arch=win64

[Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{90170409-78E1-11D2-B60F-006097C998E7}] 1700000000
"DisplayName"="Adobe Photoshop 7.0"
"UninstallString"="msiexec /x"

[Software\\Classes\\CLSID\\{54AF9350-1923-11D3-9CA4-00C04F72C514}\\ProgID] 1700000000
@="MDACVer.Version.2.81"
"#,
        )
        .unwrap();
        std::fs::write(
            bottle_dir.join("user.reg"),
            r#"WINE REGISTRY Version 2

[Software\\Blizzard Entertainment\\Diablo II] 1700000000
"InstallPath"="C:\\Diablo II"
"#,
        )
        .unwrap();

        let mut bottle = make_bottle("TestBottle", BottleTemplate::Win10_64);
        bottle.path = bottle_dir.clone();
        bottle.creator_appid = Some("com.example.game".to_string());
        bottle.installed_software.push(cx_core::InstalledSoftware {
            display_name: "Visual C++ 2022 Redistributable".to_string(),
            display_version: Some("14.38".to_string()),
            publisher: Some("Microsoft".to_string()),
            uninstall_string: Some("vc_redist.exe /uninstall".to_string()),
            quiet_uninstall_string: None,
            registry_key: "Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\VC2022_x64".to_string(),
        });

        // File glob with %ProgramFiles% (resolves Program Files (x86) on 64-bit bottle)
        let app_file = AppProfile {
            appid: "com.example.steam".into(),
            installed_file_globs: vec!["%ProgramFiles%/Valve/Steam/steam.exe".into()],
            ..AppProfile::default()
        };
        assert!(AppDetector::is_app_installed(&app_file, &bottle));

        // File glob with %AppData% and %System32%
        let app_appdata = AppProfile {
            appid: "com.example.appdata".into(),
            installed_file_globs: vec!["%AppData%/MyApp/config.*".into()],
            ..AppProfile::default()
        };
        assert!(AppDetector::is_app_installed(&app_appdata, &bottle));

        let app_sys32 = AppProfile {
            appid: "com.example.d3dc".into(),
            installed_file_globs: vec!["%System32%/d3dcompiler_47.dll".into()],
            ..AppProfile::default()
        };
        assert!(AppDetector::is_app_installed(&app_sys32, &bottle));

        // DisplayName regex match against bottle.installed_software
        let app_disp = AppProfile {
            appid: "com.example.vc".into(),
            installed_display_patterns: vec!["Visual C\\+\\+.*2022".into()],
            ..AppProfile::default()
        };
        assert!(AppDetector::is_app_installed(&app_disp, &bottle));

        // Key pattern regex match against bottle.installed_software + system.reg GUID
        let app_key_guid = AppProfile {
            appid: "com.example.ps".into(),
            installed_key_patterns: vec!["{..17....-78E1-11D2-B60F-006097C998E7}".into()],
            ..AppProfile::default()
        };
        assert!(AppDetector::is_app_installed(&app_key_guid, &bottle));

        // Registry glob: key existence in user.reg
        let app_reg_key = AppProfile {
            appid: "com.example.d2".into(),
            installed_registry_globs: vec![
                "HKEY_CURRENT_USER/Software/Blizzard Entertainment/Diablo II".into(),
            ],
            ..AppProfile::default()
        };
        assert!(AppDetector::is_app_installed(&app_reg_key, &bottle));

        // Registry glob: default value `@` matching data in system.reg
        let app_reg_default = AppProfile {
            appid: "com.example.mdac".into(),
            installed_registry_globs: vec![
                "HKEY_LOCAL_MACHINE/Software/Classes/CLSID/{54AF9350-1923-11D3-9CA4-00C04F72C514}/ProgID|@=MDACVer.Version.2.81".into(),
            ],
            ..AppProfile::default()
        };
        assert!(AppDetector::is_app_installed(&app_reg_default, &bottle));

        // Missing app should return false
        let app_missing = AppProfile {
            appid: "com.example.missing".into(),
            installed_file_globs: vec!["%System32%/nonexistent_runtime.dll".into()],
            ..AppProfile::default()
        };
        assert!(!AppDetector::is_app_installed(&app_missing, &bottle));

        // Transitive find_missing_dependencies:
        // game -> pre(dep_installed, dep_missing, dep_virtual_no_rules)
        let game = AppProfile {
            appid: "com.example.game".into(),
            name: "Example Game".into(),
            install_profile: InstallProfile {
                pre_dependencies: vec![
                    "com.example.d3dc".into(),
                    "com.example.missing".into(),
                    "com.example.virtual".into(),
                ],
                ..InstallProfile::default()
            },
            ..AppProfile::default()
        };
        let virtual_dep = AppProfile {
            appid: "com.example.virtual".into(),
            name: "Virtual Meta Dep".into(),
            ..AppProfile::default()
        };
        let db = TieDatabase {
            apps: vec![game, app_sys32, app_missing, virtual_dep],
            ..TieDatabase::default()
        };
        let catalog = SoftwareCatalog::from_database(db, None);

        let missing = AppDetector::find_missing_dependencies(&catalog, &bottle);
        let missing_ids: Vec<&str> = missing.iter().map(|a| a.appid.as_str()).collect();
        assert_eq!(missing_ids, vec!["com.example.missing"]);

        let _ = std::fs::remove_dir_all(&bottle_dir);
    }

    #[test]
    fn cd_detector_matches_installer_directory_and_content_patterns() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<c4p>
  <applications>
    <app appid="com.codeweavers.c4.10">
      <name>Half-Life</name>
      <appprofile>
        <flag>application</flag>
      </appprofile>
      <cdprofile>
        <cdglob>
          <glob>DATA.TAG</glob>
          <pattern>Application=Half-Life</pattern>
        </cdglob>
      </cdprofile>
    </app>
    <app appid="com.codeweavers.c4.20">
      <name>Office XP</name>
      <appprofile>
        <flag>application</flag>
      </appprofile>
      <cdprofile>
        <cdglob>
          <glob>FILES/SETUP/SETUP.INI</glob>
          <pattern>ProductCode=\{..1B....-6000-11D3-8CFE-0050048383C9\}</pattern>
        </cdglob>
      </cdprofile>
    </app>
    <app appid="com.codeweavers.c4.30">
      <name>Simple Disc</name>
      <appprofile>
        <flag>application</flag>
      </appprofile>
      <cdprofile>
        <cdglob>
          <glob>setup*.exe</glob>
        </cdglob>
      </cdprofile>
    </app>
  </applications>
</c4p>"#;

        let db = parse_tie_bytes(xml.as_bytes()).expect("parse cd xml");
        let catalog = SoftwareCatalog::from_database(db, None);

        let cd_dir = make_temp_dir("cd");
        std::fs::write(
            cd_dir.join("data.tag"),
            "[TagInfo]\r\nCompany=Sierra\r\nApplication=Half-Life\r\n",
        )
        .unwrap();
        std::fs::create_dir_all(cd_dir.join("files/setup")).unwrap();
        std::fs::write(
            cd_dir.join("files/setup/setup.ini"),
            "[MSI]\r\nProductCode={901B0409-6000-11D3-8CFE-0050048383C9}\r\n",
        )
        .unwrap();

        let matches = CdDetector::match_directory(&catalog, &cd_dir);
        let ids: Vec<&str> = matches.iter().map(|a| a.appid.as_str()).collect();
        assert!(ids.contains(&"com.codeweavers.c4.10"), "expected Half-Life match, got {:?}", ids);
        assert!(ids.contains(&"com.codeweavers.c4.20"), "expected Office XP match, got {:?}", ids);
        assert!(!ids.contains(&"com.codeweavers.c4.30"), "did not expect Simple Disc match");

        // Changing DATA.TAG content should stop Half-Life from matching.
        std::fs::write(cd_dir.join("data.tag"), "Application=OtherGame\r\n").unwrap();
        let matches2 = CdDetector::match_directory(&catalog, &cd_dir);
        let ids2: Vec<&str> = matches2.iter().map(|a| a.appid.as_str()).collect();
        assert!(!ids2.contains(&"com.codeweavers.c4.10"));
        assert!(ids2.contains(&"com.codeweavers.c4.20"));

        let _ = std::fs::remove_dir_all(&cd_dir);
    }

    #[test]
    fn split_signature_and_taste_c4p_verify_real_crossover_tie() {
        let Some(engine) = EnginePaths::discover(None) else {
            eprintln!("Skipping real signature verification test (CrossOver.app not found)");
            return;
        };
        let tie_path = engine.crossover_tie();
        let pubkey_path = engine.cx_root.join("share/crossover/data/tie.pub");
        if !tie_path.is_file() || !pubkey_path.is_file() {
            eprintln!("Skipping real signature verification test (tie or tie.pub missing)");
            return;
        }

        // 1. Real crossover.tie embedded SHA2-256 signature splits cleanly & verifies with tie.pub!
        let raw = std::fs::read(&tie_path).expect("read real crossover.tie");
        let (data, sig_opt) = split_tie_signature(&raw);
        let (algo, sig_bytes) = sig_opt.expect("expected embedded signature in crossover.tie");
        assert_eq!(algo, "sha256");
        assert!(!sig_bytes.is_empty());
        assert!(
            verify_signature_with_pubkey(&data, &sig_bytes, algo, &pubkey_path),
            "expected RSA SHA2-256 signature of real crossover.tie to verify against tie.pub"
        );

        // 2. Builtin path inside CX_ROOT -> TrustedBuiltin
        assert_eq!(taste_c4p(&tie_path, &engine), CrossTieTrust::TrustedBuiltin);

        // 3. Copy of signed crossover.tie outside CX_ROOT -> TrustedSigned
        let tmp_dir = make_temp_dir("trust");
        let signed_copy = tmp_dir.join("downloaded.tie");
        std::fs::write(&signed_copy, &raw).unwrap();
        assert_eq!(taste_c4p(&signed_copy, &engine), CrossTieTrust::TrustedSigned);

        // 4. Stripped data + detached sibling `.sha256` -> TrustedSigned
        let detached_tie = tmp_dir.join("detached.tie");
        let detached_sig = tmp_dir.join("detached.tie.sha256");
        std::fs::write(&detached_tie, &data).unwrap();
        std::fs::write(&detached_sig, &sig_bytes).unwrap();
        assert_eq!(taste_c4p(&detached_tie, &engine), CrossTieTrust::TrustedSigned);

        // 5. Valid XML without signature outside CX_ROOT -> Untrusted
        let unsigned_tie = tmp_dir.join("unsigned.tie");
        std::fs::write(
            &unsigned_tie,
            b"<?xml version=\"1.0\"?><c4p><applications></applications></c4p>\n",
        )
        .unwrap();
        assert_eq!(taste_c4p(&unsigned_tie, &engine), CrossTieTrust::Untrusted);

        // 6. Malformed XML -> Invalid
        let bad_tie = tmp_dir.join("broken.tie");
        std::fs::write(&bad_tie, b"<c4p><applications></wrong></c4p>").unwrap();
        assert!(matches!(
            taste_c4p(&bad_tie, &engine),
            CrossTieTrust::Invalid(_)
        ));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn parse_trebuchet_ms_self_extract_and_files_to_copy_from_real_crossover_tie() {
        let Some(engine) = EnginePaths::discover(None) else {
            eprintln!("Skipping real crossover.tie TrebuchetMS test (engine not installed)");
            return;
        };
        let tie_path = engine.crossover_tie();
        if !tie_path.is_file() {
            eprintln!("Skipping real crossover.tie TrebuchetMS test (file not found)");
            return;
        }

        let db = parse_tie_file(&tie_path).expect("parse real crossover.tie");
        let trebuc = db
            .apps
            .iter()
            .find(|a| a.appid == "com.codeweavers.c4.6956")
            .expect("expected TrebuchetMS (com.codeweavers.c4.6956) in crossover.tie");

        let ip = &trebuc.install_profile;
        assert_eq!(ip.self_extract_threshold, Some(330));
        assert_eq!(
            ip.self_extract_options,
            vec!["/T:%ExtractDir%".to_string(), "/C".to_string()]
        );
        assert_eq!(ip.self_extract_silent_options, vec!["/Q".to_string()]);
        assert_eq!(
            ip.files_to_copy,
            vec![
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
            ]
        );
        assert_eq!(ip.installer_globs, vec!["trebuc.ttf".to_string()]);
    }

    #[test]
    fn updater_md5_matches_rfc1321_vectors() {
        assert_eq!(
            updater::md5_hex(b""),
            "d41d8cd98f00b204e9800998ecf8427e"
        );
        assert_eq!(
            updater::md5_hex(b"abc"),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            updater::md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }
}
