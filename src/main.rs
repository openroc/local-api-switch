mod config;
mod proxy;
mod tray;

use anyhow::Result;
use tokio::sync::watch;

fn main() -> Result<()> {
    let config = config::Config::load()?;
    let state = proxy::ProxyState::new(config.clone())?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("las-proxy")
        .build()?;

    let proxy_state = state.clone();
    let proxy_handle = rt.spawn(async move {
        if let Err(e) = proxy::serve(proxy_state, shutdown_rx).await {
            eprintln!("[local-api-switch] 转发服务异常: {e:#}");
            std::process::exit(1);
        }
    });

    // Tray + egui config window run on the main thread (Win32 message loop requirement).
    let (tray_event_tx, tray_event_rx) = std::sync::mpsc::channel::<tray::Event>();
    tray::run(state, tray_event_tx,tray_event_rx)?;

    let _ = shutdown_tx.send(true);
    let _ = rt.block_on(proxy_handle);
    Ok(())
}
