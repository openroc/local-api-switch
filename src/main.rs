// A release build is a GUI program: it must not flash a console window.
// Debug builds keep stderr so `cargo run` remains useful.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod i18n;
mod probe;
mod proxy;
mod tray;
mod win;

use anyhow::Result;
use std::sync::Arc;
use tokio::sync::watch;

fn main() {
    if let Err(e) = run() {
        show_fatal(
            &crate::t!("local-api-switch 启动失败", "local-api-switch failed to start"),
            &format!("{e:#}"),
        );
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // The interface language is read before anything else, so even the
    // "already running" dialog speaks the user's language.
    if let Some(lang) = config::detect_language() {
        i18n::set_lang(lang);
    }

    // Only one instance may own the port / the tray icon.
    let _instance = single_instance()?;

    let (cfg, warning) = config::Config::load();
    let state: Arc<proxy::ProxyState> = proxy::ProxyState::new(cfg)?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("las-proxy")
        .build()?;

    let proxy_state = state.clone();
    let proxy_handle = rt.spawn(async move {
        if let Err(e) = proxy::serve(proxy_state, shutdown_rx).await {
            // The tray program has no console: tell the user instead of
            // failing silently.
            show_fatal(
                &crate::t!("转发服务异常退出", "The forwarder stopped unexpectedly"),
                &format!("{e:#}"),
            );
        }
    });

    // Tray + egui config window run on the main thread (Win32 message loop requirement).
    // The runtime handle travels with it: the connectivity test runs as a task
    // on the proxy runtime, so the interface never blocks.
    let tray_result = tray::run(state, warning, rt.handle().clone());

    let _ = shutdown_tx.send(true);
    let _ = rt.block_on(proxy_handle);
    tray_result
}

/// Keep a named mutex for the lifetime of the process. Returns `None` when
/// another instance is already running.
fn single_instance() -> Result<Option<SingleInstance>> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let name: Vec<u16> = r"Local\local-api-switch-single-instance"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
        if handle.is_null() {
            anyhow::bail!(crate::tf!(
                "无法创建单实例互斥体: {}",
                "Cannot create the single-instance mutex: {}",
                unsafe { GetLastError() }
            ));
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            show_info(
                &crate::t!("local-api-switch 已在运行", "local-api-switch is already running"),
                crate::t!(
                    "程序已经在运行，托盘图标位于系统托盘（右下角）。\n如需查看配置，请点击托盘图标或右键菜单里的「设置…」。",
                    "The program is already running; its tray icon is in the system tray (bottom right).\nClick the tray icon or use \"Settings...\" in the right-click menu to see the configuration."
                ),
            );
            std::process::exit(0);
        }
        Ok(Some(SingleInstance { handle }))
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

#[cfg(windows)]
struct SingleInstance {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
    }
}

#[cfg(windows)]
fn show_fatal(title: &str, message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_OK,
    };
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let m: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    config::log_line(&format!("{title}: {message}"));
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            m.as_ptr(),
            t.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(windows)]
fn show_info(title: &str, message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONINFORMATION, MB_OK,
    };
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let m: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    config::log_line(&format!("{title}: {message}"));
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            m.as_ptr(),
            t.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

#[cfg(not(windows))]
fn show_fatal(title: &str, message: &str) {
    config::log_line(&format!("{title}: {message}"));
}

#[cfg(not(windows))]
fn show_info(title: &str, message: &str) {
    config::log_line(&format!("{title}: {message}"));
}
