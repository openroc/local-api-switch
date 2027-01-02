use anyhow::{Context, Result};
use serde::de::Error as _;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub const APP_NAME: &str = "local-api-switch";

/// Default listen port of the local forwarder.
pub const DEFAULT_PORT: u16 = 6688;
/// Default listen address: loopback only, so the injected API keys stay local.
pub const DEFAULT_BIND: &str = "127.0.0.1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Upstream {
    pub id: String,
    pub name: String,
    /// Base URL, e.g. `https://api.openai.com/v1` or `http://127.0.0.1:3000/v1`.
    pub base_url: String,
    /// Optional API key. Stored as `enc:<base64>` when DPAPI encryption is available.
    #[serde(default)]
    pub api_key: String,
    /// Header name carrying the key, default `Authorization`.
    #[serde(default = "default_auth_header")]
    pub auth_header: String,
    /// Value prefix, default `Bearer `. Use `""` for raw key (e.g. `x-api-key`).
    #[serde(default = "default_auth_prefix")]
    pub auth_prefix: String,
    /// Extra static headers `Name: Value`.
    #[serde(default, deserialize_with = "tolerant_string_map")]
    pub headers: HashMap<String, String>,
    /// Optional per-upstream model name map: alias seen by client -> real model name.
    #[serde(default, deserialize_with = "tolerant_string_map")]
    pub model_map: HashMap<String, String>,
    /// Set when the API key found on disk could not be decrypted. The encrypted
    /// value is then kept verbatim (never re-encrypted) and no auth header is
    /// injected for this upstream.
    #[serde(skip)]
    pub key_unresolved: bool,
    /// Request timeout in seconds (0 = no timeout).
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

/// Accept both TOML shapes for a string mapping:
///
/// ```toml
/// [upstreams.model_map]
/// alias = "real"
/// ```
///
/// and the array-of-tables form some hand-written configs use:
///
/// ```toml
/// [[upstreams.model_map]]
/// alias = "real"
/// ```
///
/// Rejecting the second shape used to discard the whole configuration, which
/// silently reset the user's upstreams to the built-in defaults.
fn tolerant_string_map<'de, D>(d: D) -> std::result::Result<HashMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = toml::Value::deserialize(d)?;
    let mut out: HashMap<String, String> = HashMap::new();
    match value {
        toml::Value::Table(table) => merge_string_table(table, &mut out).map_err(D::Error::custom)?,
        toml::Value::Array(items) => {
            for item in items {
                match item {
                    toml::Value::Table(table) => {
                        merge_string_table(table, &mut out).map_err(D::Error::custom)?
                    }
                    other => {
                        return Err(D::Error::custom(format!(
                            "数组表形式的每一项都必须是表，实际是 {other}"
                        )))
                    }
                }
            }
        }
        other => {
            return Err(D::Error::custom(format!(
                "期望键值表或表数组，实际是 {other}"
            )))
        }
    }
    Ok(out)
}

fn merge_string_table(
    table: toml::map::Map<String, toml::Value>,
    out: &mut HashMap<String, String>,
) -> std::result::Result<(), String> {
    for (k, v) in table {
        let s = v
            .as_str()
            .ok_or_else(|| format!("键 `{k}` 的值必须是字符串，实际是 {v}"))?;
        out.insert(k, s.to_string());
    }
    Ok(())
}

fn default_auth_header() -> String {
    "Authorization".into()
}
fn default_auth_prefix() -> String {
    "Bearer ".into()
}
fn default_timeout() -> u64 {
    300
}

impl Upstream {
    pub fn new(name: &str, base_url: &str) -> Self {
        Self {
            id: short_id(),
            name: name.into(),
            base_url: base_url.into(),
            api_key: String::new(),
            auth_header: default_auth_header(),
            auth_prefix: default_auth_prefix(),
            headers: HashMap::new(),
            model_map: HashMap::new(),
            key_unresolved: false,
            timeout_secs: default_timeout(),
        }
    }

    /// Normalize base URL into a prefix without a trailing slash.
    pub fn base_prefix(&self) -> String {
        self.base_url.trim().trim_end_matches('/').to_string()
    }

}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default)]
    pub upstreams: Vec<Upstream>,
    /// Id of the currently selected upstream.
    #[serde(default)]
    pub active_id: String,
    #[serde(default)]
    pub auto_start: bool,
    /// Log request summaries (never logs keys or bodies).
    #[serde(default = "default_true")]
    pub log_requests: bool,
    /// Interface language: `zh` or `en`.
    #[serde(default = "default_language")]
    pub language: String,
}

fn default_port() -> u16 {
    DEFAULT_PORT
}
fn default_bind() -> String {
    DEFAULT_BIND.into()
}
fn default_true() -> bool {
    true
}
fn default_language() -> String {
    crate::i18n::Lang::Zh.code().to_string()
}

impl Default for Config {
    fn default() -> Self {
        let mut one_api = Upstream::new("One API", "https://your-one-api-host/v1");
        one_api.headers.insert("Content-Type".into(), "application/json".into());
        let mut amd = Upstream::new("AMD", "https://api.aimlapi.com/v1");
        amd.headers.insert("Content-Type".into(), "application/json".into());
        let mut openai = Upstream::new("OpenAI 兼容通用", "https://api.openai.com/v1");
        openai.headers.insert("Content-Type".into(), "application/json".into());
        Self {
            port: default_port(),
            bind: default_bind(),
            upstreams: vec![one_api, amd, openai],
            active_id: String::new(),
            auto_start: false,
            log_requests: true,
            language: default_language(),
        }
    }
}

impl Config {
    /// Load the config. A broken config file must never brick the app: it is
    /// backed up and replaced by defaults, and the reason is returned.
    pub fn load() -> (Config, Option<String>) {
        let path = match config_path() {
            Ok(p) => p,
            Err(e) => {
                return (
                    Config::default(),
                    Some(crate::tf!("无法确定配置路径: {e:#}", "Cannot determine the config path: {e:#}")),
                )
            }
        };
        if !path.exists() {
            let cfg = Config::default();
            if let Err(e) = cfg.save() {
                return (
                    cfg,
                    Some(crate::tf!("创建默认配置失败: {e:#}", "Cannot write the default config: {e:#}")),
                );
            }
            return (cfg, None);
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                return (
                    Config::default(),
                    Some(crate::tf!("读取配置失败: {e:#}", "Cannot read the config: {e:#}")),
                )
            }
        };
        match toml::from_str::<Config>(&text) {
            Ok(mut cfg) => {
                // The stored language applies to everything from here on,
                // including the messages this function produces.
                crate::i18n::set_lang(crate::i18n::Lang::from_code(&cfg.language));
                if cfg.active_id.is_empty() || !cfg.upstreams.iter().any(|u| u.id == cfg.active_id) {
                    cfg.active_id = cfg.upstreams.first().map(|u| u.id.clone()).unwrap_or_default();
                }
                // Keys are stored encrypted on disk but kept in plain text in
                // memory, so the hot path never touches DPAPI.
                let mut warnings: Vec<String> = Vec::new();
                for u in &mut cfg.upstreams {
                    if u.api_key.starts_with("enc:") {
                        match decrypt_if_enc(&u.api_key) {
                            Ok(plain) => u.api_key = plain,
                            Err(e) => {
                                // Keep the ciphertext on disk untouched: re-encrypting it
                                // would bury it under another layer and make it unrecoverable.
                                u.key_unresolved = true;
                                warnings.push(crate::tf!(
                                    "上游「{}」的 API Key 解密失败，已保留原加密值（该上游不会注入鉴权头）: {e:#}",
                                    "Cannot decrypt the API key of upstream \"{}\"; the encrypted value was kept (no auth header is sent for it): {e:#}",
                                    u.name
                                ));
                            }
                        }
                    }
                }
                let warning = if warnings.is_empty() {
                    None
                } else {
                    Some(warnings.join("\n"))
                };
                append_startup_log(&crate::tf!(
                    "配置已载入：{} 个上游，监听 {}，当前上游 {:?}，界面语言 {}",
                    "Config loaded: {} upstreams, listening on {}, active upstream {:?}, UI language {}",
                    cfg.upstreams.len(),
                    cfg.listen_addr(),
                    cfg.active_id,
                    crate::i18n::lang().code()
                ));
                (cfg, warning)
            }
            Err(e) => {
                // Keep the broken file for the user to inspect, then fall back to
                // defaults. The backup is timestamped so a later broken start
                // never overwrites an earlier backup.
                let backup = path.with_file_name(format!(
                    "config.toml.broken-{}",
                    file_stamp()
                ));
                let _ = std::fs::copy(&path, &backup);
                let cfg = Config::default();
                let _ = cfg.save();
                let msg = crate::tf!(
                    "配置文件解析失败，已备份原文件为 {} 并载入默认配置（如需恢复，请把该备份改名回 config.toml）: {e:#}",
                    "Cannot parse the config file; the original was backed up as {} and the defaults were loaded (to restore it, rename the backup back to config.toml): {e:#}",
                    backup.file_name().unwrap_or_default().to_string_lossy()
                );
                append_startup_log(&msg);
                (cfg, Some(msg))
            }
        }
    }

    /// Write the config atomically: a crash mid-write must not leave a truncated file.
    ///
    /// API keys are encrypted with DPAPI on the way out; the in-memory config
    /// keeps them in plain text.
    pub fn save(&self) -> Result<()> {
        let path = config_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut on_disk = self.clone();
        for u in &mut on_disk.upstreams {
            if u.key_unresolved {
                // Still ciphertext from a failed decrypt: write it back verbatim.
                continue;
            }
            u.api_key = encrypt_secret(&u.api_key)?;
        }
        let text = toml::to_string_pretty(&on_disk)?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text.as_bytes())?;
        // rename over the destination is atomic on Windows for same-volume files.
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(&path, text.as_bytes())?;
        }
        Ok(())
    }

    pub fn active(&self) -> Option<&Upstream> {
        self.upstreams.iter().find(|u| u.id == self.active_id)
    }

    /// The address the listener binds to. An empty value falls back to the
    /// default (loopback only).
    pub fn bind_address(&self) -> String {
        let b = self.bind.trim();
        if b.is_empty() {
            default_bind()
        } else {
            b.to_string()
        }
    }

    /// The socket address of the listener, e.g. `127.0.0.1:6688`.
    ///
    /// IPv6 literals are bracketed so the result can be parsed as a socket
    /// address.
    pub fn listen_addr(&self) -> String {
        let host = self.bind_address();
        if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{}", self.port)
        } else {
            format!("{host}:{}", self.port)
        }
    }
}

/// Check a listen address and return the normalized form.
///
/// An empty address is accepted and means "use the default".
pub fn validate_bind(bind: &str) -> std::result::Result<String, String> {
    let b = bind.trim();
    if b.is_empty() {
        return Ok(default_bind());
    }
    if b.chars().any(|c| c.is_whitespace()) {
        return Err(crate::tf!(
            "监听地址不能包含空格: {b}",
            "The listen address must not contain spaces: {b}"
        ));
    }
    if b.contains('/') || b.contains("://") {
        return Err(crate::tf!(
            "监听地址只是主机名或 IP，不要带协议或路径: {b}",
            "The listen address is a host name or IP only, without a scheme or a path: {b}"
        ));
    }
    Ok(b.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The on-disk format written by the GUI: a list of upstreams, each with a
    /// nested model-alias table. This must round-trip through the parser.
    const TWO_UPSTREAMS: &str = r#"
port = 6688
bind = "127.0.0.1"
active_id = "a"
auto_start = false
log_requests = true

[[upstreams]]
id = "a"
name = "One API (mock A)"
base_url = "http://127.0.0.1:18681/v1"
api_key = "sk-a-secret"
auth_header = "Authorization"
auth_prefix = "Bearer "
timeout_secs = 30

[upstreams.model_map]
"alias-model" = "real-a"

[[upstreams]]
id = "b"
name = "AMD (mock B)"
base_url = "http://127.0.0.1:18682/v1"
api_key = "sk-b-secret"
auth_header = "x-api-key"
auth_prefix = ""
timeout_secs = 30

[upstreams.model_map]
"alias-model" = "real-b"
"#;

    #[test]
    fn parses_multiple_upstreams_with_model_maps() {
        let cfg: Config = toml::from_str(TWO_UPSTREAMS).expect("config must parse");
        assert_eq!(cfg.upstreams.len(), 2);
        assert_eq!(cfg.port, 6688);
        assert_eq!(cfg.active_id, "a");
        assert_eq!(cfg.upstreams[0].model_map.get("alias-model").unwrap(), "real-a");
        assert_eq!(cfg.upstreams[1].model_map.get("alias-model").unwrap(), "real-b");
        assert_eq!(cfg.upstreams[1].auth_header, "x-api-key");
    }

    #[test]
    fn round_trips_through_toml() {
        let cfg: Config = toml::from_str(TWO_UPSTREAMS).expect("config must parse");
        let text = toml::to_string_pretty(&cfg).expect("config must serialize");
        println!("--- serialized ---\n{text}--- end ---");
        let again: Config = toml::from_str(&text).expect("serialized config must parse");
        assert_eq!(again.upstreams.len(), 2);
        assert_eq!(again.upstreams[0].api_key, "sk-a-secret");
        assert_eq!(again.upstreams[1].model_map.get("alias-model").unwrap(), "real-b");
    }

    /// The array-of-tables shape must be accepted as well: rejecting it used to
    /// discard the whole configuration and fall back to the built-in defaults.
    #[test]
    fn accepts_array_of_tables_model_maps() {
        const ARRAY_FORM: &str = r#"
port = 6688

[[upstreams]]
id = "a"
name = "One API"
base_url = "http://127.0.0.1:18681/v1"

[[upstreams.model_map]]
"alias-model" = "real-a"

[[upstreams.model_map]]
"alias-model-2" = "real-a2"

[[upstreams.headers]]
"X-Custom" = "v1"
"#;
        let cfg: Config = toml::from_str(ARRAY_FORM).expect("array-of-tables config must parse");
        assert_eq!(cfg.upstreams.len(), 1);
        assert_eq!(cfg.upstreams[0].model_map.len(), 2);
        assert_eq!(cfg.upstreams[0].model_map["alias-model"], "real-a");
        assert_eq!(cfg.upstreams[0].model_map["alias-model-2"], "real-a2");
        assert_eq!(cfg.upstreams[0].headers["X-Custom"], "v1");
    }

    /// The two shapes must produce the same in-memory configuration, and the
    /// saved form must be readable again.
    #[test]
    fn table_and_array_forms_are_equivalent() {
        let table: Config = toml::from_str(TWO_UPSTREAMS).expect("table form must parse");
        let array: Config = toml::from_str(
            &TWO_UPSTREAMS.replace("[upstreams.model_map]", "[[upstreams.model_map]]"),
        )
        .expect("array form must parse");
        assert_eq!(table.upstreams.len(), array.upstreams.len());
        for (a, b) in table.upstreams.iter().zip(array.upstreams.iter()) {
            assert_eq!(a.model_map, b.model_map);
            assert_eq!(a.id, b.id);
            assert_eq!(a.base_url, b.base_url);
        }
        let text = toml::to_string_pretty(&array).expect("serialize");
        let again: Config = toml::from_str(&text).expect("saved config must parse");
        assert_eq!(again.upstreams[1].model_map["alias-model"], "real-b");
    }

    /// The listen address and port must end up in a usable socket address, and
    /// an empty address must fall back to the loopback default.
    #[test]
    fn builds_the_listen_address() {
        let mut cfg = Config::default();
        assert_eq!(cfg.bind_address(), "127.0.0.1");
        assert_eq!(cfg.listen_addr(), "127.0.0.1:6688");

        cfg.bind = "0.0.0.0".into();
        cfg.port = 7000;
        assert_eq!(cfg.listen_addr(), "0.0.0.0:7000");

        // An IPv6 literal has to be bracketed.
        cfg.bind = "::1".into();
        assert_eq!(cfg.listen_addr(), "[::1]:7000");

        // An empty address means "use the default".
        cfg.bind = "  ".into();
        assert_eq!(cfg.bind_address(), "127.0.0.1");
    }

    #[test]
    fn validates_the_listen_address() {
        assert_eq!(validate_bind("").unwrap(), "127.0.0.1");
        assert_eq!(validate_bind(" 0.0.0.0 ").unwrap(), "0.0.0.0");
        assert!(validate_bind("127.0.0.1 6688").is_err());
        assert!(validate_bind("http://127.0.0.1").is_err());
        assert!(validate_bind("127.0.0.1/v1").is_err());
    }

    /// An API key typed into the GUI must survive the trip to the disk and
    /// back: it is encrypted with DPAPI on the way out and decrypted on the
    /// way in. A key that cannot be read again would look like an empty
    /// field in the editor.
    #[test]
    fn encrypts_and_decrypts_api_keys() {
        let enc = encrypt_secret("sk-test-123").expect("the key must be encryptable");
        assert!(enc.starts_with("enc:"), "unexpected format: {enc}");
        assert!(!enc.contains("sk-test-123"), "the key must not be stored in clear text");
        assert_eq!(
            decrypt_if_enc(&enc).expect("the key must be decryptable"),
            "sk-test-123"
        );
        // A plain value is passed through unchanged.
        assert_eq!(decrypt_if_enc("sk-plain").unwrap(), "sk-plain");
    }
}

/// Read only the interface language from the config file.
///
/// The full [`Config::load`] has side effects (it rewrites a broken file), so
/// the start-up code uses this read-only probe to speak the user's language
/// even before the configuration is loaded.
pub fn detect_language() -> Option<crate::i18n::Lang> {
    let path = config_path().ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let value: toml::Value = toml::from_str(&text).ok()?;
    let code = value.get("language")?.as_str()?;
    Some(crate::i18n::Lang::from_code(code))
}

pub fn config_path() -> Result<PathBuf> {
    let dir = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(dir.join(APP_NAME).join("config.toml"))
}

pub fn log_path() -> Result<PathBuf> {
    let dir = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(dir.join(APP_NAME).join("requests.log"))
}

/// A GUI program has no console, so startup problems are written to a file
/// the user can inspect.
pub fn startup_log_path() -> Result<PathBuf> {
    let dir = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(dir.join(APP_NAME).join("startup.log"))
}

pub fn append_startup_log(message: &str) {
    use std::io::Write;
    let Ok(path) = startup_log_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[{}] {message}", chrono_stamp());
    }
}

fn chrono_stamp() -> String {
    local_stamp()
}

/// Log a diagnostic line.
///
/// A release build has no console window, so everything goes to the startup
/// log; debug builds additionally print to stderr.
pub fn log_line(message: &str) {
    append_startup_log(message);
    #[cfg(debug_assertions)]
    eprintln!("{message}");
}

/// Local wall-clock time, `YYYY-MM-DD HH:MM:SS`. A GUI program has no console,
/// so the timestamps in the log files have to be human-readable.
#[cfg(windows)]
fn local_stamp() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    unsafe {
        GetLocalTime(&mut st);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

#[cfg(not(windows))]
fn local_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since the Unix epoch to a civil date (Howard Hinnant's algorithm).
#[cfg(not(windows))]
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// File-name friendly variant of [`local_stamp`], e.g. `20270102-014523`.
fn file_stamp() -> String {
    local_stamp().replace([':', ' '], "-")
}

fn short_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    // Mix in a per-process counter so two upstreams created in the same
    // clock tick can never share an id.
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("u{:x}{:x}", n ^ (n >> 17), seq)
}

#[cfg(windows)]
pub fn encrypt_secret(plain: &str) -> Result<String> {
    if plain.is_empty() {
        return Ok(String::new());
    }
    use base64::Engine;
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let mut blob = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &mut blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        anyhow::bail!("DPAPI 加密失败");
    }
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(out.pbData as HLOCAL) };
    Ok(format!("enc:{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

#[cfg(windows)]
pub fn decrypt_if_enc(value: &str) -> Result<String> {
    if !value.starts_with("enc:") {
        return Ok(value.to_string());
    }
    use base64::Engine;
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let raw = base64::engine::general_purpose::STANDARD
        .decode(&value[4..])
        .context("base64 解码失败")?;
    let mut blob = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
        pbData: raw.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &mut blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        anyhow::bail!("DPAPI 解密失败");
    }
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(out.pbData as HLOCAL) };
    String::from_utf8(bytes).context("DPAPI 结果非 UTF-8")
}

#[cfg(not(windows))]
pub fn encrypt_secret(plain: &str) -> Result<String> {
    Ok(plain.to_string())
}

#[cfg(not(windows))]
pub fn decrypt_if_enc(value: &str) -> Result<String> {
    Ok(value.to_string())
}

#[cfg(windows)]
pub fn set_auto_start(enable: bool) -> Result<()> {
    use windows_sys::Win32::System::Registry::{
        RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
    };
    let subkey: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Run"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        anyhow::bail!("打开自启动注册表项失败: {status}");
    }
    let name: Vec<u16> = APP_NAME.encode_utf16().chain(std::iter::once(0)).collect();
    if enable {
        let exe = std::env::current_exe()?;
        let value: Vec<u16> = format!("\"{}\"", exe.display())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let bytes = value.len() as u32 * 2;
        let res = unsafe {
            RegSetValueExW(hkey, name.as_ptr(), 0, REG_SZ, value.as_ptr() as *const u8, bytes)
        };
        unsafe { windows_sys::Win32::System::Registry::RegCloseKey(hkey) };
        if res != 0 {
            anyhow::bail!("写入自启动项失败: {res}");
        }
    } else {
        let res = unsafe { RegDeleteValueW(hkey, name.as_ptr()) };
        unsafe { windows_sys::Win32::System::Registry::RegCloseKey(hkey) };
        if res != 0 && res != 2 {
            anyhow::bail!("删除自启动项失败: {res}");
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_auto_start(_enable: bool) -> Result<()> {
    Ok(())
}
