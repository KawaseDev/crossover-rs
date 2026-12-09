use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::DateTime;
use cx_core::BottleTemplate;
use flate2::read::GzDecoder;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde::{Deserialize, Serialize};

/// Default CrossOver version cap used when deduplicating `<app>` profiles with `<cxversion>`.
pub const DEFAULT_CX_VERSION: (u32, u32, u32) = (26, 3, 0);

/// Parsed contents of a CrossTie `.tie` or `.c4p` XML database.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TieDatabase {
    pub highlighted_mac_appids: Vec<String>,
    pub apps: Vec<AppProfile>,
    pub autorun_appid: Option<String>,
    pub revoked_ranges: Vec<(String, String)>,
}

/// A `<cdglob>` entry from `<cdprofile>` matching a file glob and optional content patterns.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CdPattern {
    pub glob: String,
    pub patterns: Vec<String>,
}

/// Compatibility rating medal for an application on a specific platform and CrossOver version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MedalRating {
    pub platform: String,
    pub rating: u8,
    pub version: String,
    pub num_ratings: u32,
    pub last_tested: String,
}

impl MedalRating {
    pub fn rating_label(&self) -> &'static str {
        match self.rating {
            5 => "Runs Great",
            4 => "Runs Well",
            3 => "Limited Functionality",
            2 => "Installs, Will Not Run",
            1 => "Will Not Install",
            _ => "Untested",
        }
    }

    pub fn rating_tooltip(&self) -> &'static str {
        match self.rating {
            5 => "This application runs great with CrossOver.",
            4 => "This application runs well with CrossOver, with minor issues.",
            3 => "This application installs and runs, but has limited functionality.",
            2 => "This application installs, but will not run properly.",
            1 => "This application will not install or is known not to work.",
            _ => "This application has not been tested with CrossOver.",
        }
    }

    pub fn last_tested_message(&self) -> String {
        let formatted_date = format_tested_date(&self.last_tested);
        match (!self.version.is_empty(), formatted_date) {
            (true, Some(date)) => {
                format!("Last tested with CrossOver {} on {}", self.version, date)
            }
            (true, None) => format!("Last tested with CrossOver {}", self.version),
            (false, Some(date)) => format!("Last tested on {}", date),
            (false, None) => "Not yet tested".to_string(),
        }
    }
}

/// A Windows registry modification specified in `<preinstallregistry>` or `<postinstallregistry>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub key: String,
    pub value_name: String,
    pub value_type: String,
    pub data: String,
}

/// A Windows `.lnk` shortcut specification from `<lnkfile>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LnkSpec {
    pub shortcut: String,
    pub target: String,
    pub workdir: String,
    pub args: String,
}

/// A `<filestocopy>` entry specifying files to copy from an unpacked/extracted directory into the bottle.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileCopySpec {
    pub glob: String,
    pub dst: String,
}

/// Installation instructions and tweaks from `<installprofile>`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InstallProfile {
    pub pre_dependencies: Vec<String>,
    pub post_dependencies: Vec<String>,
    pub installer_globs: Vec<String>,
    pub local_installer_globs: Vec<String>,
    pub installer_treat_as: Option<String>,
    pub installer_options: Vec<String>,
    pub installer_silent_options: Vec<String>,
    pub self_extract_threshold: Option<u64>,
    pub self_extract_options: Vec<String>,
    pub self_extract_silent_options: Vec<String>,
    pub files_to_copy: Vec<FileCopySpec>,
    pub installer_winver: Option<String>,
    pub dll_overrides: Vec<(String, String)>,
    pub installer_env: Vec<(String, String)>,
    pub pre_install_env: Vec<(String, String)>,
    pub pre_install_registry: Vec<RegistryEntry>,
    pub post_install_registry: Vec<RegistryEntry>,
    pub pre_rm_fake_dlls: Vec<String>,
    pub post_register_dlls: Vec<String>,
    pub lnk_files: Vec<LnkSpec>,
    pub post_install_reboot: bool,
    pub install_notes: String,
    pub post_install_url: Option<String>,
}

impl InstallProfile {
    fn merge_from(&mut self, other: InstallProfile) {
        extend_unique(&mut self.pre_dependencies, other.pre_dependencies);
        extend_unique(&mut self.post_dependencies, other.post_dependencies);
        extend_unique(&mut self.installer_globs, other.installer_globs);
        extend_unique(&mut self.local_installer_globs, other.local_installer_globs);
        if self.installer_treat_as.is_none() {
            self.installer_treat_as = other.installer_treat_as;
        }
        extend_unique(&mut self.installer_options, other.installer_options);
        extend_unique(
            &mut self.installer_silent_options,
            other.installer_silent_options,
        );
        if self.self_extract_threshold.is_none() {
            self.self_extract_threshold = other.self_extract_threshold;
        }
        extend_unique(&mut self.self_extract_options, other.self_extract_options);
        extend_unique(
            &mut self.self_extract_silent_options,
            other.self_extract_silent_options,
        );
        for spec in other.files_to_copy {
            if !self.files_to_copy.contains(&spec) {
                self.files_to_copy.push(spec);
            }
        }
        if self.installer_winver.is_none() {
            self.installer_winver = other.installer_winver;
        }
        for pair in other.dll_overrides {
            if !self.dll_overrides.contains(&pair) {
                self.dll_overrides.push(pair);
            }
        }
        for pair in other.installer_env {
            if !self.installer_env.contains(&pair) {
                self.installer_env.push(pair);
            }
        }
        for pair in other.pre_install_env {
            if !self.pre_install_env.contains(&pair) {
                self.pre_install_env.push(pair);
            }
        }
        self.pre_install_registry.extend(other.pre_install_registry);
        self.post_install_registry
            .extend(other.post_install_registry);
        extend_unique(&mut self.pre_rm_fake_dlls, other.pre_rm_fake_dlls);
        extend_unique(&mut self.post_register_dlls, other.post_register_dlls);
        self.lnk_files.extend(other.lnk_files);
        self.post_install_reboot |= other.post_install_reboot;
        if self.install_notes.is_empty() && !other.install_notes.is_empty() {
            self.install_notes = other.install_notes;
        }
        if self.post_install_url.is_none() {
            self.post_install_url = other.post_install_url;
        }
    }
}

/// Complete metadata and installation recipe for a CrossTie application or component.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppProfile {
    pub appid: String,
    pub name: String,
    pub localized_names: Vec<String>,
    pub description: String,
    pub categories: Vec<String>,
    pub flags: Vec<String>,
    pub medal: Option<MedalRating>,
    pub bottle_templates: Vec<String>,
    pub steam_id: Option<String>,
    pub download_url: Option<String>,
    pub download_url64: Option<String>,
    pub download_page_url: Option<String>,
    pub download_globs: Vec<String>,
    pub cd_globs: Vec<String>,
    pub cd_patterns: Vec<CdPattern>,
    pub installed_key_patterns: Vec<String>,
    pub installed_display_patterns: Vec<String>,
    pub installed_registry_globs: Vec<String>,
    pub installed_file_globs: Vec<String>,
    pub install_profile: InstallProfile,
    pub source_file: Option<PathBuf>,
    pub is_unknown_app: bool,
}

impl AppProfile {
    /// Extracts the CodeWeavers compatibility database URL if `appid` is `com.codeweavers.c4.<id>`.
    pub fn c4p_info_url(&self) -> Option<String> {
        let id = self.appid.strip_prefix("com.codeweavers.c4.")?;
        if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
            Some(format!(
                "https://www.codeweavers.com/compatibility/crossover/{}",
                id
            ))
        } else {
            None
        }
    }

    /// Returns the best matching `BottleTemplate` from `bottle_templates`, honoring `enable_32bit`.
    pub fn preferred_template(&self, enable_32bit: bool) -> BottleTemplate {
        for raw in &self.bottle_templates {
            if let Some(tmpl) = BottleTemplate::from_id(raw) {
                if enable_32bit || tmpl.is_64bit() {
                    return tmpl;
                }
            }
        }
        // If only 32-bit templates were listed and 32-bit is disabled, upgrade the first to 64-bit.
        for raw in &self.bottle_templates {
            if let Some(tmpl) = BottleTemplate::from_id(raw) {
                return upgrade_to_64bit(tmpl);
            }
        }
        BottleTemplate::Win10_64
    }

    /// True if the application has a compatibility medal with rating >= 3 ("Limited Functionality" or better).
    pub fn is_tested_and_working(&self) -> bool {
        self.medal.as_ref().is_some_and(|m| m.rating >= 3)
    }

    /// True if this entry is a user-facing application (has `application` flag and not `hidden`).
    pub fn is_application(&self) -> bool {
        let has_app = self
            .flags
            .iter()
            .any(|f| f.eq_ignore_ascii_case("application"));
        let is_hidden = self.flags.iter().any(|f| f.eq_ignore_ascii_case("hidden"));
        has_app && !is_hidden
    }
}

pub(crate) fn upgrade_to_64bit(tmpl: BottleTemplate) -> BottleTemplate {
    match tmpl {
        BottleTemplate::Win11_64 => BottleTemplate::Win11_64,
        BottleTemplate::Win10_64 | BottleTemplate::Win10 => BottleTemplate::Win10_64,
        BottleTemplate::Win8_64 | BottleTemplate::Win8 => BottleTemplate::Win8_64,
        BottleTemplate::Win7_64 | BottleTemplate::Win7 => BottleTemplate::Win7_64,
        BottleTemplate::WinVista_64 | BottleTemplate::WinVista => BottleTemplate::WinVista_64,
        BottleTemplate::WinXp_64 | BottleTemplate::WinXp => BottleTemplate::WinXp_64,
        BottleTemplate::Win2000 | BottleTemplate::Win98 => BottleTemplate::Win10_64,
    }
}

/// Parses a dotted version string (e.g. `"26.3.0.39832"` or `"17.5"`) into `(major, minor, patch)`.
pub fn parse_version_tuple(version: &str) -> (u32, u32, u32) {
    parse_version_bytes(version.as_bytes())
}

#[inline]
fn parse_version_bytes(bytes: &[u8]) -> (u32, u32, u32) {
    let mut parts = [0u32; 3];
    let mut idx = 0usize;
    let mut cur = 0u32;
    let mut in_num = false;
    for &b in bytes {
        if b.is_ascii_digit() {
            cur = cur.saturating_mul(10).saturating_add((b - b'0') as u32);
            in_num = true;
        } else if in_num {
            parts[idx] = cur;
            idx += 1;
            if idx == 3 {
                break;
            }
            cur = 0;
            in_num = false;
        }
    }
    if in_num && idx < 3 {
        parts[idx] = cur;
    }
    (parts[0], parts[1], parts[2])
}

#[inline]
fn parse_u32_bytes(bytes: &[u8]) -> u32 {
    let mut val = 0u32;
    for &b in bytes {
        if b.is_ascii_digit() {
            val = val.saturating_mul(10).saturating_add((b - b'0') as u32);
        }
    }
    val
}

fn format_tested_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.format("%b %d, %Y").to_string());
    }
    if trimmed.len() >= 10 {
        return Some(trimmed[..10].to_string());
    }
    Some(trimmed.to_string())
}

/// Reads and parses a `.tie` or `.c4p` file (supports plain XML and `.gz` compressed XML).
pub fn parse_tie_file(path: &Path) -> Result<TieDatabase> {
    parse_tie_file_for_version(path, DEFAULT_CX_VERSION)
}

/// Reads and parses a `.tie` or `.c4p` file, selecting `<app>` profiles up to `max_cx_version`.
pub fn parse_tie_file_for_version(
    path: &Path,
    max_cx_version: (u32, u32, u32),
) -> Result<TieDatabase> {
    let raw = std::fs::read(path)
        .with_context(|| format!("failed to read CrossTie file {}", path.display()))?;

    let mut db = if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        let mut decoder = GzDecoder::new(&raw[..]);
        let mut decompressed = Vec::with_capacity(raw.len().saturating_mul(4));
        decoder
            .read_to_end(&mut decompressed)
            .with_context(|| format!("failed to decompress gzip CrossTie file {}", path.display()))?;
        parse_tie_bytes_for_version(&decompressed, max_cx_version)?
    } else {
        parse_tie_bytes_for_version(&raw, max_cx_version)?
    };

    let source = Some(path.to_path_buf());
    for app in &mut db.apps {
        app.source_file = source.clone();
    }
    Ok(db)
}

/// Parses `<c4p>` XML bytes using the default CrossOver version cap (`26.3.0`).
pub fn parse_tie_bytes(data: &[u8]) -> Result<TieDatabase> {
    parse_tie_bytes_for_version(data, DEFAULT_CX_VERSION)
}

/// Parses `<c4p>` XML bytes, deduplicating versioned `<app>` entries for `max_cx_version`.
pub fn parse_tie_bytes_for_version(
    data: &[u8],
    max_cx_version: (u32, u32, u32),
) -> Result<TieDatabase> {
    // Support raw gzipped slices as well as plain XML.
    if data.len() >= 2 && data[0] == 0x1f && data[1] == 0x8b {
        let mut decoder = GzDecoder::new(data);
        let mut decompressed = Vec::with_capacity(data.len().saturating_mul(4));
        decoder
            .read_to_end(&mut decompressed)
            .context("failed to decompress gzip CrossTie bytes")?;
        return parse_tie_bytes_for_version(&decompressed, max_cx_version);
    }

    match std::str::from_utf8(data) {
        Ok(s) => parse_tie_str(s, max_cx_version),
        Err(_) => {
            let owned = String::from_utf8_lossy(data);
            parse_tie_str(&owned, max_cx_version)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Root,
    HighlightedApps,
    RevokeList,
    Autorun,
    Applications,
    App,
    AppProfile,
    InstalledRegistryGlob,
    InstallProfile,
    UseIf { not_depth: u8 },
    CdProfile,
    CdGlob,
    Registry { is_post: bool },
    RegistryValue { is_post: bool },
    Env { is_pre: bool },
    LnkFile,
    FilesToCopy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextTarget {
    None,
    Autorun,
    CxVersion,
    Name { lang: LangPref },
    Description { lang: LangPref },
    Category,
    Flag,
    BottleTemplate,
    SteamId,
    DownloadUrl { lang: LangPref },
    DownloadUrl64 { lang: LangPref },
    DownloadPageUrl { lang: LangPref },
    DownloadGlob,
    InstalledKeyPattern,
    InstalledDisplayPattern,
    InstalledFileGlob,
    InstalledRegDirect,
    InstalledRegKey,
    InstalledRegValue,
    InstalledRegData,
    MedalText,
    CdGlob,
    CdGlobPattern,
    PreDependency,
    PostDependency,
    InstallerGlob,
    LocalInstallerGlob,
    InstallerTreatAs,
    InstallerOption,
    InstallerSilentOption,
    SelfExtractThreshold,
    SelfExtractOption,
    SelfExtractSilentOption,
    FileCopyGlob,
    FileCopyDst,
    InstallerWinver,
    DllOverrides,
    EnvName,
    EnvValue,
    RegKey,
    RegValueName,
    RegValueData,
    PreRmFakeDll,
    PostRegisterDll,
    LnkShortcut,
    LnkTarget,
    LnkWorkdir,
    LnkArgs,
    PostInstallReboot,
    InstallNotes { lang: LangPref },
    PostInstallUrl { lang: LangPref },
    UseIfEqual { attr_kind: UseIfAttr },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LangPref {
    Default,
    English,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UseIfAttr {
    Locale,
    Platform,
    BottleTemplate,
    Other,
}

#[derive(Debug, Clone, Copy)]
struct InlineBytes<const N: usize> {
    buf: [u8; N],
    len: u8,
}

impl<const N: usize> InlineBytes<N> {
    const fn empty() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    fn from_slice(src: &[u8]) -> Self {
        let len = src.len().min(N);
        let mut buf = [0u8; N];
        buf[..len].copy_from_slice(&src[..len]);
        Self {
            buf,
            len: len as u8,
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }

    fn to_string_lossy(&self) -> String {
        String::from_utf8_lossy(self.as_slice()).into_owned()
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingMedal {
    is_mac: bool,
    platform: InlineBytes<16>,
    rating: Option<u8>,
    version: InlineBytes<24>,
    version_tuple: (u32, u32, u32),
    num_ratings: u32,
    last_tested: InlineBytes<32>,
    fallback_text_rating: u8,
}

impl PendingMedal {
    fn beats(&self, prev: &PendingMedal) -> bool {
        (
            self.is_mac,
            self.version_tuple,
            self.rating.is_some(),
            self.last_tested.as_slice(),
        ) >= (
            prev.is_mac,
            prev.version_tuple,
            prev.rating.is_some(),
            prev.last_tested.as_slice(),
        )
    }

    fn into_medal(self) -> MedalRating {
        let rating = self.rating.unwrap_or(self.fallback_text_rating);
        MedalRating {
            platform: self.platform.to_string_lossy(),
            rating,
            version: self.version.to_string_lossy(),
            num_ratings: self.num_ratings,
            last_tested: self.last_tested.to_string_lossy(),
        }
    }
}

fn parse_tie_str(xml: &str, max_cx_version: (u32, u32, u32)) -> Result<TieDatabase> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut db = TieDatabase::default();
    let mut app_index: HashMap<String, (usize, (u32, u32, u32))> = HashMap::with_capacity(4600);

    let mut section = Section::Root;
    let mut skip_depth: usize = 0;
    let mut text_target = TextTarget::None;
    let mut text_buf = String::with_capacity(512);

    // Current <app> working state
    let mut cur_app = AppProfile::default();
    let mut cur_cx_versions: Vec<(u32, u32, u32)> = Vec::with_capacity(4);
    let mut has_default_name = false;
    let mut has_default_desc = false;
    let mut has_default_dl_url = false;
    let mut has_default_dl_url64 = false;
    let mut has_default_dl_page = false;
    let mut best_medal: Option<PendingMedal> = None;
    let mut capture_medal_text = false;

    // Current <installprofile> working state
    let mut cur_ip = InstallProfile::default();
    let mut ip_has_default_notes = false;
    let mut ip_has_default_post_url = false;
    let mut ip_skip_useif = false;

    // Current sub-element scratch state
    let mut env_name = String::new();
    let mut env_val = String::new();
    let mut reg_key = String::new();
    let mut reg_val_name = String::new();
    let mut reg_val_data = String::new();
    let mut reg_val_type_attr: Option<String> = None;
    let mut lnk = LnkSpec::default();
    let mut file_copy = FileCopySpec::default();
    let mut inst_reg_key = String::new();
    let mut inst_reg_val = String::new();
    let mut inst_reg_data = String::new();
    let mut cur_cd_pattern = CdPattern::default();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                if skip_depth > 0 {
                    skip_depth += 1;
                    continue;
                }
                let name = e.name();
                let tag = name.as_ref();

                match section {
                    Section::Root => match tag {
                        b"c4p" => {}
                        b"highlightedapps" => section = Section::HighlightedApps,
                        b"applications" => section = Section::Applications,
                        b"autorun" => {
                            if let Some(appid) = get_attr_string(&e, b"appid") {
                                db.autorun_appid = Some(appid);
                            }
                            section = Section::Autorun;
                            text_target = TextTarget::Autorun;
                            text_buf.clear();
                        }
                        b"disabledlicenses" => {
                            skip_depth = 1;
                        }
                        b"revokelist" => {
                            section = Section::RevokeList;
                        }
                        _ => {}
                    },
                    Section::HighlightedApps => {
                        if tag == b"highlightedapp" {
                            record_highlighted_app(&e, &mut db.highlighted_mac_appids);
                        }
                    }
                    Section::RevokeList => {
                        if tag == b"revokeapp" {
                            record_revoke_app(&e, &mut db.revoked_ranges);
                        }
                    }
                    Section::Autorun => {
                        if tag == b"appid" {
                            text_target = TextTarget::Autorun;
                            text_buf.clear();
                        }
                    }
                    Section::Applications => {
                        if tag == b"app" {
                            cur_app = AppProfile::default();
                            cur_cx_versions.clear();
                            has_default_name = false;
                            has_default_desc = false;
                            has_default_dl_url = false;
                            has_default_dl_url64 = false;
                            has_default_dl_page = false;
                            best_medal = None;
                            capture_medal_text = false;
                            if let Some(appid) = get_attr_string(&e, b"appid") {
                                cur_app.is_unknown_app = appid == "com.codeweavers.unknown";
                                cur_app.appid = appid;
                            }
                            section = Section::App;
                        }
                    }
                    Section::App => match tag {
                        b"cxversion" => {
                            text_target = TextTarget::CxVersion;
                            text_buf.clear();
                        }
                        b"name" => {
                            let lang = get_lang_pref(&e);
                            text_target = TextTarget::Name { lang };
                            text_buf.clear();
                        }
                        b"appprofile" => section = Section::AppProfile,
                        b"installprofile" => {
                            cur_ip = InstallProfile::default();
                            ip_has_default_notes = false;
                            ip_has_default_post_url = false;
                            ip_skip_useif = false;
                            section = Section::InstallProfile;
                        }
                        b"cdprofile" => section = Section::CdProfile,
                        b"contributor" => skip_depth = 1,
                        _ => {}
                    },
                    Section::AppProfile => match tag {
                        b"medal" => {
                            if let Some(cand) = parse_medal_attrs(&e, best_medal.as_ref()) {
                                let needs_text = cand.rating.is_none();
                                best_medal = Some(cand);
                                if needs_text {
                                    capture_medal_text = true;
                                    text_target = TextTarget::MedalText;
                                    text_buf.clear();
                                } else {
                                    capture_medal_text = false;
                                }
                            } else {
                                capture_medal_text = false;
                            }
                        }
                        b"description" => {
                            let lang = get_lang_pref(&e);
                            if lang == LangPref::Default
                                || (lang == LangPref::English && !has_default_desc)
                            {
                                text_target = TextTarget::Description { lang };
                                text_buf.clear();
                            }
                        }
                        b"category" => {
                            text_target = TextTarget::Category;
                            text_buf.clear();
                        }
                        b"flag" => {
                            text_target = TextTarget::Flag;
                            text_buf.clear();
                        }
                        b"bottletemplate" => {
                            text_target = TextTarget::BottleTemplate;
                            text_buf.clear();
                        }
                        b"steamid" => {
                            text_target = TextTarget::SteamId;
                            text_buf.clear();
                        }
                        b"downloadurl" => {
                            let lang = get_lang_pref(&e);
                            if lang == LangPref::Default
                                || (lang == LangPref::English && !has_default_dl_url)
                            {
                                text_target = TextTarget::DownloadUrl { lang };
                                text_buf.clear();
                            }
                        }
                        b"downloadurl64" => {
                            let lang = get_lang_pref(&e);
                            if lang == LangPref::Default
                                || (lang == LangPref::English && !has_default_dl_url64)
                            {
                                text_target = TextTarget::DownloadUrl64 { lang };
                                text_buf.clear();
                            }
                        }
                        b"downloadpageurl" => {
                            let lang = get_lang_pref(&e);
                            if lang == LangPref::Default
                                || (lang == LangPref::English && !has_default_dl_page)
                            {
                                text_target = TextTarget::DownloadPageUrl { lang };
                                text_buf.clear();
                            }
                        }
                        b"downloadglob" => {
                            text_target = TextTarget::DownloadGlob;
                            text_buf.clear();
                        }
                        b"installedkeypattern" => {
                            text_target = TextTarget::InstalledKeyPattern;
                            text_buf.clear();
                        }
                        b"installeddisplaypattern" => {
                            text_target = TextTarget::InstalledDisplayPattern;
                            text_buf.clear();
                        }
                        b"installedfileglob" => {
                            text_target = TextTarget::InstalledFileGlob;
                            text_buf.clear();
                        }
                        b"installedregistryglob" => {
                            inst_reg_key.clear();
                            inst_reg_val.clear();
                            inst_reg_data.clear();
                            section = Section::InstalledRegistryGlob;
                            text_target = TextTarget::InstalledRegDirect;
                            text_buf.clear();
                        }
                        b"comment" | b"extrafor" | b"appbottlegroup" | b"installerid" => {
                            skip_depth = 1;
                        }
                        _ => {}
                    },
                    Section::InstalledRegistryGlob => match tag {
                        b"key" => {
                            text_target = TextTarget::InstalledRegKey;
                            text_buf.clear();
                        }
                        b"value" => {
                            text_target = TextTarget::InstalledRegValue;
                            text_buf.clear();
                        }
                        b"data" => {
                            text_target = TextTarget::InstalledRegData;
                            text_buf.clear();
                        }
                        _ => {
                            skip_depth = 1;
                        }
                    },
                    Section::CdProfile => {
                        if tag == b"cdglob" {
                            cur_cd_pattern = CdPattern::default();
                            section = Section::CdGlob;
                        } else if tag == b"comment" {
                            skip_depth = 1;
                        }
                    }
                    Section::CdGlob => {
                        if tag == b"glob" {
                            text_target = TextTarget::CdGlob;
                            text_buf.clear();
                        } else if tag == b"pattern" {
                            text_target = TextTarget::CdGlobPattern;
                            text_buf.clear();
                        }
                    }
                    Section::InstallProfile => match tag {
                        b"useif" => section = Section::UseIf { not_depth: 0 },
                        b"predependency" => {
                            text_target = TextTarget::PreDependency;
                            text_buf.clear();
                        }
                        b"postdependency" => {
                            text_target = TextTarget::PostDependency;
                            text_buf.clear();
                        }
                        b"installerglob" => {
                            text_target = TextTarget::InstallerGlob;
                            text_buf.clear();
                        }
                        b"localinstallerglob" => {
                            text_target = TextTarget::LocalInstallerGlob;
                            text_buf.clear();
                        }
                        b"installertreatas" => {
                            text_target = TextTarget::InstallerTreatAs;
                            text_buf.clear();
                        }
                        b"installeroption" => {
                            text_target = TextTarget::InstallerOption;
                            text_buf.clear();
                        }
                        b"installersilentoption" => {
                            text_target = TextTarget::InstallerSilentOption;
                            text_buf.clear();
                        }
                        b"selfextractthreshold" => {
                            text_target = TextTarget::SelfExtractThreshold;
                            text_buf.clear();
                        }
                        b"selfextractoption" => {
                            text_target = TextTarget::SelfExtractOption;
                            text_buf.clear();
                        }
                        b"selfextractsilentoption" => {
                            text_target = TextTarget::SelfExtractSilentOption;
                            text_buf.clear();
                        }
                        b"filestocopy" => {
                            file_copy = FileCopySpec::default();
                            section = Section::FilesToCopy;
                        }
                        b"installerwinver" => {
                            text_target = TextTarget::InstallerWinver;
                            text_buf.clear();
                        }
                        b"installerdlloverrides" => {
                            text_target = TextTarget::DllOverrides;
                            text_buf.clear();
                        }
                        b"installerenvironment" => {
                            env_name.clear();
                            env_val.clear();
                            section = Section::Env { is_pre: false };
                        }
                        b"preinstallenvironment" => {
                            env_name.clear();
                            env_val.clear();
                            section = Section::Env { is_pre: true };
                        }
                        b"preinstallregistry" => {
                            reg_key.clear();
                            section = Section::Registry { is_post: false };
                        }
                        b"postinstallregistry" => {
                            reg_key.clear();
                            section = Section::Registry { is_post: true };
                        }
                        b"prermfakedll" => {
                            text_target = TextTarget::PreRmFakeDll;
                            text_buf.clear();
                        }
                        b"postregisterdll" => {
                            text_target = TextTarget::PostRegisterDll;
                            text_buf.clear();
                        }
                        b"lnkfile" => {
                            lnk = LnkSpec::default();
                            section = Section::LnkFile;
                        }
                        b"postinstallreboot" => {
                            text_target = TextTarget::PostInstallReboot;
                            text_buf.clear();
                        }
                        b"installnotes" => {
                            let lang = get_lang_pref(&e);
                            if lang == LangPref::Default
                                || (lang == LangPref::English && !ip_has_default_notes)
                            {
                                text_target = TextTarget::InstallNotes { lang };
                                text_buf.clear();
                            }
                        }
                        b"postinstallurl" => {
                            let lang = get_lang_pref(&e);
                            if lang == LangPref::Default
                                || (lang == LangPref::English && !ip_has_default_post_url)
                            {
                                text_target = TextTarget::PostInstallUrl { lang };
                                text_buf.clear();
                            }
                        }
                        b"comment" | b"cxdiagcheck" => {
                            skip_depth = 1;
                        }
                        _ => {}
                    },
                    Section::UseIf { not_depth } => match tag {
                        b"not" => {
                            section = Section::UseIf {
                                not_depth: not_depth.saturating_add(1),
                            };
                        }
                        b"equal" => {
                            let attr_kind = get_useif_attr(&e);
                            text_target = TextTarget::UseIfEqual { attr_kind };
                            text_buf.clear();
                        }
                        _ => {}
                    },
                    Section::Env { .. } => match tag {
                        b"name" => {
                            text_target = TextTarget::EnvName;
                            text_buf.clear();
                        }
                        b"value" => {
                            text_target = TextTarget::EnvValue;
                            text_buf.clear();
                        }
                        _ => {}
                    },
                    Section::Registry { is_post } => match tag {
                        b"key" => {
                            text_target = TextTarget::RegKey;
                            text_buf.clear();
                        }
                        b"value" => {
                            reg_val_name.clear();
                            reg_val_data.clear();
                            reg_val_type_attr = get_attr_string(&e, b"type");
                            section = Section::RegistryValue { is_post };
                        }
                        _ => {}
                    },
                    Section::RegistryValue { .. } => match tag {
                        b"name" => {
                            text_target = TextTarget::RegValueName;
                            text_buf.clear();
                        }
                        b"data" => {
                            if reg_val_type_attr.is_none() {
                                reg_val_type_attr = get_attr_string(&e, b"type");
                            }
                            text_target = TextTarget::RegValueData;
                            text_buf.clear();
                        }
                        _ => {}
                    },
                    Section::LnkFile => match tag {
                        b"shortcut" => {
                            text_target = TextTarget::LnkShortcut;
                            text_buf.clear();
                        }
                        b"target" => {
                            text_target = TextTarget::LnkTarget;
                            text_buf.clear();
                        }
                        b"workdir" => {
                            text_target = TextTarget::LnkWorkdir;
                            text_buf.clear();
                        }
                        b"args" | b"arguments" => {
                            text_target = TextTarget::LnkArgs;
                            text_buf.clear();
                        }
                        _ => {}
                    },
                    Section::FilesToCopy => match tag {
                        b"glob" => {
                            text_target = TextTarget::FileCopyGlob;
                            text_buf.clear();
                        }
                        b"dst" => {
                            text_target = TextTarget::FileCopyDst;
                            text_buf.clear();
                        }
                        _ => {}
                    },
                }
            }
            Ok(Event::Empty(e)) => {
                if skip_depth > 0 {
                    continue;
                }
                let name = e.name();
                let tag = name.as_ref();
                match section {
                    Section::Root if tag == b"autorun" => {
                        if let Some(appid) = get_attr_string(&e, b"appid") {
                            db.autorun_appid = Some(appid);
                        }
                    }
                    Section::HighlightedApps if tag == b"highlightedapp" => {
                        record_highlighted_app(&e, &mut db.highlighted_mac_appids);
                    }
                    Section::RevokeList if tag == b"revokeapp" => {
                        record_revoke_app(&e, &mut db.revoked_ranges);
                    }
                    Section::AppProfile if tag == b"medal" => {
                        if let Some(cand) = parse_medal_attrs(&e, best_medal.as_ref()) {
                            best_medal = Some(cand);
                        }
                    }
                    Section::Registry { is_post } if tag == b"value" => {
                        if !reg_key.is_empty() {
                            let entry = RegistryEntry {
                                key: reg_key.clone(),
                                value_name: String::new(),
                                value_type: "REG_SZ".to_string(),
                                data: String::new(),
                            };
                            if is_post {
                                cur_ip.post_install_registry.push(entry);
                            } else {
                                cur_ip.pre_install_registry.push(entry);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(e)) => {
                if skip_depth > 0 || text_target == TextTarget::None {
                    continue;
                }
                if let Ok(unescaped) = e.unescape() {
                    text_buf.push_str(&unescaped);
                }
            }
            Ok(Event::CData(e)) => {
                if skip_depth > 0 || text_target == TextTarget::None {
                    continue;
                }
                if let Ok(s) = std::str::from_utf8(e.as_ref()) {
                    text_buf.push_str(s);
                }
            }
            Ok(Event::End(e)) => {
                if skip_depth > 0 {
                    skip_depth -= 1;
                    continue;
                }
                let name = e.name();
                let tag = name.as_ref();

                // Flush captured text if this closing tag matches our active target.
                if text_target != TextTarget::None {
                    let target = std::mem::replace(&mut text_target, TextTarget::None);
                    match target {
                        TextTarget::None => {}
                        TextTarget::Autorun => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                db.autorun_appid = Some(trimmed.to_string());
                            }
                        }
                        TextTarget::CxVersion => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_cx_versions.push(parse_version_tuple(trimmed));
                            }
                        }
                        TextTarget::Name { lang } => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                match lang {
                                    LangPref::Default => {
                                        cur_app.name = trimmed.to_string();
                                        has_default_name = true;
                                    }
                                    LangPref::English => {
                                        if !has_default_name && cur_app.name.is_empty() {
                                            cur_app.name = trimmed.to_string();
                                        }
                                        push_localized_name(
                                            &cur_app.name,
                                            &mut cur_app.localized_names,
                                            trimmed,
                                        );
                                    }
                                    LangPref::Other => {
                                        push_localized_name(
                                            &cur_app.name,
                                            &mut cur_app.localized_names,
                                            trimmed,
                                        );
                                    }
                                }
                            }
                        }
                        TextTarget::Description { lang } => {
                            let cleaned = clean_html_text(&text_buf);
                            if !cleaned.is_empty() {
                                match lang {
                                    LangPref::Default => {
                                        cur_app.description = cleaned;
                                        has_default_desc = true;
                                    }
                                    LangPref::English if !has_default_desc => {
                                        cur_app.description = cleaned;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        TextTarget::Category => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty()
                                && !cur_app.categories.iter().any(|c| c == trimmed)
                            {
                                cur_app.categories.push(trimmed.to_string());
                            }
                        }
                        TextTarget::Flag => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() && !cur_app.flags.iter().any(|f| f == trimmed) {
                                cur_app.flags.push(trimmed.to_string());
                            }
                        }
                        TextTarget::BottleTemplate => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty()
                                && !cur_app.bottle_templates.iter().any(|b| b == trimmed)
                            {
                                cur_app.bottle_templates.push(trimmed.to_string());
                            }
                        }
                        TextTarget::SteamId => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_app.steam_id = Some(trimmed.to_string());
                            }
                        }
                        TextTarget::DownloadUrl { lang } => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                match lang {
                                    LangPref::Default => {
                                        cur_app.download_url = Some(trimmed.to_string());
                                        has_default_dl_url = true;
                                    }
                                    LangPref::English if !has_default_dl_url => {
                                        cur_app.download_url = Some(trimmed.to_string());
                                    }
                                    _ => {}
                                }
                            }
                        }
                        TextTarget::DownloadUrl64 { lang } => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                match lang {
                                    LangPref::Default => {
                                        cur_app.download_url64 = Some(trimmed.to_string());
                                        has_default_dl_url64 = true;
                                    }
                                    LangPref::English if !has_default_dl_url64 => {
                                        cur_app.download_url64 = Some(trimmed.to_string());
                                    }
                                    _ => {}
                                }
                            }
                        }
                        TextTarget::DownloadPageUrl { lang } => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                match lang {
                                    LangPref::Default => {
                                        cur_app.download_page_url = Some(trimmed.to_string());
                                        has_default_dl_page = true;
                                    }
                                    LangPref::English if !has_default_dl_page => {
                                        cur_app.download_page_url = Some(trimmed.to_string());
                                    }
                                    _ => {}
                                }
                            }
                        }
                        TextTarget::DownloadGlob => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_app.download_globs.push(trimmed.to_string());
                            }
                        }
                        TextTarget::InstalledKeyPattern => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty()
                                && !cur_app
                                    .installed_key_patterns
                                    .iter()
                                    .any(|p| p == trimmed)
                            {
                                cur_app.installed_key_patterns.push(trimmed.to_string());
                            }
                        }
                        TextTarget::InstalledDisplayPattern => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty()
                                && !cur_app
                                    .installed_display_patterns
                                    .iter()
                                    .any(|p| p == trimmed)
                            {
                                cur_app.installed_display_patterns.push(trimmed.to_string());
                            }
                        }
                        TextTarget::InstalledFileGlob => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty()
                                && !cur_app.installed_file_globs.iter().any(|g| g == trimmed)
                            {
                                cur_app.installed_file_globs.push(trimmed.to_string());
                            }
                        }
                        TextTarget::InstalledRegDirect => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() && inst_reg_key.is_empty() {
                                inst_reg_key = trimmed.to_string();
                            }
                        }
                        TextTarget::InstalledRegKey => {
                            inst_reg_key = text_buf.trim().to_string();
                        }
                        TextTarget::InstalledRegValue => {
                            inst_reg_val = text_buf.trim().to_string();
                        }
                        TextTarget::InstalledRegData => {
                            inst_reg_data = text_buf.trim().to_string();
                        }
                        TextTarget::MedalText => {
                            if capture_medal_text {
                                if let Some(ref mut m) = best_medal {
                                    m.fallback_text_rating =
                                        medal_text_to_rating(text_buf.trim());
                                }
                                capture_medal_text = false;
                            }
                        }
                        TextTarget::CdGlob => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_app.cd_globs.push(trimmed.to_string());
                                cur_cd_pattern.glob = trimmed.to_string();
                            }
                        }
                        TextTarget::CdGlobPattern => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_cd_pattern.patterns.push(trimmed.to_string());
                            }
                        }
                        TextTarget::PreDependency => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.pre_dependencies.push(trimmed.to_string());
                            }
                        }
                        TextTarget::PostDependency => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.post_dependencies.push(trimmed.to_string());
                            }
                        }
                        TextTarget::InstallerGlob => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.installer_globs.push(trimmed.to_string());
                            }
                        }
                        TextTarget::LocalInstallerGlob => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.local_installer_globs.push(trimmed.to_string());
                            }
                        }
                        TextTarget::InstallerTreatAs => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.installer_treat_as = Some(trimmed.to_string());
                            }
                        }
                        TextTarget::InstallerOption => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.installer_options.push(trimmed.to_string());
                            }
                        }
                        TextTarget::InstallerSilentOption => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.installer_silent_options.push(trimmed.to_string());
                            }
                        }
                        TextTarget::SelfExtractThreshold => {
                            if let Ok(val) = text_buf.trim().parse::<u64>() {
                                cur_ip.self_extract_threshold = Some(val);
                            }
                        }
                        TextTarget::SelfExtractOption => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.self_extract_options.push(trimmed.to_string());
                            }
                        }
                        TextTarget::SelfExtractSilentOption => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.self_extract_silent_options.push(trimmed.to_string());
                            }
                        }
                        TextTarget::FileCopyGlob => {
                            file_copy.glob = text_buf.trim().to_string();
                        }
                        TextTarget::FileCopyDst => {
                            file_copy.dst = text_buf.trim().to_string();
                        }
                        TextTarget::InstallerWinver => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.installer_winver = Some(trimmed.to_string());
                            }
                        }
                        TextTarget::DllOverrides => {
                            parse_dll_overrides(&text_buf, &mut cur_ip.dll_overrides);
                        }
                        TextTarget::EnvName => {
                            env_name = text_buf.trim().to_string();
                        }
                        TextTarget::EnvValue => {
                            env_val = text_buf.trim().to_string();
                        }
                        TextTarget::RegKey => {
                            reg_key = text_buf.trim().to_string();
                        }
                        TextTarget::RegValueName => {
                            reg_val_name = text_buf.trim().to_string();
                        }
                        TextTarget::RegValueData => {
                            reg_val_data = text_buf.trim().to_string();
                        }
                        TextTarget::PreRmFakeDll => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.pre_rm_fake_dlls.push(trimmed.to_string());
                            }
                        }
                        TextTarget::PostRegisterDll => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                cur_ip.post_register_dlls.push(trimmed.to_string());
                            }
                        }
                        TextTarget::LnkShortcut => {
                            lnk.shortcut = text_buf.trim().to_string();
                        }
                        TextTarget::LnkTarget => {
                            lnk.target = text_buf.trim().to_string();
                        }
                        TextTarget::LnkWorkdir => {
                            lnk.workdir = text_buf.trim().to_string();
                        }
                        TextTarget::LnkArgs => {
                            lnk.args = text_buf.trim().to_string();
                        }
                        TextTarget::PostInstallReboot => {
                            let v = text_buf.trim();
                            if v.eq_ignore_ascii_case("true")
                                || v == "1"
                                || v.eq_ignore_ascii_case("yes")
                            {
                                cur_ip.post_install_reboot = true;
                            }
                        }
                        TextTarget::InstallNotes { lang } => {
                            let cleaned = clean_html_text(&text_buf);
                            if !cleaned.is_empty() {
                                match lang {
                                    LangPref::Default => {
                                        cur_ip.install_notes = cleaned;
                                        ip_has_default_notes = true;
                                    }
                                    LangPref::English if !ip_has_default_notes => {
                                        cur_ip.install_notes = cleaned;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        TextTarget::PostInstallUrl { lang } => {
                            let trimmed = text_buf.trim();
                            if !trimmed.is_empty() {
                                match lang {
                                    LangPref::Default => {
                                        cur_ip.post_install_url = Some(trimmed.to_string());
                                        ip_has_default_post_url = true;
                                    }
                                    LangPref::English if !ip_has_default_post_url => {
                                        cur_ip.post_install_url = Some(trimmed.to_string());
                                    }
                                    _ => {}
                                }
                            }
                        }
                        TextTarget::UseIfEqual { attr_kind } => {
                            let negated = matches!(section, Section::UseIf { not_depth } if not_depth % 2 == 1);
                            let val = text_buf.trim();
                            match attr_kind {
                                UseIfAttr::Locale => {
                                    let is_en = val.eq_ignore_ascii_case("en")
                                        || val
                                            .get(..3)
                                            .is_some_and(|p| p.eq_ignore_ascii_case("en_") || p.eq_ignore_ascii_case("en-"));
                                    if (!negated && !is_en) || (negated && is_en) {
                                        ip_skip_useif = true;
                                    }
                                }
                                UseIfAttr::Platform => {
                                    let is_mac = val.eq_ignore_ascii_case("mac")
                                        || val.eq_ignore_ascii_case("darwin");
                                    if (!negated && !is_mac) || (negated && is_mac) {
                                        ip_skip_useif = true;
                                    }
                                }
                                UseIfAttr::BottleTemplate => {
                                    let is_legacy = val.eq_ignore_ascii_case("win98")
                                        || val.eq_ignore_ascii_case("win2000");
                                    if !negated && is_legacy {
                                        ip_skip_useif = true;
                                    }
                                }
                                UseIfAttr::Other => {}
                            }
                        }
                    }
                    text_buf.clear();
                }

                // Transition sections on closing tags.
                match section {
                    Section::HighlightedApps if tag == b"highlightedapps" => {
                        section = Section::Root;
                    }
                    Section::RevokeList if tag == b"revokelist" => {
                        section = Section::Root;
                    }
                    Section::Autorun if tag == b"autorun" => {
                        section = Section::Root;
                    }
                    Section::Applications if tag == b"applications" => {
                        section = Section::Root;
                    }
                    Section::App if tag == b"app" => {
                        if let Some(m) = best_medal.take() {
                            cur_app.medal = Some(m.into_medal());
                        }
                        if !cur_app.appid.is_empty() {
                            if let Some(eff_ver) =
                                effective_cx_version(&cur_cx_versions, max_cx_version)
                            {
                                let finished = std::mem::take(&mut cur_app);
                                match app_index.get(&finished.appid).copied() {
                                    Some((idx, prev_ver)) => {
                                        if eff_ver >= prev_ver {
                                            db.apps[idx] = finished;
                                            app_index.insert(
                                                db.apps[idx].appid.clone(),
                                                (idx, eff_ver),
                                            );
                                        }
                                    }
                                    None => {
                                        let idx = db.apps.len();
                                        let key = finished.appid.clone();
                                        db.apps.push(finished);
                                        app_index.insert(key, (idx, eff_ver));
                                    }
                                }
                            }
                        }
                        section = Section::Applications;
                    }
                    Section::AppProfile if tag == b"appprofile" => {
                        section = Section::App;
                    }
                    Section::InstalledRegistryGlob if tag == b"installedregistryglob" => {
                        let key = inst_reg_key.trim();
                        if !key.is_empty() {
                            let val = inst_reg_val.trim();
                            let data = inst_reg_data.trim();
                            let formatted = if val.is_empty() && data.is_empty() {
                                key.to_string()
                            } else if data.is_empty() {
                                format!("{}|{}", key, val)
                            } else {
                                format!("{}|{}={}", key, val, data)
                            };
                            if !cur_app
                                .installed_registry_globs
                                .iter()
                                .any(|existing| existing == &formatted)
                            {
                                cur_app.installed_registry_globs.push(formatted);
                            }
                        }
                        inst_reg_key.clear();
                        inst_reg_val.clear();
                        inst_reg_data.clear();
                        section = Section::AppProfile;
                    }
                    Section::CdProfile if tag == b"cdprofile" => {
                        section = Section::App;
                    }
                    Section::CdGlob if tag == b"cdglob" => {
                        if !cur_cd_pattern.glob.is_empty() {
                            cur_app.cd_patterns.push(std::mem::take(&mut cur_cd_pattern));
                        }
                        section = Section::CdProfile;
                    }
                    Section::InstallProfile if tag == b"installprofile" => {
                        if !ip_skip_useif {
                            cur_app.install_profile.merge_from(std::mem::take(&mut cur_ip));
                        }
                        section = Section::App;
                    }
                    Section::UseIf { not_depth } => {
                        if tag == b"useif" {
                            section = Section::InstallProfile;
                        } else if tag == b"not" {
                            section = Section::UseIf {
                                not_depth: not_depth.saturating_sub(1),
                            };
                        }
                    }
                    Section::Env { is_pre }
                        if (is_pre && tag == b"preinstallenvironment")
                            || (!is_pre && tag == b"installerenvironment") =>
                    {
                        if !env_name.is_empty() {
                            let pair = (std::mem::take(&mut env_name), std::mem::take(&mut env_val));
                            if is_pre {
                                cur_ip.pre_install_env.push(pair);
                            } else {
                                cur_ip.installer_env.push(pair);
                            }
                        }
                        section = Section::InstallProfile;
                    }
                    Section::RegistryValue { is_post } if tag == b"value" => {
                        if !reg_key.is_empty() {
                            let (value_type, data) = parse_registry_data(
                                &reg_val_data,
                                reg_val_type_attr.as_deref(),
                            );
                            let entry = RegistryEntry {
                                key: reg_key.clone(),
                                value_name: std::mem::take(&mut reg_val_name),
                                value_type,
                                data,
                            };
                            if is_post {
                                cur_ip.post_install_registry.push(entry);
                            } else {
                                cur_ip.pre_install_registry.push(entry);
                            }
                        }
                        reg_val_data.clear();
                        reg_val_type_attr = None;
                        section = Section::Registry { is_post };
                    }
                    Section::Registry { is_post }
                        if (is_post && tag == b"postinstallregistry")
                            || (!is_post && tag == b"preinstallregistry") =>
                    {
                        section = Section::InstallProfile;
                    }
                    Section::LnkFile if tag == b"lnkfile" => {
                        if !lnk.shortcut.is_empty() || !lnk.target.is_empty() {
                            cur_ip.lnk_files.push(std::mem::take(&mut lnk));
                        }
                        section = Section::InstallProfile;
                    }
                    Section::FilesToCopy if tag == b"filestocopy" => {
                        if !file_copy.glob.is_empty() && !file_copy.dst.is_empty() {
                            cur_ip.files_to_copy.push(std::mem::take(&mut file_copy));
                        }
                        section = Section::InstallProfile;
                    }
                    _ => {}
                }
            }
            Err(err) => {
                return Err(anyhow::anyhow!(
                    "XML parse error at byte {}: {}",
                    reader.error_position(),
                    err
                ));
            }
            _ => {}
        }
    }

    Ok(db)
}

/// Returns the highest applicable `<cxversion>` `<= max_cx_version`, or `None` if all versions exceed it.
/// An entry with no `<cxversion>` tags defaults to `(0, 0, 0)` (always applicable).
fn effective_cx_version(
    versions: &[(u32, u32, u32)],
    max_cx_version: (u32, u32, u32),
) -> Option<(u32, u32, u32)> {
    if versions.is_empty() {
        return Some((0, 0, 0));
    }
    versions
        .iter()
        .copied()
        .filter(|&v| v <= max_cx_version)
        .max()
}

fn record_revoke_app(e: &BytesStart<'_>, out: &mut Vec<(String, String)>) {
    let mut appid: Option<String> = None;
    let mut first = String::new();
    let mut last = String::new();
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            b"appid" => {
                if let Ok(v) = attr.unescape_value() {
                    appid = Some(v.into_owned());
                }
            }
            b"first" => {
                if let Ok(v) = attr.unescape_value() {
                    first = v.into_owned();
                }
            }
            b"last" => {
                if let Ok(v) = attr.unescape_value() {
                    last = v.into_owned();
                }
            }
            _ => {}
        }
    }
    if let Some(id) = appid {
        if !id.is_empty() {
            let range = if first.is_empty() && last.is_empty() {
                String::new()
            } else {
                format!("{}..{}", first, last)
            };
            let entry = (id, range);
            if !out.contains(&entry) {
                out.push(entry);
            }
        }
    }
}

fn record_highlighted_app(e: &BytesStart<'_>, out: &mut Vec<String>) {
    let mut appid: Option<String> = None;
    let mut is_mac = false;
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            b"appid" => {
                if let Ok(v) = attr.unescape_value() {
                    appid = Some(v.into_owned());
                }
            }
            b"platform" => {
                if attr.value.as_ref().eq_ignore_ascii_case(b"mac") {
                    is_mac = true;
                }
            }
            _ => {}
        }
    }
    if is_mac {
        if let Some(id) = appid {
            if !id.is_empty() && !out.iter().any(|existing| existing == &id) {
                out.push(id);
            }
        }
    }
}

fn parse_medal_attrs(e: &BytesStart<'_>, prev: Option<&PendingMedal>) -> Option<PendingMedal> {
    let prev_is_mac = prev.is_some_and(|p| p.is_mac);
    let mut is_mac = false;
    let mut platform = InlineBytes::<16>::empty();
    let mut rating: Option<u8> = None;
    let mut version = InlineBytes::<24>::empty();
    let mut version_tuple = (0u32, 0u32, 0u32);
    let mut num_ratings: u32 = 0;
    let mut last_tested = InlineBytes::<32>::empty();

    for attr in e.attributes().flatten() {
        let raw_val = attr.value.as_ref();
        match attr.key.as_ref() {
            b"platform" => {
                is_mac = raw_val.eq_ignore_ascii_case(b"mac");
                if prev_is_mac && !is_mac {
                    return None;
                }
                platform = InlineBytes::from_slice(raw_val);
            }
            b"rating" => {
                if !raw_val.is_empty() && raw_val.iter().all(|b| b.is_ascii_digit()) {
                    rating = Some(parse_u32_bytes(raw_val).min(u8::MAX as u32) as u8);
                }
            }
            b"version" => {
                version_tuple = parse_version_bytes(raw_val);
                if let Some(p) = prev {
                    if p.is_mac == is_mac && version_tuple < p.version_tuple {
                        return None;
                    }
                }
                version = InlineBytes::from_slice(raw_val);
            }
            b"num" => {
                num_ratings = parse_u32_bytes(raw_val);
            }
            b"last" => {
                last_tested = InlineBytes::from_slice(raw_val);
            }
            _ => {}
        }
    }

    let cand = PendingMedal {
        is_mac,
        platform,
        rating,
        version,
        version_tuple,
        num_ratings,
        last_tested,
        fallback_text_rating: 0,
    };

    if let Some(p) = prev {
        if !cand.beats(p) {
            return None;
        }
    }
    Some(cand)
}

fn medal_text_to_rating(text: &str) -> u8 {
    match text.to_ascii_lowercase().as_str() {
        "gold" | "ungold" => 5,
        "silver" | "unsilver" => 4,
        "bronze" | "unbronze" => 3,
        "knownnottowork" => 1,
        _ => 0,
    }
}

fn get_attr_string(e: &BytesStart<'_>, key: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            if let Ok(v) = attr.unescape_value() {
                return Some(v.into_owned());
            }
        }
    }
    None
}

fn get_lang_pref(e: &BytesStart<'_>) -> LangPref {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == b"lang" {
            let v = attr.value.as_ref();
            if v.eq_ignore_ascii_case(b"en")
                || (v.len() >= 3
                    && v[..2].eq_ignore_ascii_case(b"en")
                    && (v[2] == b'-' || v[2] == b'_'))
            {
                return LangPref::English;
            }
            return LangPref::Other;
        }
    }
    LangPref::Default
}

fn get_useif_attr(e: &BytesStart<'_>) -> UseIfAttr {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == b"name" {
            let v = attr.value.as_ref();
            if v.eq_ignore_ascii_case(b"locale") {
                return UseIfAttr::Locale;
            } else if v.eq_ignore_ascii_case(b"platform") {
                return UseIfAttr::Platform;
            } else if v.eq_ignore_ascii_case(b"bottletemplate") {
                return UseIfAttr::BottleTemplate;
            }
        }
    }
    UseIfAttr::Other
}

fn push_localized_name(primary: &str, localized: &mut Vec<String>, candidate: &str) {
    if candidate.is_empty() || candidate == primary {
        return;
    }
    if !localized.iter().any(|existing| existing == candidate) {
        localized.push(candidate.to_string());
    }
}

fn parse_dll_overrides(raw: &str, out: &mut Vec<(String, String)>) {
    for part in raw.split(';') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((dll, mode)) = trimmed.split_once('=') {
            let dll = dll.trim();
            let mode = mode.trim();
            if !dll.is_empty() {
                let pair = (dll.to_string(), mode.to_string());
                if !out.contains(&pair) {
                    out.push(pair);
                }
            }
        }
    }
}

fn parse_registry_data(raw: &str, type_attr: Option<&str>) -> (String, String) {
    if let Some(explicit) = type_attr {
        if !explicit.trim().is_empty() {
            return (explicit.trim().to_string(), raw.to_string());
        }
    }
    if let Some(rest) = raw.strip_prefix("dword:") {
        return ("REG_DWORD".to_string(), rest.to_string());
    }
    if let Some(rest) = raw.strip_prefix("hex:") {
        return ("REG_BINARY".to_string(), rest.to_string());
    }
    if let Some(rest) = raw
        .strip_prefix("hex(2):")
        .or_else(|| raw.strip_prefix("str(2):"))
    {
        return ("REG_EXPAND_SZ".to_string(), rest.to_string());
    }
    if let Some(rest) = raw
        .strip_prefix("hex(7):")
        .or_else(|| raw.strip_prefix("str(7):"))
    {
        return ("REG_MULTI_SZ".to_string(), rest.to_string());
    }
    if let Some(rest) = raw
        .strip_prefix("str:")
        .or_else(|| raw.strip_prefix("string:"))
    {
        return ("REG_SZ".to_string(), rest.to_string());
    }
    ("REG_SZ".to_string(), raw.to_string())
}

/// Strips simple HTML formatting tags commonly embedded inside CrossTie `<description>` and `<installnotes>`.
fn clean_html_text(raw: &str) -> String {
    if !raw.contains('<') {
        return raw.trim().replace('\u{00a0}', " ");
    }

    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(rel_end) = raw[i..].find('>') {
                let tag_inner = raw[i + 1..i + rel_end].trim();
                let tag_name = tag_inner
                    .trim_start_matches('/')
                    .split(|c: char| c.is_ascii_whitespace() || c == '/')
                    .next()
                    .unwrap_or("");
                if is_html_tag(tag_name) {
                    if tag_name.eq_ignore_ascii_case("br")
                        || tag_name.eq_ignore_ascii_case("p")
                        || tag_name.eq_ignore_ascii_case("li")
                    {
                        if !out.ends_with('\n') && !out.is_empty() {
                            out.push('\n');
                        }
                    }
                    i += rel_end + 1;
                    continue;
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        if ch == '\u{00a0}' {
            out.push(' ');
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }

    // Collapse runs of >2 newlines and trim outer whitespace.
    let mut normalized = String::with_capacity(out.len());
    let mut nl_run = 0usize;
    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !normalized.is_empty() && nl_run == 0 {
                normalized.push('\n');
                nl_run += 1;
            }
        } else {
            if !normalized.is_empty() && !normalized.ends_with('\n') {
                normalized.push('\n');
            }
            normalized.push_str(trimmed);
            nl_run = 0;
        }
    }
    normalized.trim().to_string()
}

fn is_html_tag(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "p" | "br"
            | "a"
            | "b"
            | "i"
            | "u"
            | "em"
            | "strong"
            | "ul"
            | "ol"
            | "li"
            | "div"
            | "span"
            | "code"
            | "pre"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
    )
}

fn extend_unique(dst: &mut Vec<String>, src: Vec<String>) {
    for item in src {
        if !dst.contains(&item) {
            dst.push(item);
        }
    }
}
