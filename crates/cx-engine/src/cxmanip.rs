use anyhow::{Context, Result, anyhow};
use cx_core::BottleInfo;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::runtime::WineEngine;

const CXMANIP_BANNER: &str = "CXMANIP OK";

/// Parsed registry key snapshot returned by `cxmanip.exe`'s `getregkey` command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegKeyData {
    /// Values mapped by case-preserved name -> decoded string representation.
    pub values: BTreeMap<String, String>,
    /// Immediate child subkey names.
    pub subkeys: Vec<String>,
}

impl RegKeyData {
    /// Case-insensitive Windows registry value lookup (empty string queries `(Default)`).
    pub fn get_value(&self, name: &str) -> Option<&str> {
        if let Some(v) = self.values.get(name) {
            return Some(v.as_str());
        }
        let needle = name.to_lowercase();
        self.values
            .iter()
            .find(|(k, _)| k.to_lowercase() == needle)
            .map(|(_, v)| v.as_str())
    }
}

/// Persistent IPC client speaking CrossOver's `cxmanip.exe` line-framed protocol over
/// `wineloader` stdin/stdout pipes.
pub struct CxManipClient {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    closed: bool,
}

impl CxManipClient {
    /// Spawn `cxmanip.exe` inside the given bottle and wait for the `CXMANIP OK\n` banner.
    pub fn spawn(engine: &WineEngine, bottle: &BottleInfo) -> Result<Self> {
        let env_map =
            engine.build_wine_env(&bottle.name, &bottle.path, !bottle.is_32bit, &[], None);

        let mut cmd = Command::new(engine.engine.wineloader());
        let wrapper = engine.engine.winewrapper();
        if wrapper.is_file() {
            cmd.arg(wrapper);
            cmd.arg("--run");
            cmd.arg("--");
        }
        cmd.arg("cxmanip.exe");
        cmd.env_clear();
        cmd.envs(&env_map);
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawning cxmanip.exe for bottle '{}'", bottle.name))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("failed to capture cxmanip.exe stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("failed to capture cxmanip.exe stdout"))?;
        let mut reader = BufReader::new(stdout);

        if let Err(err) = read_startup_banner(&mut reader) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }

        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            stdout: Some(reader),
            closed: false,
        })
    }

    /// Send a raw command line to `cxmanip.exe` and return the response payload lines
    /// preceding the `\nend\n` frame terminator.
    fn send_command(&mut self, command: &str) -> Result<String> {
        if self.closed {
            return Err(anyhow!("cxmanip client has already been closed"));
        }
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("cxmanip stdin is closed"))?;
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| anyhow!("cxmanip stdout is closed"))?;

        exchange_frame(stdin, stdout, command)
    }

    /// Read a registry key's full value/subkey listing via `getregkey <key>`.
    /// Returns `Ok(None)` when the key does not exist (`errno 2` or invalid root).
    pub fn get_reg_tree(&mut self, key: &str) -> Result<Option<RegKeyData>> {
        let cmd = format_get_reg_key_cmd(key);
        let resp = self.send_command(&cmd)?;
        parse_get_reg_key_response(&resp)
    }

    /// Query a single Windows registry value via `getregkey <key>`.
    /// Pass `""` for the `(Default)` value. Returns `Ok(None)` if the key or value is absent.
    pub fn get_reg_key(&mut self, key: &str, value: &str) -> Result<Option<String>> {
        let Some(tree) = self.get_reg_tree(key)? else {
            return Ok(None);
        };
        Ok(tree.get_value(value).map(ToString::to_string))
    }

    /// Create or update a Windows registry value via `setregkey`.
    ///
    /// `value_type` accepts `cxmanip` prefixes (`"str:"`, `"str(2):"`, `"str(7):"`, `"dword:"`,
    /// `"hex:"`) or standard type names (`"REG_SZ"`, `"REG_EXPAND_SZ"`, `"REG_MULTI_SZ"`,
    /// `"REG_DWORD"`, `"REG_BINARY"`).
    pub fn set_reg_key(
        &mut self,
        key: &str,
        value: &str,
        value_type: &str,
        data: &str,
    ) -> Result<()> {
        let cmd = format_set_reg_key_cmd(key, value, value_type, data)?;
        let resp = self.send_command(&cmd)?;
        parse_status_response("setregkey", &resp)
    }

    /// Delete a single registry value via `rmregvalue`.
    pub fn rm_reg_value(&mut self, key: &str, value: &str) -> Result<()> {
        let cmd = format_rm_reg_value_cmd(key, value);
        let resp = self.send_command(&cmd)?;
        parse_status_response("rmregvalue", &resp)
    }

    /// Recursively delete a registry key tree via `rmregtree`.
    pub fn rm_reg_tree(&mut self, key: &str) -> Result<()> {
        let cmd = format_rm_reg_tree_cmd(key);
        let resp = self.send_command(&cmd)?;
        parse_status_response("rmregtree", &resp)
    }

    /// Return the bottle's Windows directory (e.g. `C:\windows`) via `getwindowsdir`.
    pub fn get_windows_dir(&mut self) -> Result<String> {
        let resp = self.send_command("getwindowsdir")?;
        parse_plain_string_response("getwindowsdir", &resp)
    }

    /// Return the bottle's Windows system directory (e.g. `C:\windows\system32`) via `getsystemdir`.
    pub fn get_system_dir(&mut self) -> Result<String> {
        let resp = self.send_command("getsystemdir")?;
        parse_plain_string_response("getsystemdir", &resp)
    }

    /// Convert a Windows path (e.g. `C:\Program Files\App`) to a host Unix path via `unixpath`.
    pub fn unix_path(&mut self, win_path: &str) -> Result<PathBuf> {
        let cmd = format!("unixpath {}", win_path);
        let resp = self.send_command(&cmd)?;
        let path = parse_path_response("unixpath", &resp)?;
        Ok(PathBuf::from(path))
    }

    /// Convert a host Unix path to a Windows DOS path via `windowspath`.
    pub fn windows_path(&mut self, unix_path: &Path) -> Result<String> {
        let cmd = format!("windowspath {}", unix_path.to_string_lossy());
        let resp = self.send_command(&cmd)?;
        parse_path_response("windowspath", &resp)
    }

    /// Expand Windows environment variables / shell folders (e.g. `%APPDATA%`) via `getexpandedstr`.
    pub fn get_expanded_str(&mut self, s: &str) -> Result<String> {
        let cmd = format!("getexpandedstr {}", s);
        let resp = self.send_command(&cmd)?;
        parse_plain_string_response("getexpandedstr", &resp)
    }

    /// Assign a free DOS drive letter to a Unix directory via `adddrive`.
    pub fn add_drive(&mut self, unix_path: &Path) -> Result<char> {
        let cmd = format!("adddrive {}", unix_path.to_string_lossy());
        let resp = self.send_command(&cmd)?;
        parse_drive_response(&resp)
    }

    /// Remove a mapped DOS drive letter via `rmdrive`.
    pub fn rm_drive(&mut self, letter: char) -> Result<()> {
        if !letter.is_ascii_alphabetic() {
            return Err(anyhow!("invalid DOS drive letter '{}'", letter));
        }
        let cmd = format!("rmdrive {}", letter.to_ascii_lowercase());
        let resp = self.send_command(&cmd)?;
        parse_rm_drive_response(&resp)
    }

    /// Cleanly terminate the `cxmanip.exe` process by sending `quit\n` and reaping it.
    pub fn quit(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;

        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"quit\n");
            let _ = stdin.flush();
            // Dropping stdin closes the pipe so cxmanip exits even if quit was missed.
        }
        self.stdout.take();

        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            return;
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    }
                }
            }
        }
    }
}

impl Drop for CxManipClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl WineEngine {
    /// Open a persistent `cxmanip.exe` IPC session for the specified bottle.
    pub fn open_cxmanip(&self, bottle: &BottleInfo) -> Result<CxManipClient> {
        CxManipClient::spawn(self, bottle)
    }
}

/// Read lines from `cxmanip.exe` stdout until `CXMANIP OK\n` arrives.
pub(crate) fn read_startup_banner<R: BufRead>(reader: &mut R) -> Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .context("reading cxmanip.exe startup banner")?;
        if n == 0 {
            return Err(anyhow!(
                "cxmanip.exe exited before sending '{}' banner",
                CXMANIP_BANNER
            ));
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed == CXMANIP_BANNER {
            return Ok(());
        }
    }
}

/// Write a single command line terminated by `\n` and read lines until the `end` sentinel line.
pub(crate) fn exchange_frame<W: Write, R: BufRead>(
    writer: &mut W,
    reader: &mut R,
    command: &str,
) -> Result<String> {
    writer
        .write_all(command.as_bytes())
        .context("writing command to cxmanip stdin")?;
    writer
        .write_all(b"\n")
        .context("writing newline to cxmanip stdin")?;
    writer.flush().context("flushing cxmanip stdin")?;

    read_response_frame(reader)
}

/// Read lines from `cxmanip.exe` until a line matching `end` (representing the `\nend\n`
/// terminator printed by `cxmanip.exe` after each command handler).
pub(crate) fn read_response_frame<R: BufRead>(reader: &mut R) -> Result<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut buf = String::new();

    loop {
        buf.clear();
        let n = reader
            .read_line(&mut buf)
            .context("reading response frame from cxmanip stdout")?;
        if n == 0 {
            return Err(anyhow!(
                "The cxmanip process quit before serving this query."
            ));
        }
        let stripped = buf.trim_end_matches(&['\r', '\n'][..]);
        if stripped == "end" {
            break;
        }
        lines.push(stripped.to_string());
    }

    // `cxmanip.exe` prints `\nend\n` after handlers that already emitted a trailing `\n`
    // (such as `getregkey`), which produces a single trailing empty line before `end`.
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }

    Ok(lines.join("\n"))
}

/// Escape an argument for `cxmanip.exe`'s `unescape_args` parser (`\\` -> `\\`, `\n` -> `\n`).
pub(crate) fn escape_manip_arg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}

/// Reverse `cxmanip.exe`'s output escaping (`\0`, `\n`, `\\`), matching `bottlequery._manip_unescape`.
pub(crate) fn unescape_manip_output(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('0') => out.push('\0'),
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Normalize a registry value type specifier into `cxmanip.exe`'s exact wire prefix
/// (`str:`, `str(2):`, `str(7):`, `dword:`, `hex:`).
pub(crate) fn normalize_reg_type_prefix(value_type: &str) -> Result<&'static str> {
    let norm = value_type.trim().to_ascii_lowercase();
    match norm.as_str() {
        "" | "str" | "str:" | "reg_sz" | "sz" | "string" => Ok("str:"),
        "str(2)" | "str(2):" | "reg_expand_sz" | "expand_sz" => Ok("str(2):"),
        "str(7)" | "str(7):" | "reg_multi_sz" | "multi_sz" => Ok("str(7):"),
        "dword" | "dword:" | "reg_dword" => Ok("dword:"),
        "hex" | "hex:" | "reg_binary" | "binary" => Ok("hex:"),
        _ => Err(anyhow!("unsupported cxmanip registry value type '{}'", value_type)),
    }
}

pub(crate) fn format_get_reg_key_cmd(key: &str) -> String {
    format!("getregkey {}", key)
}

pub(crate) fn format_set_reg_key_cmd(
    key: &str,
    value: &str,
    value_type: &str,
    data: &str,
) -> Result<String> {
    let prefix = normalize_reg_type_prefix(value_type)?;
    // If the caller already embedded a cxmanip type prefix in `data` and passed empty `value_type`,
    // keep the prefix as-is; otherwise prepend the normalized prefix.
    let typed_data = if value_type.trim().is_empty()
        && (data.starts_with("dword:")
            || data.starts_with("str:")
            || data.starts_with("str(2):")
            || data.starts_with("str(7):")
            || data.starts_with("hex:"))
    {
        data.to_string()
    } else {
        format!("{}{}", prefix, data)
    };

    Ok(format!(
        "setregkey {}\\n{}\\n{}",
        escape_manip_arg(key),
        escape_manip_arg(value),
        escape_manip_arg(&typed_data)
    ))
}

pub(crate) fn format_rm_reg_value_cmd(key: &str, value: &str) -> String {
    format!(
        "rmregvalue {}\\n{}",
        escape_manip_arg(key),
        escape_manip_arg(value)
    )
}

pub(crate) fn format_rm_reg_tree_cmd(key: &str) -> String {
    format!("rmregtree {}", escape_manip_arg(key))
}

/// Deserialize `getregkey` output, faithfully mirroring `bottlequery.deserialize_reg`.
pub(crate) fn parse_get_reg_key_response(response: &str) -> Result<Option<RegKeyData>> {
    let mut data = RegKeyData::default();

    for raw_line in response.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("value ") {
            // Format: `<escaped_name>\0 <typecode> <escaped_value>`
            let Some((raw_name, type_and_val)) = rest.split_once("\\0 ") else {
                return Err(anyhow!("malformed cxmanip value line: {}", line));
            };
            let name = unescape_manip_output(raw_name);
            let (typecode, raw_val) = match type_and_val.split_once(' ') {
                Some((t, v)) => (t, v),
                None => (type_and_val, ""),
            };
            let decoded = decode_reg_value(typecode, raw_val)?;
            data.values.insert(name, decoded);
        } else if let Some(subkey) = line.strip_prefix("subkey ") {
            data.subkeys.push(unescape_manip_output(subkey));
        } else if line == "errno 2" || line == "error not a valid root key" {
            return Ok(None);
        } else if line.starts_with("errno ") || line.starts_with("error") {
            return Err(anyhow!("cxmanip getregkey failed: {}", line));
        } else {
            return Err(anyhow!("unexpected cxmanip getregkey data: {}", line));
        }
    }

    Ok(Some(data))
}

fn decode_reg_value(typecode: &str, raw_val: &str) -> Result<String> {
    match typecode {
        // REG_SZ (1), REG_EXPAND_SZ (2)
        "1" | "2" => {
            let unescaped = unescape_manip_output(raw_val);
            Ok(unescaped.trim_end_matches('\0').to_string())
        }
        // REG_MULTI_SZ (7)
        "7" => {
            let unescaped = unescape_manip_output(raw_val);
            Ok(unescaped.trim_end_matches('\0').to_string())
        }
        // REG_DWORD (4) / REG_QWORD (11) — cxmanip prints little-endian hex bytes (`%02x`)
        "4" | "11" => {
            let trimmed = raw_val.trim();
            if trimmed.is_empty() {
                return Ok("0".to_string());
            }
            if trimmed.len() % 2 == 0 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                // Reverse byte pairs from little-endian hex to numeric value, matching bottlequery.py
                let mut val: u64 = 0;
                for (i, chunk) in trimmed.as_bytes().chunks(2).enumerate() {
                    if i >= 8 {
                        break;
                    }
                    let hex_str = std::str::from_utf8(chunk)
                        .map_err(|_| anyhow!("invalid hex in registry value"))?;
                    let byte = u8::from_str_radix(hex_str, 16)
                        .map_err(|_| anyhow!("invalid hex byte '{}'", hex_str))?;
                    val |= (byte as u64) << (i * 8);
                }
                Ok(val.to_string())
            } else {
                Ok(trimmed.to_string())
            }
        }
        // REG_BINARY (3) or other types — keep raw hex / unescaped representation
        _ => Ok(unescape_manip_output(raw_val)),
    }
}

pub(crate) fn parse_status_response(op: &str, response: &str) -> Result<()> {
    let trimmed = response.trim();
    if trimmed == "success" {
        return Ok(());
    }
    Err(anyhow!("cxmanip {} failed: {}", op, trimmed))
}

pub(crate) fn parse_plain_string_response(op: &str, response: &str) -> Result<String> {
    let trimmed = response.trim_end_matches(&['\r', '\n'][..]);
    if trimmed.starts_with("error") || trimmed.starts_with("errno ") {
        return Err(anyhow!("cxmanip {} failed: {}", op, trimmed));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn parse_path_response(op: &str, response: &str) -> Result<String> {
    let trimmed = response.trim_end_matches(&['\r', '\n'][..]);
    if let Some(rest) = trimmed.strip_prefix("path ") {
        return Ok(rest.to_string());
    }
    if trimmed.is_empty() {
        return Err(anyhow!("cxmanip {} returned empty path", op));
    }
    Err(anyhow!("cxmanip {} failed: {}", op, trimmed))
}

pub(crate) fn parse_drive_response(response: &str) -> Result<char> {
    let trimmed = response.trim();
    if let Some(rest) = trimmed.strip_prefix("drive ") {
        if let Some(ch) = rest.chars().next() {
            if ch.is_ascii_alphabetic() {
                return Ok(ch.to_ascii_lowercase());
            }
        }
    }
    Err(anyhow!("cxmanip adddrive failed: {}", trimmed))
}

pub(crate) fn parse_rm_drive_response(response: &str) -> Result<()> {
    let trimmed = response.trim();
    if trimmed.is_empty() || trimmed == "success" {
        return Ok(());
    }
    Err(anyhow!("cxmanip rmdrive failed: {}", trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn startup_banner_and_frame_exchange() {
        let simulated_stdout = concat!(
            "wine: some diagnostic line\n",
            "CXMANIP OK\n",
            "C:\\windows\n",
            "end\n",
            "path /Users/alice/Bottles/Test/drive_c/App\n",
            "end\n",
            "\n",
            "end\n",
        );

        let mut reader = BufReader::new(Cursor::new(simulated_stdout.as_bytes()));
        let mut writer = Vec::<u8>::new();

        read_startup_banner(&mut reader).unwrap();

        let win_dir = exchange_frame(&mut writer, &mut reader, "getwindowsdir").unwrap();
        assert_eq!(
            parse_plain_string_response("getwindowsdir", &win_dir).unwrap(),
            "C:\\windows"
        );

        let unix_resp =
            exchange_frame(&mut writer, &mut reader, "unixpath C:\\App").unwrap();
        assert_eq!(
            parse_path_response("unixpath", &unix_resp).unwrap(),
            "/Users/alice/Bottles/Test/drive_c/App"
        );

        let rm_resp = exchange_frame(&mut writer, &mut reader, "rmdrive z").unwrap();
        parse_rm_drive_response(&rm_resp).unwrap();

        let sent = String::from_utf8(writer).unwrap();
        assert_eq!(sent, "getwindowsdir\nunixpath C:\\App\nrmdrive z\n");
    }

    #[test]
    fn get_reg_key_response_parsing() {
        let raw = concat!(
            "value \\0 1 DefaultValue\\0\n",
            "value InstallPath\\0 1 C:\\\\Program Files\\\\Foo\\0\n",
            "value Enabled\\0 4 01000000\n",
            "value BigNum\\0 4 d2040000\n",
            "value ExpandMe\\0 2 %SystemRoot%\\\\system32\\0\n",
            "subkey ChildOne\n",
            "subkey Child\\\\Two\n",
        );

        let parsed = parse_get_reg_key_response(raw).unwrap().unwrap();
        assert_eq!(parsed.get_value(""), Some("DefaultValue"));
        assert_eq!(
            parsed.get_value("installpath"),
            Some("C:\\Program Files\\Foo")
        );
        assert_eq!(parsed.get_value("Enabled"), Some("1"));
        assert_eq!(parsed.get_value("BigNum"), Some("1234"));
        assert_eq!(parsed.get_value("ExpandMe"), Some("%SystemRoot%\\system32"));
        assert_eq!(parsed.subkeys, vec!["ChildOne", "Child\\Two"]);

        // Missing key yields Ok(None)
        assert_eq!(parse_get_reg_key_response("errno 2").unwrap(), None);
        assert_eq!(
            parse_get_reg_key_response("error not a valid root key").unwrap(),
            None
        );
    }

    #[test]
    fn command_formatting_and_escaping() {
        let cmd = format_set_reg_key_cmd(
            r"HKCU\Software\MyApp\new",
            "Path",
            "REG_SZ",
            r"C:\Games\new\run.exe",
        )
        .unwrap();
        assert_eq!(
            cmd,
            r"setregkey HKCU\\Software\\MyApp\\new\nPath\nstr:C:\\Games\\new\\run.exe"
        );

        let dword_cmd = format_set_reg_key_cmd(
            r"HKLM\Software\Test",
            "Flags",
            "dword:",
            "00000001",
        )
        .unwrap();
        assert_eq!(
            dword_cmd,
            r"setregkey HKLM\\Software\\Test\nFlags\ndword:00000001"
        );

        let rm_val = format_rm_reg_value_cmd(r"HKCU\Software\MyApp", "Path");
        assert_eq!(rm_val, r"rmregvalue HKCU\\Software\\MyApp\nPath");

        let rm_tree = format_rm_reg_tree_cmd(r"HKCU\Software\MyApp");
        assert_eq!(rm_tree, r"rmregtree HKCU\\Software\\MyApp");

        assert!(parse_status_response("setregkey", "success").is_ok());
        assert!(parse_status_response("setregkey", "error unable to set value").is_err());
    }
}
