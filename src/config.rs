use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub const APP_NAME: &str = "local-api-switch";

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
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Optional per-upstream model name map: alias seen by client -> real model name.
    #[serde(default)]
    pub model_map: HashMap<String, String>,
    /// Request timeout in seconds (0 = no timeout).
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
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
}

fn default_port() -> u16 {
    6688
}
fn default_bind() -> String {
    "127.0.0.1".into()
}
fn default_true() -> bool {
    true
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
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = config_path()?;
        if !path.exists() {
            let cfg = Config::default();
            cfg.save()?;
            return Ok(cfg);
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("读取配置失败: {}", path.display()))?;
        let mut cfg: Config = toml::from_str(&text)
            .with_context(|| format!("解析配置失败: {}", path.display()))?;
        if cfg.active_id.is_empty() || !cfg.upstreams.iter().any(|u| u.id == cfg.active_id) {
            cfg.active_id = cfg.upstreams.first().map(|u| u.id.clone()).unwrap_or_default();
        }
        Ok(cfg)
    }

    pub fn save(&self) -> Result<()> {
        let path = config_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)?;
        std::fs::write(&path, text.as_bytes())?;
        Ok(())
    }

    pub fn active(&self) -> Option<&Upstream> {
        self.upstreams.iter().find(|u| u.id == self.active_id)
    }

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

fn short_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    format!("u{:x}", n ^ (n >> 17))
}

#[cfg(windows)]
pub fn encrypt_secret(plain: &str) -> Result<String> {
    if plain.is_empty() || plain.starts_with("enc:") {
        return Ok(plain.to_string());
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
