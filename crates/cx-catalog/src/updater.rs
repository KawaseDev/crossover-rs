use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use cx_core::{EnginePaths, UserPaths};
use flate2::read::GzDecoder;
use quick_xml::events::Event;
use quick_xml::Reader;

/// Default URL for downloading updated CrossTie profile databases (`crossover.tie.gz`).
pub const DEFAULT_CROSSTIES_URL: &str =
    "http://ftp.codeweavers.com/pub/crossover/tie/crossover.tie.gz";

/// CodeWeavers REST endpoint for downloading the signed compatibility database.
pub const COMPATDB_URL: &str = "https://www.codeweavers.com/bin/rest/compatdb";

/// CodeWeavers REST endpoint for exchanging credentials (with MD5 password) for an API token.
pub const CREATE_TOKEN_URL: &str = "https://www.codeweavers.com/bin/rest/create_token";

/// CodeWeavers REST base URL for submitting application compatibility ratings.
pub const RATING_RANK_BASE_URL: &str = "https://www.codeweavers.com/bin/rest/rank/";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Trust classification for a `.tie` or `.c4p` CrossTie file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrossTieTrust {
    /// File resides inside CrossOver's built-in `$CX_ROOT` installation tree.
    TrustedBuiltin,
    /// File has a valid RSA signature verified against `$CX_ROOT/share/crossover/data/tie.pub`.
    TrustedSigned,
    /// File is syntactically valid XML, but lacks a valid CodeWeavers signature.
    Untrusted,
    /// File could not be read, decompressed, or parsed as valid `<c4p>` XML.
    Invalid(String),
}

struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn create(prefix: &str, suffix: &str, bytes: &[u8]) -> Result<Self> {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("cx-{}-{}-{}{}", prefix, pid, seq, suffix));
        fs::write(&path, bytes)
            .with_context(|| format!("failed to write temp file {}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Splits an embedded trailing signature comment from a CrossTie `.tie` / `.c4p` or compatdb payload.
///
/// Exact port of CrossOver 26.3's `fileupdate.save_data_and_sig`:
/// - Detects `<!-- SHA2-256 Signature` (`"sha256"`) or `<!-- Signature` (`"sha1"`).
/// - Preserves every byte preceding the signature marker in the returned data buffer.
/// - Extracts and decodes hex (or base64 fallback) signature bytes until the closing `-->`.
pub fn split_tie_signature(raw: &[u8]) -> (Vec<u8>, Option<(&'static str, Vec<u8>)>) {
    const SHA256_MARKER: &[u8] = b"<!-- SHA2-256 Signature";
    const SHA1_MARKER: &[u8] = b"<!-- Signature";

    let mut data = Vec::with_capacity(raw.len());
    let mut algo: Option<&'static str> = None;
    let mut sig_bytes: Vec<u8> = Vec::new();
    let mut sig_chunks: Vec<Vec<u8>> = Vec::new();
    let mut in_sig = false;

    for raw_line in raw.split_inclusive(|&b| b == b'\n') {
        let mut line = raw_line;

        if algo.is_none() {
            if let Some(pos) = find_subslice(line, SHA256_MARKER) {
                let before = &line[..pos];
                let after = &line[pos + SHA256_MARKER.len()..];
                if !before.is_empty() {
                    data.extend_from_slice(before);
                }
                algo = Some("sha256");
                in_sig = true;
                line = after;
            } else if let Some(pos) = find_subslice(line, SHA1_MARKER) {
                let before = &line[..pos];
                let after = &line[pos + SHA1_MARKER.len()..];
                if !before.is_empty() {
                    data.extend_from_slice(before);
                }
                algo = Some("sha1");
                in_sig = true;
                line = after;
            }
        }

        if in_sig {
            let end_pos = find_subslice(line, b"-->");
            let segment = match end_pos {
                Some(end) => &line[..end],
                None => line,
            };
            let trimmed = trim_ascii(segment);
            let payload = if let Some(eq_pos) = find_subslice(trimmed, b"= ") {
                trim_ascii(&trimmed[eq_pos + 2..])
            } else {
                trimmed
            };

            if !payload.is_empty() {
                sig_chunks.push(payload.to_vec());
            }

            if end_pos.is_some() {
                break;
            }
        } else {
            data.extend_from_slice(line);
        }
    }

    let Some(algo_name) = algo else {
        return (data, None);
    };

    // Decode signature lines: hex first (exact `binascii.unhexlify` behavior from `fileupdate.py`),
    // with base64 fallback for externally generated base64 signature blocks.
    let mut hex_ok = true;
    for chunk in &sig_chunks {
        if let Some(decoded) = decode_hex_bytes(chunk) {
            sig_bytes.extend_from_slice(&decoded);
        } else {
            hex_ok = false;
            break;
        }
    }

    if !hex_ok {
        sig_bytes.clear();
        let joined: Vec<u8> = sig_chunks
            .iter()
            .flat_map(|c| c.iter().copied())
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        if let Some(decoded) = decode_base64(&joined) {
            sig_bytes = decoded;
        }
    }

    if sig_bytes.is_empty() {
        (data, None)
    } else {
        (data, Some((algo_name, sig_bytes)))
    }
}

/// Verifies a detached RSA signature over `data` using `/usr/bin/openssl dgst`.
///
/// Exact port of CrossOver 26.3's `fileupdate.is_signed`.
pub fn verify_signature_with_pubkey(
    data: &[u8],
    sig: &[u8],
    algo: &str,
    pubkey_path: &Path,
) -> bool {
    if sig.is_empty() || !pubkey_path.is_file() {
        return false;
    }

    let sigopt = match algo.to_ascii_lowercase().as_str() {
        "sha256" | "-sha256" | ".sha256" => "-sha256",
        "sha1" | "-sha1" | ".sig" => "-sha1",
        _ => return false,
    };

    let Ok(data_tmp) = TempFileGuard::create("verify-data", ".dat", data) else {
        return false;
    };
    let Ok(sig_tmp) = TempFileGuard::create("verify-sig", ".sig", sig) else {
        return false;
    };

    let status = Command::new("/usr/bin/openssl")
        .arg("dgst")
        .arg(sigopt)
        .arg("-verify")
        .arg(pubkey_path)
        .arg("-signature")
        .arg(sig_tmp.path())
        .arg(data_tmp.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    matches!(status, Ok(s) if s.success())
}

/// Inspects a `.tie` or `.c4p` file (plain or `.gz`) for XML validity and CodeWeavers trust level.
///
/// Exact port of CrossOver 26.3's `c4profilesmanager.taste_c4p` and `is_c4p_file_trusted`.
pub fn taste_c4p(path: &Path, engine: &EnginePaths) -> CrossTieTrust {
    let raw = match fs::read(path) {
        Ok(b) => b,
        Err(err) => {
            return CrossTieTrust::Invalid(format!(
                "failed to read {}: {}",
                path.display(),
                err
            ));
        }
    };

    let decompressed = match maybe_gunzip(&raw) {
        Ok(b) => b,
        Err(err) => {
            return CrossTieTrust::Invalid(format!(
                "failed to decompress {}: {}",
                path.display(),
                err
            ));
        }
    };

    // Validate XML structure first so corrupted files are always reported as `Invalid`.
    if let Err(err) = validate_c4p_xml(&decompressed) {
        return CrossTieTrust::Invalid(err);
    }

    // Built-in files residing inside `$CX_ROOT` are inherently trusted (`is_c4p_file_trusted`).
    if is_path_under_root(path, &engine.cx_root) {
        return CrossTieTrust::TrustedBuiltin;
    }

    let pubkey = tie_pubkey_path(engine);

    // 1. Check embedded trailing signature (`<!-- SHA2-256 Signature ... -->` or `<!-- Signature ... -->`).
    let (stripped_data, embedded_sig) = split_tie_signature(&decompressed);
    if let Some((algo, sig_bytes)) = embedded_sig {
        if verify_signature_with_pubkey(&stripped_data, &sig_bytes, algo, &pubkey) {
            return CrossTieTrust::TrustedSigned;
        }
    }

    // 2. Check sibling `.sha256` / `.sig` detached signature files (exact `fileupdate.is_signed` order).
    for (ext, algo) in [(".sha256", "sha256"), (".sig", "sha1")] {
        let mut sig_os = path.as_os_str().to_os_string();
        sig_os.push(ext);
        let sibling = PathBuf::from(sig_os);
        if sibling.is_file() {
            if let Ok(sig_bytes) = fs::read(&sibling) {
                if verify_signature_with_pubkey(&decompressed, &sig_bytes, algo, &pubkey)
                    || verify_signature_with_pubkey(&stripped_data, &sig_bytes, algo, &pubkey)
                {
                    return CrossTieTrust::TrustedSigned;
                }
            }
        }
    }

    CrossTieTrust::Untrusted
}

/// Downloads `crossover.tie.gz`, verifies its RSA signature against `tie.pub`, and atomically
/// installs `user.tie_dir/crossover.tie` along with its detached signature file (`.sha256` or `.sig`).
///
/// Exact port of CrossOver 26.3's `c4profilesmanager.update_online_profiles` + `fileupdate.update`.
pub fn update_crossties(
    engine: &EnginePaths,
    user: &UserPaths,
    tie_url: Option<&str>,
) -> Result<PathBuf> {
    let url = tie_url.unwrap_or(DEFAULT_CROSSTIES_URL);
    let dst = user.tie_dir.join("crossover.tie");
    let pubkey = tie_pubkey_path(engine);

    update_signed_file(&dst, url, &pubkey, true)?;
    Ok(dst)
}

/// Downloads the signed CodeWeavers compatibility database for CrossOver's version, verifies
/// its RSA signature against `tie.pub`, and atomically installs `user.cx_home/compatdb-<major>.dat`.
///
/// Exact port of CrossOver 26.3's `webutils.update_compatdb`.
pub fn update_compatdb(engine: &EnginePaths, user: &UserPaths) -> Result<PathBuf> {
    let version = normalize_three_part_version(&engine.product_version());
    let major = version.split('.').next().unwrap_or("26");
    let dst = user.cx_home.join(format!("compatdb-{}.dat", major));
    let url = format!("{}?version={}", COMPATDB_URL, url_encode(major));
    let pubkey = tie_pubkey_path(engine);

    update_signed_file(&dst, &url, &pubkey, false)?;
    Ok(dst)
}

/// Authenticates with CodeWeavers' REST API (`create_token`) and submits an application rating
/// to `https://www.codeweavers.com/bin/rest/rank/<appid>` via `/usr/bin/curl`.
///
/// Exact port of CrossOver 26.3's `webutils.create_token` + `ratingutils.RatingUtils.set_rating`.
pub fn submit_rating(
    appid: &str,
    rating: u8,
    notes: &str,
    email: &str,
    password: &str,
    cx_version: &str,
) -> Result<String> {
    let appid = appid.trim();
    if appid.is_empty() {
        bail!("appid cannot be empty");
    }
    if !(1..=5).contains(&rating) {
        bail!("rating must be between 1 and 5, got {}", rating);
    }
    if email.trim().is_empty() || password.is_empty() {
        bail!("email and password are required to submit a rating");
    }

    // Step 1: Exchange (email, md5(password)) for an API token (`webutils.create_token`).
    let token = create_auth_token(email.trim(), password)?;

    // Step 2: Submit rating (`ratingutils.RatingUtils.set_rating`).
    let rank_ver = normalize_three_part_version(cx_version);
    let rank_mode = "Mac";
    let rank_sysinfo = serde_json::json!({
        "platform": rank_mode,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
    })
    .to_string();

    let url = format!("{}{}", RATING_RANK_BASE_URL, appid);
    let body = format!(
        "rank_mode={}&rank_ver={}&medal_id={}&rank_notes={}&rank_sysinfo={}&token={}",
        url_encode(rank_mode),
        url_encode(&rank_ver),
        rating,
        url_encode(notes),
        url_encode(&rank_sysinfo),
        url_encode(&token),
    );

    let output = Command::new("/usr/bin/curl")
        .arg("-fsS")
        .arg("--connect-timeout")
        .arg("10")
        .arg("--max-time")
        .arg("15")
        .arg("-X")
        .arg("POST")
        .arg("-H")
        .arg("Content-Type: application/x-www-form-urlencoded")
        .arg("--data-raw")
        .arg(&body)
        .arg(&url)
        .output()
        .context("failed to execute /usr/bin/curl for rating submission")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "rating submission to {} failed (exit {}): {}",
            url,
            output.status.code().unwrap_or(-1),
            stderr.trim()
        );
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn tie_pubkey_path(engine: &EnginePaths) -> PathBuf {
    engine.cx_root.join("share/crossover/data/tie.pub")
}

fn is_path_under_root(path: &Path, root: &Path) -> bool {
    if let (Ok(cp), Ok(cr)) = (fs::canonicalize(path), fs::canonicalize(root)) {
        return cp.starts_with(&cr);
    }
    path.starts_with(root)
}

fn maybe_gunzip(raw: &[u8]) -> Result<Vec<u8>> {
    if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        let mut decoder = GzDecoder::new(raw);
        let mut out = Vec::with_capacity(raw.len().saturating_mul(4));
        decoder
            .read_to_end(&mut out)
            .context("gzip decompression failed")?;
        Ok(out)
    } else {
        Ok(raw.to_vec())
    }
}

fn validate_c4p_xml(bytes: &[u8]) -> std::result::Result<(), String> {
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => return Err("CrossTie file is not valid UTF-8".to_string()),
    };

    let mut reader = Reader::from_str(text);
    reader.config_mut().check_end_names = true;

    let mut saw_c4p_root = false;
    let mut depth: usize = 0;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                if depth == 0 && e.name().as_ref() == b"c4p" {
                    saw_c4p_root = true;
                }
                depth += 1;
            }
            Ok(Event::Empty(e)) => {
                if depth == 0 && e.name().as_ref() == b"c4p" {
                    saw_c4p_root = true;
                }
            }
            Ok(Event::End(_)) => {
                if depth == 0 {
                    return Err(format!(
                        "unexpected closing tag at byte {}",
                        reader.error_position()
                    ));
                }
                depth -= 1;
            }
            Err(err) => {
                return Err(format!(
                    "malformed XML at byte {}: {}",
                    reader.error_position(),
                    err
                ));
            }
            _ => {}
        }
    }

    if !saw_c4p_root {
        return Err("missing root <c4p> element".to_string());
    }
    if depth != 0 {
        return Err("unclosed XML element".to_string());
    }
    Ok(())
}

fn update_signed_file(
    dst: &Path,
    url: &str,
    pubkey: &Path,
    validate_as_c4p: bool,
) -> Result<()> {
    if !pubkey.is_file() {
        bail!("CodeWeavers public key not found at {}", pubkey.display());
    }

    let parent = dst
        .parent()
        .ok_or_else(|| anyhow!("destination path has no parent: {}", dst.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    let download_tmp = TempFileGuard::create("download", ".tmp", &[])?;

    let output = Command::new("/usr/bin/curl")
        .arg("-fsSL")
        .arg("--connect-timeout")
        .arg("15")
        .arg("--max-time")
        .arg("120")
        .arg("-o")
        .arg(download_tmp.path())
        .arg(url)
        .output()
        .with_context(|| format!("failed to execute /usr/bin/curl for {}", url))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "download failed for {} (exit {}): {}",
            url,
            output.status.code().unwrap_or(-1),
            stderr.trim()
        );
    }

    let raw = fs::read(download_tmp.path())
        .with_context(|| format!("failed to read downloaded payload from {}", url))?;
    let unpacked = maybe_gunzip(&raw)
        .with_context(|| format!("failed to gunzip downloaded payload from {}", url))?;

    let (data, sig_opt) = split_tie_signature(&unpacked);
    let Some((algo, sig_bytes)) = sig_opt else {
        bail!(
            "The newly downloaded {} file is not signed. Discarding.",
            dst.display()
        );
    };

    if !verify_signature_with_pubkey(&data, &sig_bytes, algo, pubkey) {
        bail!(
            "The newly downloaded {} file is not properly signed. Discarding.",
            dst.display()
        );
    }

    if validate_as_c4p {
        if let Err(err) = validate_c4p_xml(&data) {
            bail!(
                "The newly downloaded {} file contains invalid XML: {}",
                dst.display(),
                err
            );
        }
    }

    // Exact atomic installation sequence from `fileupdate.install`:
    // 1. Stage data to `<dst>.new`
    // 2. Stage signature to `<dst>.<ext>.new` and rename to `<dst>.<ext>`
    // 3. Rename `<dst>.new` to `<dst>`
    let sig_ext = if algo == "sha1" { ".sig" } else { ".sha256" };
    let dst_new = append_ext(dst, ".new");
    let dst_sig = append_ext(dst, sig_ext);
    let dst_sig_new = append_ext(&dst_sig, ".new");

    fs::write(&dst_new, &data)
        .with_context(|| format!("failed to stage {}", dst_new.display()))?;
    fs::write(&dst_sig_new, &sig_bytes)
        .with_context(|| format!("failed to stage {}", dst_sig_new.display()))?;
    fs::rename(&dst_sig_new, &dst_sig)
        .with_context(|| format!("failed to install {}", dst_sig.display()))?;
    fs::rename(&dst_new, dst)
        .with_context(|| format!("failed to install {}", dst.display()))?;

    Ok(())
}

fn append_ext(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn create_auth_token(email: &str, password: &str) -> Result<String> {
    let md5_password = md5_hex(password.as_bytes());
    let body = format!(
        "username={}&password={}",
        url_encode(email),
        url_encode(&md5_password),
    );

    let output = Command::new("/usr/bin/curl")
        .arg("-fsS")
        .arg("--connect-timeout")
        .arg("10")
        .arg("--max-time")
        .arg("15")
        .arg("-X")
        .arg("POST")
        .arg("-H")
        .arg("Content-Type: application/x-www-form-urlencoded")
        .arg("--data-raw")
        .arg(&body)
        .arg(CREATE_TOKEN_URL)
        .output()
        .context("failed to execute /usr/bin/curl for CodeWeavers login")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "CodeWeavers authentication failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            stderr.trim()
        );
    }

    let raw_json = String::from_utf8_lossy(&output.stdout);
    let val: serde_json::Value =
        serde_json::from_str(raw_json.trim()).context("invalid JSON response from create_token")?;
    match val {
        serde_json::Value::String(s) if !s.is_empty() => Ok(s),
        _ => bail!("CodeWeavers login returned no authentication token"),
    }
}

fn normalize_three_part_version(raw: &str) -> String {
    let parts: Vec<&str> = raw.trim().split('.').filter(|s| !s.is_empty()).take(3).collect();
    if parts.is_empty() {
        "26.3.0".to_string()
    } else {
        parts.join(".")
    }
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(hex_upper(b >> 4));
                out.push(hex_upper(b & 0x0f));
            }
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some(&first) = s.first() {
        if first.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = s.last() {
        if last.is_ascii_whitespace() {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn decode_hex_bytes(input: &[u8]) -> Option<Vec<u8>> {
    let filtered: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if filtered.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(filtered.len() / 2);
    for pair in filtered.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_base64(input: &[u8]) -> Option<Vec<u8>> {
    if input.is_empty() || input.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    for chunk in input.chunks_exact(4) {
        let mut vals = [0u8; 4];
        let mut pad = 0usize;
        for (i, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                pad += 1;
                vals[i] = 0;
            } else if pad > 0 {
                return None;
            } else {
                vals[i] = b64_val(b)?;
            }
        }
        if pad > 2 {
            return None;
        }
        let n = ((vals[0] as u32) << 18)
            | ((vals[1] as u32) << 12)
            | ((vals[2] as u32) << 6)
            | (vals[3] as u32);
        out.push(((n >> 16) & 0xff) as u8);
        if pad < 2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if pad < 1 {
            out.push((n & 0xff) as u8);
        }
    }
    Some(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Pure-Rust RFC 1321 MD5 hex digest (matching `hashlib.md5(...).hexdigest()` in `webutils.py`).
pub(crate) fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
        0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
        0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
        0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
        0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
        0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
        0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            m[i] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());

    let mut hex = String::with_capacity(32);
    for b in digest {
        hex.push(hex_lower(b >> 4));
        hex.push(hex_lower(b & 0x0f));
    }
    hex
}

fn hex_lower(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'a' + (nibble - 10)) as char,
        _ => '0',
    }
}
