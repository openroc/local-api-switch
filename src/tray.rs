use crate::config::{set_auto_start, Config, Upstream};
use crate::i18n::Lang;
use crate::proxy::ProxyState;
use anyhow::Result;
use eframe::egui;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc::{channel, Receiver}, Arc, Mutex};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub const MENU_SETTINGS: &str = "settings";
pub const MENU_QUIT: &str = "quit";
pub const MENU_AUTOSTART: &str = "autostart";
pub const MENU_PREFIX: &str = "upstream::";
pub const MENU_LANG_PREFIX: &str = "lang::";

/// Events coming from the tray icon / tray menu.
///
/// `muda` and `tray-icon` stop feeding their own `receiver()` channels as soon
/// as an event handler is installed, so every event is funnelled through this
/// private channel and picked up by the egui event loop.
enum UiEvent {
    Menu(String),
    TrayClick,
    /// The result of a connectivity test, reported by the runtime task that
    /// performed it.
    Probe {
        upstream_id: String,
        outcome: crate::probe::ProbeOutcome,
    },
    /// The model list of one upstream, reported by the request that fetched it.
    /// Kept apart from `Probe`: the settings window only needs the ids, and the
    /// connectivity test shows the latency and the status.
    Models {
        upstream_id: String,
        models: Result<Vec<String>, String>,
    },
}

/// The state of the connectivity test that belongs to one upstream.
#[derive(Debug, Clone)]
struct ProbeUi {
    /// The upstream the test was started for.
    upstream_id: String,
    /// A test is still running.
    running: bool,
    /// The answer of the finished test.
    outcome: Option<crate::probe::ProbeOutcome>,
}

/// The model list of the upstream that is being edited, or why it failed.
///
/// It comes from the upstream itself (`GET /models`), so the settings window
/// offers what the upstream really has instead of a hand-written list.
#[derive(Debug, Clone)]
struct ModelsUi {
    /// The upstream the list was fetched for.
    upstream_id: String,
    /// The request is still running.
    running: bool,
    /// The model ids of the answer.
    models: Vec<String>,
    /// Why the list could not be fetched.
    error: Option<String>,
}

/// Ready-made upstream templates: (Chinese name, English name, base URL,
/// auth header, auth prefix).
///
/// The name is shown in the interface language in use, so both variants are
/// kept; the URL and the auth settings are language independent.
const PRESETS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "One API",
        "One API",
        "https://your-one-api-host/v1",
        "Authorization",
        "Bearer ",
    ),
    (
        "AMD (aimlapi)",
        "AMD (aimlapi)",
        "https://api.aimlapi.com/v1",
        "Authorization",
        "Bearer ",
    ),
    (
        "OpenAI 兼容通用",
        "Generic OpenAI-compatible",
        "https://api.openai.com/v1",
        "Authorization",
        "Bearer ",
    ),
];

/// Name of a preset in the given language.
fn preset_name(index: usize, lang: Lang) -> &'static str {
    let Some((zh, en, ..)) = PRESETS.get(index.min(PRESETS.len() - 1)) else {
        return "";
    };
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

/// System fonts that cover CJK, in priority order (file name, face index).
///
/// egui's bundled fonts only contain Latin glyphs, so without one of these the
/// Chinese UI is rendered as empty boxes.
const CJK_FONT_CANDIDATES: &[(&str, u32)] = &[
    ("msyh.ttc", 0),          // 微软雅黑
    ("NotoSansSC-VF.ttf", 0), // Noto Sans SC
    ("simhei.ttf", 0),        // 黑体
    ("Deng.ttf", 0),          // 等线
    ("simsun.ttc", 0),        // 宋体
];

/// Install a CJK-capable system font as a fallback for the built-in fonts.
///
/// The font is appended to the family chains, so Latin text keeps its original
/// look and only characters the bundled fonts lack fall back to it.
fn install_cjk_font(ctx: &egui::Context) -> Option<String> {
    let fonts_dir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("Fonts");
    for (file, index) in CJK_FONT_CANDIDATES {
        let path = fonts_dir.join(file);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let name = format!("cjk-{file}");
        let data = egui::FontData::from_blob(std::sync::Arc::new(bytes), *index);
        let mut defs = ctx.fonts(|f| f.definitions().clone());
        defs.font_data.insert(name.clone(), std::sync::Arc::new(data));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            defs.families.entry(family).or_default().push(name.clone());
        }
        ctx.set_fonts(defs);
        // Prove that the font really works instead of assuming it.
        let has_cjk = ctx.fonts_mut(|f| {
            let id = egui::FontId::proportional(12.0);
            f.has_glyph(&id, '设') && f.has_glyph(&id, '转')
        });
        if has_cjk {
            return Some(file.to_string());
        }
        crate::config::log_line(&crate::tf!(
            "字体 {file} 已载入但缺少中文字形，尝试下一个候选字体",
            "Font {file} was loaded but has no CJK glyphs, trying the next candidate"
        ));
        // Drop the useless font again so it does not pile up in the chain.
        let mut defs = ctx.fonts(|f| f.definitions().clone());
        defs.font_data.remove(&name);
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            if let Some(chain) = defs.families.get_mut(&family) {
                chain.retain(|f| f != &name);
            }
        }
        ctx.set_fonts(defs);
    }
    None
}

/// What a tray-menu id means.
///
/// The mapping is kept out of the egui event loop on purpose: it is the part
/// that decides which upstream a click selects, so it must be testable
/// without a GUI.
#[derive(Debug, Clone, PartialEq)]
enum MenuAction {
    SelectUpstream(String),
    OpenSettings,
    ToggleAutostart,
    SetLang(Lang),
    Quit,
}

/// Translate a muda menu id into an action.
///
/// Unknown ids are rejected instead of being treated as "select upstream",
/// so a foreign or malformed event can never switch the active upstream.
fn parse_menu_action(id: &str) -> Option<MenuAction> {
    if let Some(upstream_id) = id.strip_prefix(MENU_PREFIX) {
        if upstream_id.is_empty() {
            return None;
        }
        return Some(MenuAction::SelectUpstream(upstream_id.to_string()));
    }
    if let Some(code) = id.strip_prefix(MENU_LANG_PREFIX) {
        return match code {
            "zh" => Some(MenuAction::SetLang(Lang::Zh)),
            "en" => Some(MenuAction::SetLang(Lang::En)),
            _ => None,
        };
    }
    match id {
        MENU_SETTINGS => Some(MenuAction::OpenSettings),
        MENU_AUTOSTART => Some(MenuAction::ToggleAutostart),
        MENU_QUIT => Some(MenuAction::Quit),
        _ => None,
    }
}

/// Title of the settings window in the current language.
fn window_title() -> &'static str {
    crate::t!("API 转发层设置", "API Forwarder Settings")
}

struct TrayApp {
    state: Arc<ProxyState>,
    rx: Receiver<UiEvent>,
    /// Used to report the result of a connectivity test back to the UI thread.
    tx: std::sync::mpsc::Sender<UiEvent>,
    /// The runtime of the proxy: the connectivity test runs on it, so the
    /// interface stays responsive while a slow upstream is contacted.
    /// `None` in the headless tests, where no runtime exists.
    runtime: Option<tokio::runtime::Handle>,
    /// The connectivity test of the upstream that is being edited.
    probe: Option<ProbeUi>,
    tray: Option<TrayIcon>,
    ctx: Option<egui::Context>,
    menu: Option<Menu>,
    error: Option<String>,
    notice: Option<String>,
    selected: usize,
    /// Editable copy of the configuration. API keys are kept in plain text in
    /// memory (and encrypted with DPAPI only when written to disk).
    draft: Vec<Upstream>,
    draft_active_id: String,
    draft_port: u16,
    /// Editable listen address of the local forwarder.
    draft_bind: String,
    draft_autostart: bool,
    headers_text: String,
    models_text: String,
    /// Whether the API key is shown in clear text. Masked input is easy to
    /// mistake for a field that refuses input, so the mask can be lifted.
    show_key: bool,
    preset_idx: usize,
    /// Set once the user asked for a real shutdown; the window close request
    /// is then honoured instead of being turned into "hide to tray".
    quitting: bool,
    /// Set once the settings window was opened on purpose. Until then the
    /// window must stay in the tray: eframe shows the window after the first
    /// frame regardless of `with_visible(false)`.
    window_shown: bool,
    /// Set when the window was asked to come back. The Win32 restore runs in
    /// the next frame, because `egui` only tells `winit` to show the window at
    /// the end of the current frame, and `SW_SHOW` does not undo a minimized
    /// window.
    pending_restore: bool,
    /// Set by the tray thread when it brought the window back on its own.
    ///
    /// A minimized window gets no `WM_PAINT` from Windows, so the egui loop
    /// can be asleep exactly when the user asks for the window. The tray
    /// thread therefore shows the window itself and raises this flag, so the
    /// egui loop knows that the window is on screen and does not hide it
    /// again.
    open_requested: Arc<AtomicBool>,
    /// The model list of the upstream in the editor, fetched from that upstream.
    models_ui: Option<ModelsUi>,
    /// The room that was left below the model list in the last frame.
    ///
    /// The number is kept so that a test can see that the room does not grow
    /// when the page is scrolled.
    model_room: f32,
    /// The box of the model list in the last frame.
    ///
    /// The box is kept so that a test can see that the list reaches the bottom
    /// of the window.
    model_list_rect: egui::Rect,
}

pub fn run(
    state: Arc<ProxyState>,
    start_warning: Option<String>,
    runtime: tokio::runtime::Handle,
) -> Result<()> {
    let (tx, rx) = channel::<UiEvent>();
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
    let open_requested = Arc::new(AtomicBool::new(false));

    {
        let tx = tx.clone();
        let slot = ctx_slot.clone();
        let open_requested = open_requested.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |ev| {
            // "Settings..." has to bring the window back on its own: a
            // minimized window gets no `WM_PAINT` from Windows, so the egui
            // loop can be asleep at this very moment.
            if parse_menu_action(&ev.id.0) == Some(MenuAction::OpenSettings) {
                show_window_now(&open_requested);
            }
            let _ = tx.send(UiEvent::Menu(ev.id.0.clone()));
            wake(&slot);
        })));
    }
    {
        let tx = tx.clone();
        let slot = ctx_slot.clone();
        let open_requested = open_requested.clone();
        TrayIconEvent::set_event_handler(Some(move |ev| {
            if let TrayIconEvent::Click { button, button_state, .. } = ev {
                if button == MouseButton::Left && button_state == MouseButtonState::Down {
                    show_window_now(&open_requested);
                    let _ = tx.send(UiEvent::TrayClick);
                }
            }
            wake(&slot);
        }));
    }
    // The channel stays alive: the tray handlers and the settings window both
    // hold a sender, so the receiver never sees a disconnect.

    let cfg = state.config.read().clone();
    let icon = make_icon();
    let menu = build_menu(&cfg);
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_icon(icon)
        .with_tooltip(format!(
            "local-api-switch · {} · {}",
            active_name(&cfg),
            cfg.listen_addr()
        ))
        .with_menu_on_left_click(false)
        .build()?;

    let headers_text = kv_to_text(&cfg.upstreams.first().map(|u| u.headers.clone()).unwrap_or_default());
    let models_text = kv_to_text(&cfg.upstreams.first().map(|u| u.model_map.clone()).unwrap_or_default());
    let mut app = TrayApp {
        draft: cfg.upstreams.clone(),
        draft_active_id: cfg.active_id.clone(),
        draft_port: cfg.port,
        draft_bind: cfg.bind.clone(),
        draft_autostart: cfg.auto_start,
        selected: 0,
        state,
        rx,
        tx: tx.clone(),
        runtime: Some(runtime),
        probe: None,
        tray: Some(tray),
        ctx: None,
        menu: Some(menu),
        error: start_warning,
        notice: None,
        headers_text,
        models_text,
        show_key: false,
        preset_idx: 0,
        quitting: false,
        window_shown: false,
        pending_restore: false,
        open_requested,
        models_ui: None,
        model_room: 0.0,
        model_list_rect: egui::Rect::NOTHING,
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([980.0, 720.0])
        .with_title(window_title())
        .with_visible(false)
        .with_taskbar(false);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let slot = ctx_slot.clone();
    eframe::run_native(
        window_title(),
        options,
        Box::new(move |cc| {
            app.ctx = Some(cc.egui_ctx.clone());
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(cc.egui_ctx.clone());
            }
            match install_cjk_font(&cc.egui_ctx) {
                Some(file) => crate::config::log_line(&crate::tf!(
                    "中文字体已载入: {file}",
                    "CJK font loaded: {file}"
                )),
                None => crate::config::log_line(crate::t!(
                    "未找到可用的中文字体，界面中的中文可能显示为方块",
                    "No usable CJK font found, Chinese text may show up as boxes"
                )),
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

/// Wake the egui loop so a tray event is processed without waiting for the
/// next scheduled repaint.
fn wake(slot: &Arc<Mutex<Option<egui::Context>>>) {
    if let Ok(guard) = slot.lock() {
        if let Some(ctx) = guard.as_ref() {
            ctx.request_repaint();
        }
    }
}

/// Bring the settings window back, from the tray thread.
///
/// A minimized window gets no `WM_PAINT` from Windows, so the egui loop may
/// be asleep when the user asks for the window: the tray thread therefore
/// shows the window itself instead of waiting for the next frame. The flag
/// tells the egui loop that the window is on screen, so it does not hide it
/// again.
fn show_window_now(open_requested: &AtomicBool) {
    open_requested.store(true, Ordering::Release);
    let title = window_title();
    match crate::win::show(title) {
        Some(hwnd) => crate::config::log_line(&crate::tf!(
            "托盘：窗口已立即显示（hwnd=0x{hwnd:x}）",
            "Tray: the window was shown right away (hwnd=0x{hwnd:x})"
        )),
        None => crate::config::log_line(crate::t!(
            "托盘：没有找到设置窗口",
            "Tray: the settings window was not found"
        )),
    }
}

/// The tray icon: the artwork that ships with the program, decoded at
/// runtime so the executable stays a single file.
fn make_icon() -> Icon {
    const TRAY_PNG: &[u8] = include_bytes!("../assets/icon-32.png");
    icon_from_png(TRAY_PNG).unwrap_or_else(fallback_icon)
}

/// Decode an embedded PNG into a tray icon.
fn icon_from_png(data: &[u8]) -> Option<Icon> {
    let img = image::load_from_memory(data).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Icon::from_rgba(rgba.into_raw(), w, h).ok()
}

/// The window icon of the settings window.
fn window_icon() -> Option<egui::IconData> {
    const WINDOW_PNG: &[u8] = include_bytes!("../assets/icon.png");
    let img = image::load_from_memory(WINDOW_PNG).ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(egui::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}

/// A plain badge, used only when the embedded artwork cannot be decoded.
fn fallback_icon() -> Icon {
    let size = 32u32;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let border = x < 3 || y < 3 || x >= size - 3 || y >= size - 3;
            let slash = (x as i32 - y as i32).abs() < 4 && x > 6 && x < 26 && y > 6 && y < 26;
            let (r, g, b, a) = if border {
                (28, 110, 220, 255)
            } else if slash {
                (235, 245, 255, 255)
            } else {
                (20, 60, 130, 255)
            };
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }
    Icon::from_rgba(rgba, size, size).expect("内置托盘图标")
}

fn build_menu(cfg: &Config) -> Menu {
    let menu = Menu::new();
    if cfg.upstreams.is_empty() {
        let _ = menu.append(&MenuItem::new(
            crate::t!(
                "(未配置上游，点「设置」添加)",
                "(No upstream configured - use \"Settings...\" to add one)"
            ),
            true,
            None,
        ));
    } else {
        let submenu = Submenu::new(crate::t!("选择上游", "Select upstream"), true);
        for u in &cfg.upstreams {
            let item = CheckMenuItem::builder()
                .id(MenuId::new(format!("{}{}", MENU_PREFIX, u.id)))
                .text(u.name.as_str())
                .checked(u.id == cfg.active_id)
                .build();
            let _ = submenu.append(&item);
        }
        let _ = menu.append(&submenu);
    }
    let _ = menu.append(&MenuItem::with_id(
        MENU_SETTINGS,
        crate::t!("设置…", "Settings..."),
        true,
        None,
    ));
    let autostart = CheckMenuItem::builder()
        .id(MenuId::new(MENU_AUTOSTART))
        .text(crate::t!("开机自启", "Start at login"))
        .checked(cfg.auto_start)
        .build();
    let _ = menu.append(&autostart);

    // Language submenu: switching is applied immediately and persisted.
    let lang_menu = Submenu::new(crate::t!("语言", "Language"), true);
    for lang in [Lang::Zh, Lang::En] {
        let item = CheckMenuItem::builder()
            .id(MenuId::new(format!("{}{}", MENU_LANG_PREFIX, lang.code())))
            .text(lang.self_name())
            .checked(crate::i18n::lang() == lang)
            .build();
        let _ = lang_menu.append(&item);
    }
    let _ = menu.append(&lang_menu);

    let _ = menu.append(&MenuItem::with_id(
        MENU_QUIT,
        crate::t!("退出", "Quit"),
        true,
        None,
    ));
    menu
}

fn kv_to_text(map: &HashMap<String, String>) -> String {
    let mut lines: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
    lines.sort();
    lines.join("\n")
}

fn text_to_kv(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() || l.starts_with('#') { return None; }
            let (k, v) = l.split_once('=')?;
            let k = k.trim();
            if k.is_empty() { return None; }
            Some((k.to_string(), v.trim().to_string()))
        })
        .collect()
}

/// The alias (left hand side) of one line of the alias text.
///
/// A line without `=` is read as a lone alias, so a stray line still tells
/// which alias is on it.
fn alias_of_line(line: &str) -> &str {
    line.trim().split('=').next().unwrap_or_default().trim()
}

/// Add or drop one line of the alias text: `model=model`.
///
/// The picked model only gets an alias - a model that is not in the list keeps
/// being passed through unchanged, so picking is not a whitelist. Taking a
/// model away again only removes its own line; the lines of the other models
/// keep their order.
fn toggle_alias(models_text: &str, model: &str) -> String {
    if models_text.lines().any(|l| alias_of_line(l) == model) {
        let kept: Vec<&str> = models_text
            .lines()
            .filter(|l| alias_of_line(l) != model)
            .collect();
        return if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
    }
    let line = format!("{model}={model}");
    if models_text.trim().is_empty() {
        return format!("{line}\n");
    }
    let mut out = String::from(models_text);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&line);
    out.push('\n');
    out
}

/// The name of the API that is in use right now.
///
/// The tooltip of the tray icon shows it: the question the mouse is asked most
/// often is which upstream the forwarder talks to.
fn active_name(cfg: &Config) -> String {
    cfg.active()
        .map(|u| u.name.clone())
        .unwrap_or_else(|| crate::t!("没有上游", "no upstream").to_string())
}

impl TrayApp {
    fn sync_from_config(&mut self) {
        let cfg = self.state.config.read().clone();
        self.draft_active_id = cfg.active_id.clone();
        self.draft = cfg.upstreams.clone();
        self.draft_port = cfg.port;
        self.draft_bind = cfg.bind.clone();
        self.draft_autostart = cfg.auto_start;
        if self.selected >= self.draft.len() {
            self.selected = self.draft.len().saturating_sub(1);
        }
        self.load_editor();
        self.refresh_menu(&cfg);
    }

    fn load_editor(&mut self) {
        // The model list belongs to the upstream in the editor: another
        // upstream means another list, fetched with its own credentials. The
        // list of the same upstream survives a reload of the window.
        let fetched_for = self.models_ui.as_ref().map(|m| m.upstream_id.clone());
        if let Some(u) = self.draft.get(self.selected) {
            if fetched_for.as_deref() != Some(u.id.as_str()) {
                self.models_ui = None;
            }
        } else {
            self.models_ui = None;
        }
        if let Some(u) = self.draft.get(self.selected) {
            self.headers_text = kv_to_text(&u.headers);
            self.models_text = kv_to_text(&u.model_map);
        } else {
            self.headers_text.clear();
            self.models_text.clear();
        }
        // The model list of this upstream is fetched as soon as the window
        // shows it, so the settings page offers the models without a click.
        self.fetch_models(false);
    }

    fn save_editor(&mut self) {
        if let Some(u) = self.draft.get_mut(self.selected) {
            u.headers = text_to_kv(&self.headers_text);
            u.model_map = text_to_kv(&self.models_text);
        }
    }

    fn refresh_menu(&mut self, cfg: &Config) {
        let menu = build_menu(cfg);
        if let Some(tray) = &self.tray {
            let _ = tray.set_menu(Some(Box::new(menu.clone())));
            // The window may be sitting in the tray: then the tooltip says so.
            let tooltip = if self.window_shown {
                self.tooltip_text()
            } else {
                self.hidden_tooltip_text()
            };
            let _ = tray.set_tooltip(Some(tooltip));
        }
        self.menu = Some(menu);
    }

    /// The text that the tray icon shows when the mouse rests on it.
    ///
    /// It names the API that is in use right now - that is the question the
    /// mouse is asked most often - and where the forwarder listens. While the
    /// settings window sits in the tray it says so: the window itself is gone
    /// after the close button was used, so there is nowhere else to explain it.
    fn tooltip_text(&self) -> String {
        let bound = self
            .state
            .status
            .read()
            .bound
            .map(|a| a.to_string())
            .unwrap_or_else(|| self.state.config.read().listen_addr());
        format!("local-api-switch · {} · {bound}", active_name(&self.state.config.read()))
    }

    /// The tooltip of a window that was closed to the tray.
    fn hidden_tooltip_text(&self) -> String {
        format!(
            "local-api-switch · {} · {}",
            active_name(&self.state.config.read()),
            crate::t!(
                "设置窗口已隐藏到托盘，点击图标可重新打开",
                "the settings window is in the tray, click the icon to open it again"
            )
        )
    }

    /// Write a new tooltip to the tray icon.
    fn set_tooltip(&self, text: String) {
        if let Some(tray) = &self.tray {
            let _ = tray.set_tooltip(Some(text));
        }
    }

    fn show_window(&mut self) {
        self.window_shown = true;
        self.set_tooltip(self.tooltip_text());
        // The restore itself happens in the next frame: `egui` only passes the
        // "show" command to `winit` at the end of this frame, and a window that
        // was minimized stays minimized under `SW_SHOW`.
        self.pending_restore = true;
        if let Some(ctx) = &self.ctx {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            // Make sure the frame that restores the window really happens.
            ctx.request_repaint();
        }
    }

    /// Bring the settings window back in front of the user.
    ///
    /// Windows keeps a minimized window minimized when it is only told to
    /// become visible, and this window has no task bar button, so a minimized
    /// window would be unreachable. Win32 restores it directly.
    fn restore_window(&mut self) {
        if !self.pending_restore {
            return;
        }
        self.pending_restore = false;
        let title = window_title();
        match crate::win::show(title) {
            Some(hwnd) => crate::config::log_line(&crate::tf!(
                "窗口已显示：hwnd=0x{hwnd:x}",
                "Window shown: hwnd=0x{hwnd:x}"
            )),
            None => crate::config::log_line(crate::t!(
                "窗口已请求显示，但没有找到窗口句柄",
                "The window was asked to show, but no window handle was found"
            )),
        }
    }

    /// Take over the "the tray brought the window back" signal.
    ///
    /// The tray thread shows the window itself, because a minimized window
    /// gets no `WM_PAINT` from Windows and the egui loop can be asleep at
    /// exactly the moment the user asks for the window. The egui loop has to
    /// learn about it, otherwise it hides the window again in the same frame.
    fn take_open_request(&mut self) -> bool {
        if !self.open_requested.swap(false, Ordering::AcqRel) {
            return false;
        }
        self.window_shown = true;
        self.set_tooltip(self.tooltip_text());
        true
    }

    /// Keep the settings window out of sight until the user asks for it.
    ///
    /// eframe creates the window hidden but shows it after the first painted
    /// frame (`post_rendering` calls `window.set_visible(true)`), so
    /// `with_visible(false)` alone is not enough for a tray-only app.
    ///
    /// The visibility of the root viewport is not reported back through
    /// `ViewportInfo`, so the command is sent unconditionally instead of
    /// guessing from the input state.
    fn keep_hidden_until_opened(&mut self, ctx: &egui::Context) {
        if self.window_shown || self.quitting {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    /// Turn a window-close request into "hide to tray" unless the user asked
    /// for a real shutdown.
    ///
    /// The request is handled in one place only, in the frame logic: the same
    /// request used to be handled twice per frame, once here and once while
    /// drawing, which made the behaviour hard to follow.
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.quitting {
            return;
        }
        let requested = ctx.input(|i| i.viewport().close_requested());
        if !requested {
            return;
        }
        let title = window_title();
        let state = crate::win::describe(title).unwrap_or_default();
        crate::config::log_line(&crate::tf!(
            "窗口收到关闭请求：隐藏到托盘（{state}）",
            "Window close requested: hiding to the tray ({state})"
        ));

        // Keep the window alive: the app stays in the tray.
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        // And make sure it really disappears, even if the command above is
        // lost somewhere between `egui` and `winit`.
        crate::win::hide(title);

        self.window_shown = false;
        self.pending_restore = false;
        self.set_tooltip(self.hidden_tooltip_text());
        self.notice = Some(crate::t!(
            "窗口已隐藏到托盘（托盘图标可再次打开，菜单「退出」可彻底关闭）",
            "The window was hidden to the tray (click the tray icon to reopen it, \"Quit\" in the menu closes it for good)"
        ).into());
    }

    fn save_draft(&mut self) {
        match self.try_save_draft() {
            Ok(warning) => {
                self.error = warning;
                self.notice = Some(crate::t!("已保存，转发层已生效", "Saved, the forwarder is up to date").into());
            }
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                self.notice = None;
            }
        }
    }

    /// Build the configuration that the editor produces.
    ///
    /// The edited upstream (its base URL and API key) must end up here
    /// unchanged, otherwise the GUI would silently drop what was typed.
    fn draft_config(&self, bind: String) -> Config {
        let mut cfg = Config {
            port: self.draft_port,
            bind,
            upstreams: self.draft.clone(),
            active_id: self.draft_active_id.clone(),
            auto_start: self.draft_autostart,
            log_requests: self.state.config.read().log_requests,
            language: self.state.config.read().language.clone(),
        };
        if cfg.active_id.is_empty() || !cfg.upstreams.iter().any(|u| u.id == cfg.active_id) {
            cfg.active_id = cfg.upstreams.first().map(|u| u.id.clone()).unwrap_or_default();
        }
        cfg
    }

    /// Persist the draft. Returns `Ok(Some(warning))` when the configuration was
    /// saved but a side task (boot autostart) failed.
    fn try_save_draft(&mut self) -> Result<Option<String>> {
        self.save_editor();
        // The listen address is validated before anything is written, so a
        // typo cannot break the listener.
        let bind = match crate::config::validate_bind(&self.draft_bind) {
            Ok(v) => v,
            Err(msg) => {
                self.notice = None;
                return Err(anyhow::anyhow!(msg));
            }
        };
        let mut cfg = self.draft_config(bind.clone());
        // A failing autostart toggle must not block the upstream configuration.
        let mut warning = None;
        if let Err(e) = set_auto_start(cfg.auto_start) {
            warning = Some(crate::tf!(
                "开机自启设置失败（上游配置已正常保存）: {e:#}",
                "Could not change the start-at-login setting (the upstream configuration was saved): {e:#}"
            ));
            cfg.auto_start = self.state.config.read().auto_start;
        }
        cfg.save()?;
        *self.state.config.write() = cfg.clone();
        self.draft = cfg.upstreams.clone();
        self.draft_active_id = cfg.active_id.clone();
        self.draft_bind = cfg.bind.clone();
        self.draft_autostart = cfg.auto_start;
        // The listener may have to move to another port.
        self.state.bump_version();
        self.refresh_menu(&cfg);
        Ok(warning)
    }

    fn switch_to(&mut self, id: &str) {
        let cfg = {
            let mut guard = self.state.config.write();
            if !guard.upstreams.iter().any(|u| u.id == id) {
                return;
            }
            guard.active_id = id.to_string();
            guard.clone()
        };
        let name = cfg
            .upstreams
            .iter()
            .find(|u| u.id == id)
            .map(|u| u.name.clone())
            .unwrap_or_default();
        if let Err(e) = cfg.save() {
            self.error = Some(crate::tf!("保存选择失败: {e:#}", "Could not save the selection: {e:#}"));
            return;
        }
        self.refresh_menu(&cfg);
        self.draft_active_id = id.to_string();
        self.error = None;
        self.notice = Some(crate::tf!("已切换到上游：{name}", "Switched to upstream: {name}").into());
    }

    fn toggle_autostart(&mut self) {
        let current = self.state.config.read().auto_start;
        let next = !current;
        if let Err(e) = set_auto_start(next) {
            self.error = Some(crate::tf!(
                "设置开机自启失败: {e:#}",
                "Could not set start-at-login: {e:#}"
            ));
            return;
        }
        let cfg = {
            let mut guard = self.state.config.write();
            guard.auto_start = next;
            guard.clone()
        };
        if let Err(e) = cfg.save() {
            self.error = Some(crate::tf!(
                "保存自启状态失败: {e:#}",
                "Could not save the start-at-login state: {e:#}"
            ));
            return;
        }
        self.draft_autostart = next;
        self.refresh_menu(&cfg);
        self.error = None;
        self.notice = Some(if next {
            crate::t!("已开启开机自启", "Start at login is now enabled").into()
        } else {
            crate::t!("已关闭开机自启", "Start at login is now disabled").into()
        });
    }

    /// Switch the interface language: apply it at once, persist it and rebuild
    /// the tray menu and the window title in the new language.
    fn apply_language(&mut self, lang: Lang) {
        let changed = crate::i18n::lang() != lang;
        crate::i18n::set_lang(lang);
        let mut cfg = self.state.config.read().clone();
        cfg.language = lang.code().to_string();
        let saved = cfg.save();
        *self.state.config.write() = cfg.clone();
        self.refresh_menu(&cfg);
        if let Some(ctx) = &self.ctx {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(window_title().to_string()));
            ctx.request_repaint();
        }
        match saved {
            Ok(()) => {
                self.error = None;
                self.notice = Some(if changed {
                    crate::tf!(
                        "界面语言已切换为 {}",
                        "The interface language was switched to {}",
                        lang.self_name()
                    )
                    .into()
                } else {
                    crate::tf!(
                        "界面语言：{}",
                        "Interface language: {}",
                        lang.self_name()
                    )
                    .into()
                });
            }
            Err(e) => {
                self.error = Some(crate::tf!(
                    "界面语言已切换，但保存失败: {e:#}",
                    "The interface language was switched, but saving failed: {e:#}"
                ));
                self.notice = None;
            }
        }
    }

    /// Test the connectivity to the upstream that is being edited.
    ///
    /// The test uses the values that are in the editor right now - not the
    /// saved configuration - so a URL or a key can be checked before it is
    /// saved. The request runs on the proxy runtime, so the window keeps
    /// responding while a slow upstream is contacted.
    fn start_probe(&mut self) {
        let Some(upstream) = self.draft.get(self.selected) else {
            return;
        };
        let mut upstream = upstream.clone();
        // The extra headers live in a text buffer, not in the draft yet.
        upstream.headers = text_to_kv(&self.headers_text);
        let upstream_id = upstream.id.clone();

        let Some(runtime) = self.runtime.clone() else {
            self.probe = Some(ProbeUi {
                upstream_id,
                running: false,
                outcome: Some(crate::probe::ProbeOutcome::failed(
                    crate::probe::ProbeKind::Unreachable,
                    "",
                    crate::t!(
                        "测试不可用：没有可用的运行时",
                        "The test is not available: no runtime"
                    )
                    .into(),
                )),
            });
            return;
        };

        let client = self.state.client.clone();
        let tx = self.tx.clone();
        self.probe = Some(ProbeUi {
            upstream_id: upstream_id.clone(),
            running: true,
            outcome: None,
        });
        runtime.spawn(async move {
            let outcome = crate::probe::probe(&client, &upstream).await;
            let _ = tx.send(UiEvent::Probe {
                upstream_id,
                outcome,
            });
        });
    }

    /// Ask the upstream for its model list.
    ///
    /// The request is the very same one as the connectivity test: a
    /// `GET {base}/models` with the headers of the editor, so the list
    /// describes the configuration the user is looking at right now. It runs
    /// on the proxy runtime, so the window keeps responding.
    ///
    /// The model list is only asked for once per upstream: the button in the
    /// editor fetches it again when it was already shown, and switching the
    /// editor to another upstream fetches its own list.
    fn fetch_models(&mut self, force: bool) {
        let Some(upstream) = self.draft.get(self.selected) else {
            return;
        };
        let upstream_id = upstream.id.clone();
        if let Some(ui) = &self.models_ui {
            if ui.upstream_id == upstream_id && (ui.running || !force) {
                return;
            }
        }
        let mut upstream = upstream.clone();
        // The extra headers live in a text buffer, not in the draft yet.
        upstream.headers = text_to_kv(&self.headers_text);

        let Some(runtime) = self.runtime.clone() else {
            self.models_ui = Some(ModelsUi {
                upstream_id,
                running: false,
                models: Vec::new(),
                error: Some(crate::t!(
                    "无法获取模型列表：没有可用的运行时",
                    "The model list cannot be fetched: no runtime"
                )
                .into()),
            });
            return;
        };
        let client = self.state.client.clone();
        let tx = self.tx.clone();
        self.models_ui = Some(ModelsUi {
            upstream_id: upstream_id.clone(),
            running: true,
            models: Vec::new(),
            error: None,
        });
        runtime.spawn(async move {
            let outcome = crate::probe::probe(&client, &upstream).await;
            let models = match outcome.kind {
                crate::probe::ProbeKind::Ok => Ok(outcome.models),
                crate::probe::ProbeKind::Unauthorized => Err(crate::t!(
                    "鉴权被拒（401/403），模型列表无法获取",
                    "The credentials were rejected (401/403), no model list"
                )
                .into()),
                crate::probe::ProbeKind::NotFound => Err(crate::t!(
                    "上游没有 /models 接口，模型列表无法获取",
                    "The upstream has no /models endpoint, no model list"
                )
                .into()),
                crate::probe::ProbeKind::Other(code) => Err(crate::tf!(
                    "上游返回 {code}，模型列表无法获取",
                    "The upstream returned {code}, no model list",
                    code = code
                )),
                crate::probe::ProbeKind::Unreachable => Err(outcome
                    .error
                    .clone()
                    .unwrap_or_else(|| crate::t!("连不上上游", "The upstream cannot be reached").into())),
            };
            let _ = tx.send(UiEvent::Models {
                upstream_id,
                models,
            });
        });
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::Menu(id) => match parse_menu_action(&id) {
                    Some(MenuAction::SelectUpstream(uid)) => {
                        crate::config::log_line(&crate::tf!(
                            "托盘菜单：切换上游 {uid}",
                            "Tray menu: switch to upstream {uid}"
                        ));
                        self.switch_to(&uid);
                    }
                    Some(MenuAction::OpenSettings) => {
                        crate::config::log_line(crate::t!(
                            "托盘菜单：打开设置窗口",
                            "Tray menu: open the settings window"
                        ));
                        self.sync_from_config();
                        self.show_window();
                    }
                    Some(MenuAction::ToggleAutostart) => {
                        crate::config::log_line(crate::t!(
                            "托盘菜单：切换开机自启",
                            "Tray menu: toggle start-at-login"
                        ));
                        self.toggle_autostart();
                    }
                    Some(MenuAction::SetLang(lang)) => {
                        crate::config::log_line(&crate::tf!(
                            "托盘菜单：切换界面语言到 {}",
                            "Tray menu: switch the interface language to {}",
                            lang.self_name()
                        ));
                        self.apply_language(lang);
                    }
                    Some(MenuAction::Quit) => {
                        crate::config::log_line(crate::t!("托盘菜单：退出", "Tray menu: quit"));
                        self.quitting = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    None => {
                        crate::config::log_line(&crate::tf!(
                            "托盘菜单：忽略未知菜单项 {id}",
                            "Tray menu: ignoring unknown menu item {id}"
                        ));
                    }
                },
                UiEvent::TrayClick => {
                    crate::config::log_line(crate::t!(
                        "托盘图标：单击打开设置窗口",
                        "Tray icon: click opens the settings window"
                    ));
                    self.sync_from_config();
                    self.show_window();
                }
                UiEvent::Probe {
                    upstream_id,
                    outcome,
                } => {
                    crate::config::log_line(&crate::tf!(
                        "连通性测试 {}: {:?}（{} ms）",
                        "Connectivity test {}: {:?} ({} ms)",
                        upstream_id,
                        outcome.kind,
                        outcome.latency_ms
                    ));
                    if let Some(probe) = self.probe.as_mut() {
                        if probe.upstream_id == upstream_id {
                            probe.running = false;
                            probe.outcome = Some(outcome);
                        }
                    }
                    // The answer arrives from another thread: repaint at once.
                    ctx.request_repaint();
                }
                UiEvent::Models { upstream_id, models } => {
                    crate::config::log_line(&crate::tf!(
                        "模型列表 {}: {}",
                        "Model list {}: {}",
                        upstream_id,
                        match &models {
                            Ok(list) => crate::tf!("{count} 个", "{count} items", count = list.len()),
                            Err(e) => e.clone(),
                        }
                    ));
                    if let Some(ui) = self.models_ui.as_mut() {
                        if ui.upstream_id == upstream_id {
                            ui.running = false;
                            match models {
                                Ok(list) => ui.models = list,
                                Err(e) => ui.error = Some(e),
                            }
                        }
                    }
                    // The answer arrives from another thread: repaint at once.
                    ctx.request_repaint();
                }
            }
        }
    }
}

impl eframe::App for TrayApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // The restore has to run before the "show" command of the previous
        // frame is applied, so it belongs at the very top.
        self.restore_window();
        self.poll_events(ctx);
        // The tray thread may have brought the window back while the egui loop
        // was asleep. Remember that, so the window is not hidden again.
        self.take_open_request();
        self.keep_hidden_until_opened(ctx);
        self.handle_close_request(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw_ui(ui);
    }
}

/// The width of the column that carries the list of upstreams.
const SIDEBAR_WIDTH: f32 = 246.0;

/// The width of the labels in the editor, so that the fields line up.
const LABEL_WIDTH: f32 = 84.0;

/// One row of the editor: a label on the left and the field on the right.
///
/// The label column has a fixed width, so the fields of every row start at
/// the same place.
fn field_row(ui: &mut egui::Ui, label: &str, tip: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        let text = egui::RichText::new(label).color(ui.visuals().weak_text_color());
        ui.add_sized(
            [LABEL_WIDTH, ui.spacing().interact_size.y],
            egui::Label::new(text),
        )
        .on_hover_text(tip);
        add(ui);
    });
}

/// The colours of the settings window.
///
/// They follow the light or the dark theme of the system, so the window does
/// not look like a foreign object next to the other windows of the desktop.
struct Palette {
    accent: egui::Color32,
    ok: egui::Color32,
    warn: egui::Color32,
    err: egui::Color32,
    card: egui::Color32,
    card_hover: egui::Color32,
    card_selected: egui::Color32,
    border: egui::Color32,
    muted: egui::Color32,
}

fn palette(ui: &egui::Ui) -> Palette {
    if ui.visuals().dark_mode {
        Palette {
            accent: egui::Color32::from_rgb(72, 140, 240),
            ok: egui::Color32::from_rgb(70, 190, 120),
            warn: egui::Color32::from_rgb(235, 170, 60),
            err: egui::Color32::from_rgb(235, 90, 90),
            card: egui::Color32::from_rgb(38, 38, 43),
            card_hover: egui::Color32::from_rgb(50, 50, 56),
            card_selected: egui::Color32::from_rgb(32, 52, 88),
            border: egui::Color32::from_rgb(64, 64, 72),
            muted: egui::Color32::from_rgb(150, 150, 160),
        }
    } else {
        Palette {
            accent: egui::Color32::from_rgb(40, 120, 220),
            ok: egui::Color32::from_rgb(30, 150, 80),
            warn: egui::Color32::from_rgb(200, 140, 30),
            err: egui::Color32::from_rgb(200, 60, 60),
            card: egui::Color32::from_rgb(252, 252, 253),
            card_hover: egui::Color32::from_rgb(240, 244, 250),
            card_selected: egui::Color32::from_rgb(222, 236, 252),
            border: egui::Color32::from_rgb(220, 222, 228),
            muted: egui::Color32::from_rgb(122, 126, 134),
        }
    }
}

/// The background of a pill: the same hue as its text, but very soft.
fn tint(color: egui::Color32) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 40)
}

/// A rounded card that groups the controls of one area.
fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let p = palette(ui);
    egui::Frame::new()
        .fill(p.card)
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(14, 12))
        .stroke(egui::Stroke::new(1.0, p.border))
        .show(ui, add);
}

/// A small coloured label, used for the state of the forwarder.
fn pill(ui: &mut egui::Ui, text: impl Into<String>, color: egui::Color32) -> egui::Response {
    egui::Frame::new()
        .fill(tint(color))
        .corner_radius(9.0)
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text.into()).size(12.0).color(color));
        })
        .response
}

/// A short message of the app, on a coloured ground.
fn notice_card(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::new()
        .fill(tint(color))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .stroke(egui::Stroke::new(1.0, color))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(color));
        });
}

/// The title of a group of controls.
fn section_title(ui: &mut egui::Ui, text: &str) {
    let p = palette(ui);
    ui.add_space(2.0);
    ui.label(egui::RichText::new(text).size(11.0).strong().color(p.muted));
}

/// The button that carries the main action of a card.
fn primary_button(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.into()).color(egui::Color32::WHITE))
        .fill(egui::Color32::from_rgb(56, 132, 235))
        .corner_radius(6.0)
}

/// A quiet button.
fn quiet_button(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(text.into()).corner_radius(6.0)
}

/// A short text, cut off with an ellipsis when it is too long for its place.
fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

impl TrayApp {
    /// The settings window.
    ///
    /// The window is deliberately sparse: every explanation lives in a hover
    /// tooltip, so the window itself shows nothing but the controls and the
    /// current state.
    fn draw_ui(&mut self, ui: &mut egui::Ui) {
        self.draw_page(ui, 0.0);
    }

    /// The page of the window.
    ///
    /// `scroll` is how far the page is scrolled down. The window scrolls the
    /// page itself when the wheel turns; the value is the seam that lets a
    /// test draw the window in a scrolled state, so that the room below the
    /// model list can be checked while the page is scrolled.
    fn draw_page(&mut self, ui: &mut egui::Ui, scroll: f32) {
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .vertical_scroll_offset(scroll)
                .show(ui, |ui| {
                // The page scrolls, so the room that is left below the model
                // list is measured from the top of the page. The height of the
                // list then stays the same however far the page is scrolled.
                let page = PageRoom {
                    top: ui.cursor().min.y,
                    height: ui.clip_rect().height(),
                    bottom: ui.clip_rect().max.y,
                };
                self.draw_top_bar(ui);
                let p = palette(ui);
                if let Some(err) = &self.error {
                    notice_card(ui, err, p.err);
                }
                if let Some(ok) = &self.notice {
                    notice_card(ui, ok, p.ok);
                }
                ui.add_space(8.0);

                ui.horizontal_top(|ui| {
                    self.draw_sidebar(ui);
                    ui.add_space(10.0);
                    self.draw_editor(ui, page);
                });
            });
        });
    }

    /// The header of the window.
    ///
    /// It is made of two rows: the first one names the app and shows whether
    /// the listener is up, the second one carries the listen settings and the
    /// global actions. The rest of the window is the upstream list and the
    /// editor.
    fn draw_top_bar(&mut self, ui: &mut egui::Ui) {
        let (bound, proxy_error) = {
            let st = self.state.status.read();
            (st.bound.map(|a| a.to_string()), st.error.clone())
        };
        // Computed before the row is drawn: the field itself is borrowed
        // mutably inside the row, so it cannot be inspected there.
        let non_loopback =
            !crate::proxy::is_loopback(&self.draft_bind) && !self.draft_bind.trim().is_empty();
        let mut lang_click: Option<Lang> = None;
        let mut save_all = false;
        let p = palette(ui);

        card(ui, |ui| {
            // The first row: the name of the app, the state of the listener
            // and the actions that belong to the whole window.
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(crate::t!("本地 API 转发", "Local API Forwarder"))
                        .size(17.0)
                        .strong(),
                );
                ui.add_space(2.0);
                let (color, tip, text) = match &bound {
                    Some(addr) => (
                        p.ok,
                        crate::tf!("正在监听 {addr}", "Listening on {addr}", addr = addr),
                        crate::t!("运行中", "Running").to_string(),
                    ),
                    None => (
                        p.err,
                        crate::t!("未监听（端口被占用？）", "Not listening (port in use?)").to_string(),
                        crate::t!("未监听", "Not listening").to_string(),
                    ),
                };
                pill(ui, text, color).on_hover_text(tip);
                if let Some(e) = &proxy_error {
                    ui.colored_label(p.err, e);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let cur = crate::i18n::lang();
                    if ui
                        .selectable_label(cur == Lang::En, "EN")
                        .on_hover_text(crate::t!("界面语言", "Interface language"))
                        .clicked()
                    {
                        lang_click = Some(Lang::En);
                    }
                    if ui
                        .selectable_label(cur == Lang::Zh, "中")
                        .on_hover_text(crate::t!("界面语言", "Interface language"))
                        .clicked()
                    {
                        lang_click = Some(Lang::Zh);
                    }
                    if ui
                        .add(primary_button(crate::t!("保存全部", "Save all")))
                        .on_hover_text(crate::t!(
                            "保存监听地址、端口、自启状态和所有上游改动",
                            "Save the listen address, the port, the autostart state and every upstream change"
                        ))
                        .clicked()
                    {
                        save_all = true;
                    }
                });
            });

            // The second row: the settings of the listener itself.
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(crate::t!("地址", "Addr")).on_hover_text(crate::t!(
                    "监听地址：默认 127.0.0.1，仅本机可访问",
                    "Listen address: 127.0.0.1 by default, reachable from this machine only"
                ));
                ui.add(
                    egui::TextEdit::singleline(&mut self.draft_bind)
                        .id(egui::Id::unique("top.bind"))
                        .desired_width(140.0)
                        .hint_text(crate::config::DEFAULT_BIND),
                );
                if non_loopback {
                    ui.colored_label(p.warn, "!")
                        .on_hover_text(crate::t!(
                            "注意：监听地址不是回环地址，同一网络内的其他机器也能访问到本转发层（它会自动注入上游 API Key）",
                            "Note: the listen address is not a loopback address, so other machines on the same network can reach this forwarder (it injects the upstream API key)"
                        ));
                }

                ui.label(crate::t!("端口", "Port")).on_hover_text(crate::t!(
                    "监听端口：APP 只需要指向这个端口",
                    "Listen port: this is the port your app points at"
                ));
                ui.add(egui::DragValue::new(&mut self.draft_port).range(1..=65535));

                ui.checkbox(&mut self.draft_autostart, crate::t!("开机自启", "Start at login"))
                    .on_hover_text(crate::t!(
                        "开机时自动启动这个转发层",
                        "Start this forwarder automatically when the machine boots"
                    ));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let active_name = self
                        .draft
                        .iter()
                        .find(|u| u.id == self.draft_active_id)
                        .map(|u| u.name.clone())
                        .unwrap_or_else(|| crate::t!("(未选择)", "(none)").to_string());
                    pill(
                        ui,
                        crate::tf!("当前：{name}", "Active: {name}", name = active_name),
                        p.accent,
                    )
                    .on_hover_text(crate::t!(
                        "当前使用的上游（托盘菜单也可以切换）",
                        "The upstream in use (the tray menu can switch it too)"
                    ));
                });
            });
        });

        if let Some(lang) = lang_click {
            self.apply_language(lang);
        }
        if save_all {
            self.save_draft();
        }
    }

    /// The list of upstreams on the left.
    ///
    /// The actions are collected while the row is drawn and applied afterwards:
    /// a method call on `self` inside the row would need the whole struct,
    /// which the borrowed fields already hold.
    fn draw_sidebar(&mut self, ui: &mut egui::Ui) {
        let mut preset = self.preset_idx;
        let mut add_clicked = false;
        let mut move_up = false;
        let mut move_down = false;
        let mut delete = false;
        let mut activate = false;
        let mut pick: Option<usize> = None;
        let p = palette(ui);

        // The list gets a fixed width: a card always fills the whole width of
        // its column, so without this the editor next to it would be squeezed
        // down to nothing.
        let height = ui.available_height();
        ui.allocate_ui_with_layout(
            egui::vec2(SIDEBAR_WIDTH, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(crate::t!("上游", "Upstreams")).size(13.0).strong(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(quiet_button(crate::t!("＋ 新增", "+ Add")))
                                .on_hover_text(crate::t!(
                                    "按所选模板新增一个上游",
                                    "Add an upstream from the selected template"
                                ))
                                .clicked()
                            {
                                add_clicked = true;
                            }
                        });
                    });
                    ui.add_space(4.0);

                    egui::ComboBox::from_id_salt("preset")
                        .selected_text(preset_name(preset, crate::i18n::lang()))
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            for i in 0..PRESETS.len() {
                                ui.selectable_value(
                                    &mut preset,
                                    i,
                                    preset_name(i, crate::i18n::lang()),
                                );
                            }
                        })
                        .response
                        .on_hover_text(crate::t!(
                            "新增时使用的模板",
                            "The template used when adding"
                        ));

                    ui.add_space(6.0);
                    egui::ScrollArea::vertical()
                        .max_height(340.0)
                        .auto_shrink(egui::Vec2b::new(false, true))
                        .show(ui, |ui| {
                            for i in 0..self.draft.len() {
                                let resp = upstream_row(
                                    ui,
                                    &self.draft[i].name,
                                    &self.draft[i].base_url,
                                    self.draft[i].id == self.draft_active_id,
                                    self.selected == i,
                                    &p,
                                );
                                if resp.clicked() {
                                    pick = Some(i);
                                }
                                ui.add_space(4.0);
                            }
                        });

                    ui.add_space(2.0);
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui
                            .add(quiet_button("↑"))
                            .on_hover_text(crate::t!("上移", "Move up"))
                            .clicked()
                        {
                            move_up = true;
                        }
                        if ui
                            .add(quiet_button("↓"))
                            .on_hover_text(crate::t!("下移", "Move down"))
                            .clicked()
                        {
                            move_down = true;
                        }
                        if ui
                            .add(quiet_button("×"))
                            .on_hover_text(crate::t!("删除", "Delete"))
                            .clicked()
                        {
                            delete = true;
                        }
                    });
                    ui.add_space(4.0);
                    if ui
                        .add(primary_button(crate::t!("设为当前", "Use as active")))
                        .on_hover_text(crate::t!(
                            "把选中的上游设为当前使用，并立即保存",
                            "Make the selected upstream the active one and save it right away"
                        ))
                        .clicked()
                    {
                        activate = true;
                    }
                });
            },
        );

        self.preset_idx = preset;
        if let Some(i) = pick {
            self.save_editor();
            self.selected = i;
            self.load_editor();
        }
        if add_clicked {
            self.save_editor();
            let (zh_name, en_name, url, header, prefix) = PRESETS[preset];
            let name = match crate::i18n::lang() {
                Lang::Zh => zh_name,
                Lang::En => en_name,
            };
            let mut up = Upstream::new(name, url);
            up.auth_header = header.into();
            up.auth_prefix = prefix.into();
            self.draft.push(up);
            self.selected = self.draft.len() - 1;
            self.load_editor();
            self.notice = None;
        }
        if move_up && self.selected > 0 {
            self.save_editor();
            self.draft.swap(self.selected, self.selected - 1);
            self.selected -= 1;
        }
        if move_down && self.selected + 1 < self.draft.len() {
            self.save_editor();
            self.draft.swap(self.selected, self.selected + 1);
            self.selected += 1;
        }
        if delete && !self.draft.is_empty() {
            self.draft.remove(self.selected);
            if self.selected >= self.draft.len() {
                self.selected = self.draft.len().saturating_sub(1);
            }
            if !self.draft.iter().any(|u| u.id == self.draft_active_id) {
                self.draft_active_id = self.draft.first().map(|u| u.id.clone()).unwrap_or_default();
            }
            self.load_editor();
        }
        if activate {
            let new_id = self.draft.get(self.selected).map(|u| u.id.clone());
            if let Some(id) = new_id {
                match self.try_save_draft() {
                    Ok(warning) => {
                        self.error = warning;
                        self.switch_to(&id);
                    }
                    Err(e) => {
                        self.error = Some(format!("{e:#}"));
                    }
                }
            }
        }
    }

    /// The editor of the upstream that is selected.
    ///
    /// It takes the whole rest of the window. A card that only holds the
    /// fields would be as wide as the fields are, and the right hand side of
    /// the window would stay empty - the wider the upstream list grows, the
    /// more space the editor deserves.
    fn draw_editor(&mut self, ui: &mut egui::Ui, page: PageRoom) {
        let width = ui.available_width();
        let height = ui.available_height();
        let mut save_clicked = false;
        let mut probe_clicked = false;
        let mut fetch_clicked = false;
        let mut picked: Option<String> = None;
        let selected = self.selected;

        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                if let Some(u) = self.draft.get_mut(selected) {
                    let current_id = u.id.clone();
                    editor_panel(
                        ui,
                        u,
                        &mut self.headers_text,
                        &mut self.models_text,
                        &mut self.show_key,
                        self.draft_port,
                        &mut save_clicked,
                        &mut probe_clicked,
                        &mut fetch_clicked,
                        &mut picked,
                        self.probe.as_ref().filter(|p| p.upstream_id == current_id),
                        self.models_ui.as_ref().filter(|m| m.upstream_id == current_id),
                        page,
                        &mut self.model_room,
                        &mut self.model_list_rect,
                    );
                } else {
                    ui.label(crate::t!("暂无上游", "No upstream yet"));
                }
            },
        );

        if save_clicked {
            self.save_draft();
        }
        if probe_clicked {
            self.start_probe();
        }
        if fetch_clicked {
            self.fetch_models(true);
        }
        if let Some(model) = picked {
            // The list was already drawn with the text as it was, so the alias
            // line is added afterwards: the next frame shows the model as
            // picked.
            self.models_text = toggle_alias(&self.models_text, &model);
        }
    }
}

/// The width of a field that fills the column it stands in.
///
/// The editor column is as wide as the rest of the window, so the fields take
/// the room that is left after the label column instead of a fixed width.
fn fill_width(ui: &egui::Ui) -> f32 {
    (ui.available_width() - 4.0).max(120.0)
}

/// The height of the model list.
///
/// The list grows with the number of models and stops at the room that is
/// left below it, so a long list fills the window instead of standing in a
/// small box with empty space around it.
fn model_list_height(models: usize, room: f32) -> f32 {
    (models as f32 * 22.0 + 10.0).min(room)
}

/// The room that is left on the page.
///
/// The window is one page that scrolls, and the model list may not grow with
/// the scroll: a list that gets taller every time the page is scrolled down
/// would make the page longer and longer. The room is therefore measured from
/// the top of the page, which moves together with the content.
#[derive(Clone, Copy)]
struct PageRoom {
    /// The y of the top of the page, in the same coordinates as the cursor.
    top: f32,
    /// The height of the visible part of the page.
    height: f32,
    /// The y of the bottom of the window.
    bottom: f32,
}

impl PageRoom {
    /// The room that is left below `cursor_y` on the page.
    ///
    /// The page is scrolled under the window, so the space below the list in
    /// the window is not the space that is left on the page: the part of the
    /// page that was scrolled out of the window has to be taken off again.
    /// That is what makes the room the same however far the page is scrolled.
    fn under(&self, cursor_y: f32) -> f32 {
        // The space below the list, measured in the window.
        let below = self.bottom - cursor_y;
        // How far the page was scrolled: the top of the page sits that much
        // above the top of the window.
        let scrolled_out = (self.bottom - self.height) - self.top;
        (below - scrolled_out - 24.0).max(90.0)
    }
}

/// The one-line result of a connectivity test: the text and its colour.
fn probe_summary(outcome: &crate::probe::ProbeOutcome) -> (String, egui::Color32) {
    use crate::probe::ProbeKind;
    let status = outcome.status.map(|s| s.to_string()).unwrap_or_default();
    match outcome.kind {
        ProbeKind::Ok => (
            crate::tf!(
                "✓ {status} · {ms} ms",
                "✓ {status} · {ms} ms",
                status = status,
                ms = outcome.latency_ms
            ),
            egui::Color32::from_rgb(40, 170, 90),
        ),
        ProbeKind::Unauthorized => (
            crate::tf!(
                "✗ 鉴权被拒（{status}）",
                "✗ Credentials rejected ({status})",
                status = status
            ),
            egui::Color32::RED,
        ),
        ProbeKind::NotFound => (
            crate::t!("! /models 不存在（404）", "! /models not found (404)").to_string(),
            egui::Color32::from_rgb(220, 150, 40),
        ),
        ProbeKind::Other(code) => (
            crate::tf!(
                "✗ 上游返回 {code}",
                "✗ The upstream returned {code}",
                code = code
            ),
            egui::Color32::RED,
        ),
        ProbeKind::Unreachable => (
            crate::t!("✗ 连不上", "✗ Cannot connect").to_string(),
            egui::Color32::RED,
        ),
    }
}

/// The details of a connectivity test, shown as a tooltip.
fn probe_tooltip(outcome: &crate::probe::ProbeOutcome) -> String {
    let mut lines = vec![crate::tf!(
        "测试地址：{url}",
        "Tested URL: {url}",
        url = outcome.url
    )];
    if let Some(error) = &outcome.error {
        lines.push(error.clone());
    }
    if !outcome.body.is_empty() {
        lines.push(crate::tf!("响应：{body}", "Response: {body}", body = outcome.body));
    }
    lines.join("\n")
}

/// One upstream in the list on the left.
///
/// The entry shows the name and the URL on two lines. The upstream that is in
/// use gets a coloured dot, the one that is being edited gets a tinted ground
/// and a bar on its left.
fn upstream_row(
    ui: &mut egui::Ui,
    name: &str,
    url: &str,
    is_active: bool,
    is_selected: bool,
    p: &Palette,
) -> egui::Response {
    let height = 46.0;
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    let ground = if is_selected {
        p.card_selected
    } else if resp.hovered() {
        p.card_hover
    } else {
        egui::Color32::TRANSPARENT
    };
    if ground != egui::Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(8), ground);
    }
    if is_selected {
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.min.x + 1.0, rect.min.y + 7.0),
            egui::vec2(3.0, height - 14.0),
        );
        ui.painter()
            .rect_filled(bar, egui::CornerRadius::same(2), p.accent);
    }

    // The dot of the upstream that is in use.
    ui.painter().circle_filled(
        egui::pos2(rect.min.x + 16.0, rect.min.y + 15.0),
        4.0,
        if is_active {
            p.ok
        } else {
            p.border
        },
    );
    // The name and the address of the upstream.
    ui.painter().text(
        egui::pos2(rect.min.x + 26.0, rect.min.y + 8.0),
        egui::Align2::LEFT_CENTER,
        shorten(name, 20),
        egui::FontId::proportional(13.0),
        if is_active {
            ui.visuals().text_color()
        } else {
            p.muted
        },
    );
    ui.painter().text(
        egui::pos2(rect.min.x + 26.0, rect.min.y + 29.0),
        egui::Align2::LEFT_CENTER,
        shorten(url, 26),
        egui::FontId::proportional(10.5),
        p.muted,
    );
    resp
}

/// The editor for a single upstream.
///
/// The fields are the only way to change an upstream, so they must be laid out
/// as a column: a card inherits the layout of the row it sits in, and
/// without the vertical wrapper the fields would be placed next to each other
/// and run off the right edge of the window.
///
/// The fields are grouped into three sections - connection, request and
/// models - so the editor stays readable even with a lot of settings.
///
/// Every explanation is a hover tooltip; the panel itself only shows labels,
/// fields and buttons.
fn editor_panel(
    ui: &mut egui::Ui,
    u: &mut Upstream,
    headers_text: &mut String,
    models_text: &mut String,
    show_key: &mut bool,
    port: u16,
    save_clicked: &mut bool,
    probe_clicked: &mut bool,
    fetch_clicked: &mut bool,
    picked: &mut Option<String>,
    probe_view: Option<&ProbeUi>,
    models_view: Option<&ModelsUi>,
    page: PageRoom,
    model_room: &mut f32,
    model_list_rect: &mut egui::Rect,
) {
    let name = u.name.clone();
    let base_url = u.base_url.clone();
    let p = palette(ui);
    // A model with an alias line of its own is picked. A line counts as "this
    // model" when its right hand side names the model (that is how a generated
    // alias is written) or when its left hand side is the model itself.
    let chosen: Vec<String> = text_to_kv(models_text)
        .iter()
        .flat_map(|(k, v)| [k.clone(), v.clone()])
        .collect();
    ui.vertical(|ui| {
        card(ui, |ui| {
            // The header of the editor: the name of the upstream and the two
            // actions that belong to it alone.
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&name).size(14.0).strong());
                ui.button("?").on_hover_text(crate::tf!(
                    "本地调用示例：curl http://127.0.0.1:{port}/v1/chat/completions -d '{{\"model\":\"...\",\"messages\":[]}}'\n改完点右侧的「保存此上游」即可生效",
                    "Local call example: curl http://127.0.0.1:{port}/v1/chat/completions -d '{{\"model\":\"...\",\"messages\":[]}}'\nPress \"Save this upstream\" on the right to apply your changes",
                    port = port
                ));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(primary_button(crate::t!("保存此上游", "Save this upstream")))
                        .on_hover_text(crate::t!(
                            "保存这个上游的改动",
                            "Save the changes of this upstream"
                        ))
                        .clicked()
                    {
                        *save_clicked = true;
                    }
                    let running = probe_view.map(|p| p.running).unwrap_or(false);
                    let response = ui.add_enabled(
                        !running,
                        quiet_button(crate::t!("测试", "Test")).min_size(egui::vec2(56.0, 0.0)),
                    );
                    let clicked = response
                        .on_hover_text(&crate::tf!(
                            "测试到这个上游的连通性：发一个 GET {base_url}/models，看它是否可达、鉴权是否通过",
                            "Test the connectivity to this upstream: send a GET {base_url}/models and see whether it answers and accepts the credentials",
                            base_url = base_url
                        ))
                        .clicked();
                    if clicked {
                        *probe_clicked = true;
                    }
                });
            });
            // The answer of the connectivity test, right below the button.
            if let Some(probe) = probe_view {
                ui.horizontal(|ui| {
                    if probe.running {
                        ui.colored_label(p.muted, crate::t!("测试中…", "Testing..."));
                    } else if let Some(outcome) = &probe.outcome {
                        let (text, color) = probe_summary(outcome);
                        pill(ui, text, color).on_hover_text(probe_tooltip(outcome));
                    }
                });
            }

            ui.add_space(4.0);
            ui.separator();

            section_title(ui, crate::t!("连接", "Connection"));
            field_row(
                ui,
                crate::t!("名称", "Name"),
                crate::t!(
                    "上游名称，显示在列表和托盘菜单里",
                    "The name shown in the list and in the tray menu"
                ),
                |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut u.name)
                            .id(egui::Id::unique("editor.name"))
                            .desired_width(fill_width(ui)),
                    );
                },
            );
            field_row(
                ui,
                "Base URL",
                crate::t!(
                    "上游的 OpenAI 兼容接口地址，通常以 /v1 结尾",
                    "The OpenAI-compatible endpoint of the upstream, usually ending in /v1"
                ),
                |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut u.base_url)
                            .id(egui::Id::unique("editor.base_url"))
                            .desired_width(fill_width(ui))
                            .hint_text("http://127.0.0.1:4000/v1"),
                    );
                },
            );
            field_row(
                ui,
                "API Key",
                crate::t!(
                    "保存时用本机 DPAPI 加密落盘；右边的按钮可以切换明文显示",
                    "Encrypted with DPAPI on this machine when saved; the button on the right toggles plain text"
                ),
                |ui| {
                    // The button next to the field keeps its own room.
                    ui.add(
                        egui::TextEdit::singleline(&mut u.api_key)
                            .id(egui::Id::unique("editor.api_key"))
                            .password(!*show_key)
                            .desired_width((fill_width(ui) - 70.0).max(120.0))
                            .hint_text("sk-..."),
                    );
                    if ui
                        .add(quiet_button(if *show_key {
                            crate::t!("隐藏", "Hide")
                        } else {
                            crate::t!("显示", "Show")
                        }))
                        .clicked()
                    {
                        *show_key = !*show_key;
                    }
                },
            );

            ui.add_space(4.0);
            ui.separator();

            section_title(ui, crate::t!("请求", "Request"));
            field_row(
                ui,
                crate::t!("鉴权头", "Auth header"),
                crate::t!(
                    "注入上游 API Key 的请求头字段名",
                    "The header field the upstream API key is injected into"
                ),
                |ui| {
                    ui.add(egui::TextEdit::singleline(&mut u.auth_header).desired_width(110.0));
                    ui.label(crate::t!("前缀", "Prefix")).on_hover_text(crate::t!(
                        "鉴权值的前缀，通常是 \"Bearer \"",
                        "The prefix of the auth value, usually \"Bearer \""
                    ));
                    ui.add(egui::TextEdit::singleline(&mut u.auth_prefix).desired_width(90.0));
                    ui.label(crate::t!("超时(s)", "Timeout (s)")).on_hover_text(crate::t!(
                        "上游请求的超时秒数，0 表示不限制",
                        "Upstream request timeout in seconds; 0 means no limit"
                    ));
                    ui.add(egui::DragValue::new(&mut u.timeout_secs).range(0..=3600));
                },
            );
            field_row(
                ui,
                crate::t!("请求头", "Headers"),
                crate::t!(
                    "额外请求头，每行 Key=Value，可选",
                    "Extra request headers, one Key=Value per line, optional"
                ),
                |ui| {
                    ui.add(
                        egui::TextEdit::multiline(headers_text)
                            .id(egui::Id::unique("editor.headers"))
                            .desired_rows(2)
                            .desired_width(fill_width(ui)),
                    );
                },
            );

            ui.add_space(4.0);
            ui.separator();

            section_title(ui, crate::t!("模型", "Models"));
            field_row(
                ui,
                crate::t!("模型别名", "Aliases"),
                crate::t!(
                    "模型别名，每行 统一名=上游真实名，可选；响应里的 model 会反向改回",
                    "Model aliases, one alias=real-name per line, optional; the response model is rewritten back"
                ),
                |ui| {
                    ui.add(
                        egui::TextEdit::multiline(models_text)
                            .id(egui::Id::unique("editor.models"))
                            .desired_rows(2)
                            .desired_width(fill_width(ui)),
                    );
                },
            );
            field_row(
                ui,
                crate::t!("模型列表", "Models"),
                crate::t!(
                    "向上游要一份模型列表（GET /models）。点一个模型就把它的别名写进上面的「模型别名」，再点一次取消；没选中的模型照旧原样转发",
                    "Fetches the model list of the upstream (GET /models). Click a model to write its alias into the alias field above, click again to drop it; a model that is not picked is passed through unchanged"
                ),
                |ui| {
                    let running = models_view.map(|m| m.running).unwrap_or(false);
                    let response = ui.add_enabled(
                        !running,
                        quiet_button(crate::t!("获取模型", "Fetch models"))
                            .min_size(egui::vec2(88.0, 0.0)),
                    );
                    if response
                        .on_hover_text(&crate::tf!(
                            "发一个 GET {base_url}/models，取回这个上游可用的模型列表",
                            "Send a GET {base_url}/models and read the models this upstream offers",
                            base_url = base_url
                        ))
                        .clicked()
                    {
                        *fetch_clicked = true;
                    }
                    match models_view {
                        Some(m) if m.running => {
                            ui.colored_label(p.muted, crate::t!("获取中…", "Fetching..."));
                        }
                        Some(m) => {
                            if let Some(error) = &m.error {
                                ui.colored_label(p.err, error);
                            } else if m.models.is_empty() {
                                ui.colored_label(
                                    p.warn,
                                    crate::t!("上游没有列出模型", "The upstream listed no model"),
                                );
                            } else {
                                ui.label(crate::tf!(
                                    "{count} 个模型，点一下选中",
                                    "{count} models, click to pick",
                                    count = m.models.len()
                                ));
                            }
                        }
                        None => {
                            ui.colored_label(
                                p.muted,
                                crate::t!("还没有获取过模型列表", "No model list was fetched yet"),
                            );
                        }
                    }
                },
            );

            // The model list of this upstream, read from the upstream itself.
            // A picked model only adds its alias line; a model that is not
            // picked is passed through unchanged.
            if let Some(list) = models_view.filter(|m| m.error.is_none() && !m.models.is_empty()) {
                ui.add_space(2.0);
                // The list grows with the number of models and takes the room
                // that is left below it on the page, so a long list does not
                // leave an empty stripe in the window.
                let room = page.under(ui.cursor().min.y);
                *model_room = room;
                let wanted = model_list_height(list.models.len(), room);
                let out = egui::ScrollArea::vertical()
                    .id_salt("editor.model_list")
                    .max_height(wanted)
                    .auto_shrink(egui::Vec2b::new(false, true))
                    .show(ui, |ui| {
                        for model in &list.models {
                            let mut checked = chosen.iter().any(|k| k == model);
                            if ui.checkbox(&mut checked, model.as_str()).changed() {
                                *picked = Some(model.clone());
                            }
                        }
                    });
                *model_list_rect = out.inner_rect;
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Redirects the configuration to a temporary directory for the time of a
    /// test that clicks around the window.
    ///
    /// A click can hit the save button; the configuration of the user must not
    /// be rewritten by a test.
    struct TempAppData {
        old: Option<std::ffi::OsString>,
        dir: std::path::PathBuf,
    }

    impl TempAppData {
        fn new() -> Self {
            let old = std::env::var_os("APPDATA");
            let dir = std::env::temp_dir().join(format!(
                "local-api-switch-test-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::create_dir_all(&dir);
            // SAFETY: the test process is single threaded enough here and the
            // value is restored when the guard is dropped.
            unsafe { std::env::set_var("APPDATA", &dir) };
            Self { old, dir }
        }
    }

    impl Drop for TempAppData {
        fn drop(&mut self) {
            // SAFETY: see `new`.
            unsafe {
                match &self.old {
                    Some(value) => std::env::set_var("APPDATA", value),
                    None => std::env::remove_var("APPDATA"),
                }
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A settings window with one upstream, rendered without a window manager.
    fn headless_app() -> TrayApp {
        let mut up = Upstream::new("Test upstream", "http://127.0.0.1:4000/v1");
        up.api_key = "sk-old".into();
        let cfg = Config {
            port: crate::config::DEFAULT_PORT,
            bind: crate::config::DEFAULT_BIND.into(),
            active_id: up.id.clone(),
            upstreams: vec![up],
            auto_start: false,
            log_requests: false,
            language: crate::i18n::Lang::Zh.code().to_string(),
        };
        let state = ProxyState::new(cfg).expect("the proxy state must be constructible");
        let (tx, rx) = channel::<UiEvent>();
        let draft = state.config.read().upstreams.clone();
        let draft_active_id = state.config.read().active_id.clone();
        TrayApp {
            state,
            rx,
            tx,
            runtime: None,
            probe: None,
            tray: None,
            ctx: None,
            menu: None,
            error: None,
            notice: None,
            selected: 0,
            draft,
            draft_active_id,
            draft_port: crate::config::DEFAULT_PORT,
            draft_bind: crate::config::DEFAULT_BIND.into(),
            draft_autostart: false,
            headers_text: String::new(),
            models_text: String::new(),
            show_key: false,
            preset_idx: 0,
            quitting: false,
            window_shown: true,
            pending_restore: false,
            open_requested: Arc::new(AtomicBool::new(false)),
            models_ui: None,
            model_room: 0.0,
            model_list_rect: egui::Rect::NOTHING,
        }
    }

    /// The upstream editor must be reachable and writable.
    ///
    /// Bug report: "cannot edit the upstream - change the URL or add an API
    /// key". The settings window is rendered headlessly here: the fields must
    /// be laid out inside the window, and typing into them must really change
    /// the draft that gets written to disk.
    #[test]
    fn upstream_editor_is_visible_and_editable() {
        let mut app = headless_app();

        // The window must be large enough for the whole editor: at the old
        // 860x620 size the fields were pushed out of view.
        for size in [(980.0, 720.0), (860.0, 620.0)] {
            // Every size gets its own context: a context that already knows a
            // bigger window keeps the sizes of that window in its widget
            // registry, and the fields would be measured with the old width.
            let ctx = egui::Context::default();
            let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(size.0, size.1));
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(screen);
            ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();

            // 1) Layout: the fields exist and are inside the window.
            let base_id = egui::Id::unique("editor.base_url");
            let key_id = egui::Id::unique("editor.api_key");
            let base = ctx
                .read_response(base_id)
                .expect("the Base URL field must be rendered");
            let key = ctx
                .read_response(key_id)
                .expect("the API Key field must be rendered");
            assert!(
                screen.contains_rect(base.rect),
                "the Base URL field is outside the {size:?} window: {:?}",
                base.rect
            );
            assert!(
                screen.contains_rect(key.rect),
                "the API Key field is outside the {size:?} window: {:?}",
                key.rect
            );
            assert!(
                base.rect.width() > 100.0 && key.rect.width() > 100.0,
                "the fields must be wide enough to type into: {:?} / {:?}",
                base.rect,
                key.rect
            );
            // The fields must be on their own lines, not squeezed next to
            // each other: that is what pushed them off the window.
            assert!(
                (key.rect.min.y - base.rect.min.y).abs() > 10.0,
                "the fields must be stacked vertically: {:?} / {:?}",
                base.rect,
                key.rect
            );
            let save = ctx
                .read_response(egui::Id::unique("editor.models"))
                .expect("the model alias field must be rendered");
            if size.1 >= 720.0 {
                // The bottom of the editor (and with it the save button) must
                // be visible without scrolling.
                assert!(
                    screen.contains_rect(save.rect),
                    "the bottom of the editor is outside the {size:?} window: {:?}",
                    save.rect
                );
            }
        }

        // The typing below happens in its own context: it needs the memory of
        // the window to know which field has the focus.
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, 720.0));
        let base_id = egui::Id::unique("editor.base_url");
        let key_id = egui::Id::unique("editor.api_key");

        // 2) Typing into the Base URL field must change the draft.
        ctx.memory_mut(|m| m.request_focus(base_id));
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(screen);
        input.events.push(egui::Event::Text("Z".to_string()));
        ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();
        assert!(
            app.draft[0].base_url.contains('Z'),
            "typing into the Base URL field must change the draft, got {:?}",
            app.draft[0].base_url
        );

        // 3) The masked API key field accepts input as well.
        ctx.memory_mut(|m| m.request_focus(key_id));
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(screen);
        input.events.push(egui::Event::Text("K".to_string()));
        ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();
        assert!(
            app.draft[0].api_key.contains('K'),
            "typing into the API Key field must change the draft, got {:?}",
            app.draft[0].api_key
        );
    }

    /// Ctrl+V must land in the field the user is editing.
    ///
    /// The paste itself is produced by egui-winit from the OS clipboard; the
    /// field must take the text over, whatever the field is.
    #[test]
    fn pasting_lands_in_the_focused_field() {
        let mut app = headless_app();
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, 720.0));

        for (id, check) in [
            (egui::Id::unique("editor.base_url"), 0usize),
            (egui::Id::unique("editor.api_key"), 1usize),
        ] {
            ctx.memory_mut(|m| m.request_focus(id));
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(screen);
            input.events.push(egui::Event::Paste("PASTED".into()));
            ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();

            let draft = if check == 0 {
                &app.draft[0].base_url
            } else {
                &app.draft[0].api_key
            };
            assert!(
                draft.contains("PASTED"),
                "the pasted text must reach the field {id:?}, got {draft:?}"
            );
        }
    }

    /// The real Windows clipboard must be reachable.
    ///
    /// Without the `clipboard` feature egui-winit falls back to a clipboard
    /// that only lives inside this process: Ctrl+V then pastes nothing at
    /// all, because the text was never read from the system clipboard.
    #[test]
    #[cfg(windows)]
    fn the_system_clipboard_is_reachable() {
        let mut clip = arboard::Clipboard::new().expect("the Windows clipboard must open");
        // Whatever another process put there has to be visible to us.
        let external = clip.get_text().ok();
        eprintln!("clipboard now holds: {external:?}");
        let marker = format!("local-api-switch-clipboard-{}", std::process::id());
        clip.set_text(marker.clone()).expect("the clipboard must be writable");
        assert_eq!(
            clip.get_text().ok().as_deref(),
            Some(marker.as_str()),
            "the clipboard must round-trip through the system clipboard"
        );
    }

    /// The connectivity test button must be there and must really start the
    /// test.
    ///
    /// The button is looked up the way a user finds it: by clicking. The
    /// settings window is rendered headlessly, the click is simulated on a
    /// grid until the test starts - if the button were missing, moved out of
    /// the window or wired to nothing, this test would never find it.
    #[test]
    fn the_connectivity_test_button_starts_the_test() {
        let mut app = headless_app();
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, 720.0));

        // The hunt clicks around the window: it must not touch the
        // configuration of the user.
        let _guard = TempAppData::new();

        // The first frame establishes the layout of the window.
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(screen);
        ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();

        let name = ctx
            .read_response(egui::Id::unique("editor.name"))
            .expect("the name field must be rendered")
            .rect;
        let top = ctx
            .read_response(egui::Id::unique("top.bind"))
            .expect("the listen address field must be rendered")
            .rect;

        // The header of the editor sits between the top bar and the name
        // field; the buttons in it are aligned to the right.
        let mut found = None;
        'outer: for y in (top.max.y as i32 + 6..=name.min.y as i32 - 6).step_by(5) {
            for x in (name.min.x as i32 - 40..=screen.max.x as i32 - 12).step_by(8) {
                let pos = egui::pos2(x as f32, y as f32);
                let mut input = egui::RawInput::default();
                input.screen_rect = Some(screen);
                input.events.push(egui::Event::PointerMoved(pos));
                input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                });
                input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
                ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();
                if app.probe.is_some() {
                    found = Some(pos);
                    break 'outer;
                }
            }
        }

        let pos = found.expect("the test button must be there and must start the test");
        eprintln!("the connectivity test button was found at {pos:?}");
        eprintln!(
            "anchors: top {top:?} name {name:?} base {:?}",
            ctx.read_response(egui::Id::unique("editor.base_url"))
                .expect("the Base URL field must be rendered")
                .rect
        );
        let probe = app.probe.as_ref().expect("the test must have been started");
        assert_eq!(probe.upstream_id, app.draft[0].id);
    }

    /// The connectivity test must really run and its answer must come back
    /// to the window.
    ///
    /// The test is started with the values of the editor, runs on the proxy
    /// runtime and reports its result through the event channel, so the button
    /// has to end up showing an answer instead of spinning forever.
    #[test]
    fn the_connectivity_test_reports_the_result_of_the_upstream() {
        let mut app = headless_app();
        // Nothing listens on port 1: the probe must report "cannot connect".
        app.draft[0].base_url = "http://127.0.0.1:1/v1".into();

        let runtime = tokio::runtime::Runtime::new().expect("a runtime must be constructible");
        app.runtime = Some(runtime.handle().clone());

        app.start_probe();
        let probe = app.probe.as_ref().expect("the test must have been started");
        assert!(probe.running, "the test must be running right after the click");
        assert_eq!(probe.upstream_id, app.draft[0].id);

        // Wait for the answer of the background task.
        let ctx = egui::Context::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_events(&ctx);
            let done = app
                .probe
                .as_ref()
                .map(|p| !p.running && p.outcome.is_some())
                .unwrap_or(false);
            if done {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the connectivity test must report a result"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let probe = app.probe.as_ref().expect("the test state must be kept");
        let outcome = probe.outcome.as_ref().expect("the result must be kept");
        assert_eq!(
            outcome.kind,
            crate::probe::ProbeKind::Unreachable,
            "a dead host must be reported as unreachable: {outcome:?}"
        );
        // The answer must also be readable as a sentence.
        let (text, _) = probe_summary(outcome);
        assert!(!text.is_empty(), "the result must have a text");
        assert!(
            probe_tooltip(outcome).contains("127.0.0.1:1"),
            "the tooltip must name the tested URL"
        );

        // The line with the answer must not push the editor out of the window.
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, 720.0));
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(screen);
        ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();
        let base = ctx
            .read_response(egui::Id::unique("editor.base_url"))
            .expect("the Base URL field must be rendered")
            .rect;
        let models = ctx
            .read_response(egui::Id::unique("editor.models"))
            .expect("the model alias field must be rendered")
            .rect;
        assert!(
            screen.contains_rect(base) && screen.contains_rect(models),
            "the editor must stay inside the window: {base:?} / {models:?}"
        );
    }

    /// The different answers of a connectivity test must be told apart.
    #[test]
    fn the_connectivity_result_is_reported_in_words() {
        let make = |kind, status| crate::probe::ProbeOutcome {
            kind,
            status,
            latency_ms: 42,
            error: None,
            url: "http://127.0.0.1:4000/v1/models".into(),
            body: String::new(),
            models: Vec::new(),
        };
        let (ok, _) = probe_summary(&make(crate::probe::ProbeKind::Ok, Some(200)));
        assert!(ok.contains("200"), "the status must be shown: {ok}");
        let (denied, _) = probe_summary(&make(crate::probe::ProbeKind::Unauthorized, Some(401)));
        assert!(denied.contains("401"), "the status must be shown: {denied}");
        let (missing, _) = probe_summary(&make(crate::probe::ProbeKind::NotFound, Some(404)));
        assert!(missing.contains("404"), "the status must be shown: {missing}");
        let (broken, _) = probe_summary(&make(crate::probe::ProbeKind::Unreachable, None));
        assert!(!broken.is_empty(), "even a dead host must be described");
    }

    /// Picking a model only writes its alias line.
    ///
    /// Bug report: "let the settings page fetch the models of the upstream so
    /// they can be picked". A pick must not turn into a whitelist: a model
    /// without an alias is passed through unchanged.
    #[test]
    fn picking_a_model_writes_one_alias_line_and_dropping_it_removes_it() {
        assert_eq!(toggle_alias("", "gpt-4o"), "gpt-4o=gpt-4o\n");
        assert_eq!(
            toggle_alias("gpt-4o=gpt-4o\n", "gpt-4o"),
            "",
            "picking the model again must take its line away"
        );
        assert_eq!(
            toggle_alias("mine=real\n", "gpt-4o"),
            "mine=real\ngpt-4o=gpt-4o\n",
            "the line of another alias must be kept"
        );
        assert_eq!(
            toggle_alias("gpt-4o=gpt-4o\nother=other\n", "gpt-4o"),
            "other=other\n",
            "only the own line must be dropped"
        );
        assert_eq!(
            toggle_alias("gpt-4o=gpt-4o", "gpt-4o"),
            "",
            "a text without a trailing line break is handled too"
        );
    }

    /// The alias text of the editor is what the forwarder gets: the generated
    /// line has to parse back to the model name, otherwise the pick would look
    /// like it worked and change nothing.
    #[test]
    fn a_picked_model_is_readable_as_a_model_alias() {
        let text = toggle_alias("", "llama-3.1-70b");
        assert_eq!(text_to_kv(&text), text_to_kv("llama-3.1-70b=llama-3.1-70b"));

        let picked = toggle_alias("a=a\n", "llama-3.1-70b");
        let map = text_to_kv(&picked);
        assert_eq!(map.len(), 2, "both models must be aliased: {picked}");
        assert_eq!(
            map.get("llama-3.1-70b").map(String::as_str),
            Some("llama-3.1-70b")
        );
    }

    /// The model list belongs to the upstream that is being edited: switching
    /// the editor to another upstream must not keep the list of the old one.
    #[test]
    fn the_model_list_of_another_upstream_is_not_reused() {
        let mut app = headless_app();
        app.models_ui = Some(ModelsUi {
            upstream_id: app.draft[0].id.clone(),
            running: false,
            models: vec!["gpt-4o".into()],
            error: None,
        });
        app.load_editor();
        assert!(
            app.models_ui.is_some(),
            "the list of the upstream in the editor must survive a reload"
        );

        app.draft.push(Upstream::new("Second", "http://127.0.0.1:4000/v1"));
        app.selected = app.draft.len() - 1;
        app.load_editor();
        let shown = app
            .models_ui
            .as_ref()
            .map(|m| (m.upstream_id.clone(), m.models.clone(), m.error.clone()))
            .unwrap_or_default();
        assert_ne!(
            shown.1,
            vec!["gpt-4o".to_string()],
            "the model list of another upstream must not be shown here: {shown:?}"
        );
        assert_eq!(shown.0, app.draft[app.selected].id, "the list belongs to the upstream in the editor");
    }

    /// The model list must really be clickable: a click on a model has to end
    /// up as an alias line in the editor.
    ///
    /// The window is rendered headlessly, so the click is hunted over the
    /// rows below the alias field - if the list did not draw itself, or a click
    /// did not reach the checkbox, this test would never find its match.
    #[test]
    fn clicking_a_model_in_the_list_adds_its_alias() {
        let mut app = headless_app();
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, 720.0));

        // The upstream answers with a model list; the request itself does not
        // run here - the list is put into the window directly.
        app.models_ui = Some(ModelsUi {
            upstream_id: app.draft[0].id.clone(),
            running: false,
            models: vec!["gpt-4o".into(), "gpt-4o-mini".into()],
            error: None,
        });

        let render = |app: &mut TrayApp, ctx: &egui::Context| {
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(screen);
            ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();
        };
        render(&mut app, &ctx);

        let models = ctx
            .read_response(egui::Id::unique("editor.models"))
            .expect("the alias field must be rendered")
            .rect;
        assert!(
            screen.contains_rect(models),
            "the alias field must be inside the window: {models:?}"
        );

        // The list sits below the alias field: hunt the rows there.
        let mut found = None;
        for y in (models.max.y as i32 + 4..=screen.max.y as i32 - 8).step_by(6) {
            for x in (models.min.x as i32 - 100..=models.min.x as i32 + 260).step_by(8) {
                let pos = egui::pos2(x as f32, y as f32);
                let mut input = egui::RawInput::default();
                input.screen_rect = Some(screen);
                input.events.push(egui::Event::PointerMoved(pos));
                input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                });
                input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
                ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();
                if text_to_kv(&app.models_text).contains_key("gpt-4o") {
                    found = Some(pos);
                    break;
                }
                // A stray click on the fetch button takes the list away; it has
                // to come back so the hunt can go on.
                if let Some(list) = app.models_ui.as_mut() {
                    if list.error.is_some() || list.models.is_empty() {
                        list.models = vec!["gpt-4o".into(), "gpt-4o-mini".into()];
                        list.error = None;
                    }
                }
            }
            if found.is_some() {
                break;
            }
        }

        let pos = found.expect("clicking a model must write its alias line");
        let aliases = text_to_kv(&app.models_text);
        assert_eq!(
            aliases.get("gpt-4o").map(String::as_str),
            Some("gpt-4o"),
            "the picked model must be aliased, and only that: {aliases:?}"
        );
        assert_eq!(
            aliases.len(),
            1,
            "a click must not write the other model too: {aliases:?}"
        );
        eprintln!("the model row was clicked at {pos:?}");
    }

    /// The tooltip of the tray icon must name the API that is in use.
    ///
    /// The mouse resting on the tray icon is the question "which upstream am
    /// I talking to right now?" - the answer belongs into the tooltip.
    #[test]
    fn the_tray_tooltip_names_the_api_in_use() {
        let app = headless_app();
        let tooltip = app.tooltip_text();
        assert!(
            tooltip.contains("Test upstream"),
            "the tooltip must name the upstream in use: {tooltip}"
        );
        let hidden = app.hidden_tooltip_text();
        assert!(
            hidden.contains("Test upstream"),
            "the tooltip of the hidden window must name it as well: {hidden}"
        );

        // Switching the upstream changes the name in the tooltip.
        let second = Upstream::new("Second upstream", "http://127.0.0.1:4000/v1");
        let second_id = second.id.clone();
        {
            let mut cfg = app.state.config.write();
            cfg.upstreams.push(second);
            cfg.active_id = second_id;
        }
        let tooltip = app.tooltip_text();
        assert!(
            tooltip.contains("Second upstream") && !tooltip.contains("Test upstream"),
            "the tooltip must follow the switch: {tooltip}"
        );
    }

    /// The window must stay compact.
    /// The explanations were moved into hover tooltips, so the window itself
    /// must show only the controls - and everything has to fit into it without
    /// scrolling.
    #[test]
    fn the_window_stays_compact() {
        let mut app = headless_app();
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, 720.0));
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(screen);
        ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();

        // Every control of the editor and of the top bar is inside the window.
        for id in [
            "top.bind",
            "editor.name",
            "editor.base_url",
            "editor.api_key",
            "editor.headers",
            "editor.models",
        ] {
            let rect = ctx
                .read_response(egui::Id::unique(id))
                .unwrap_or_else(|| panic!("the {id} field must be rendered"))
                .rect;
            assert!(
                screen.contains_rect(rect),
                "the {id} field is outside the window: {rect:?}"
            );
        }

        // The last row of the editor ends far above the bottom of the window:
        // there is no room left for a wall of explanation text.
        let models = ctx
            .read_response(egui::Id::unique("editor.models"))
            .expect("the model alias field must be rendered")
            .rect;
        assert!(
            models.max.y < screen.max.y - 150.0,
            "the editor still fills the window: {models:?}"
        );
    }

    /// The editor must take the whole right hand side of the window.
    ///
    /// Bug report: "the right hand side of the editor is not filled, there is a
    /// lot of empty space". A card that only holds the fields is as wide as the
    /// fields are, so the fields have to stretch to the edge of the window.
    #[test]
    fn the_editor_fills_the_right_hand_side() {
        let mut app = headless_app();
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, 720.0));
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(screen);
        ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();

        let name = ctx
            .read_response(egui::Id::unique("editor.name"))
            .expect("the name field must be rendered")
            .rect;
        let headers = ctx
            .read_response(egui::Id::unique("editor.headers"))
            .expect("the headers field must be rendered")
            .rect;

        // The fields reach the right edge of the window.
        assert!(
            name.max.x >= screen.max.x - 30.0,
            "the editor does not reach the right edge: {name:?}"
        );
        // The right hand side of the window is not empty any more.
        assert!(
            name.width() > 400.0,
            "the field stays narrow and leaves the window empty: {name:?}"
        );
        // The wide fields share the same right edge.
        assert!(
            (headers.max.x - name.max.x).abs() < 12.0,
            "the fields are not lined up: {name:?} {headers:?}"
        );
    }

    /// A long model list must use the room that is left in the window.
    #[test]
    fn a_long_model_list_grows_into_the_free_room() {
        // A list with a few models stays as high as the models are.
        assert!(model_list_height(2, 260.0) < 100.0);
        // A long list takes the whole room that is left below it.
        assert_eq!(model_list_height(30, 260.0), 260.0);
        // And never more than the room.
        assert_eq!(model_list_height(200, 120.0), 120.0);
    }

    /// The room below the model list is measured from the top of the page.
    ///
    /// The page scrolls, so the content and the top of the page move together:
    /// the room that is left below the list stays the same however far the page
    /// is scrolled. A room that is measured from the bottom of the window
    /// would grow with every scroll and the page would never end.
    #[test]
    fn the_room_is_the_same_wherever_the_page_is_scrolled() {
        // A window of 700 pixels, the model list 438 pixels below the top of
        // the page.
        let page = PageRoom {
            top: 0.0,
            height: 700.0,
            bottom: 700.0,
        };
        let room = page.under(438.0);
        // The room must not be clamped here: a clamped room would hide a room
        // that is measured in the wrong coordinates.
        assert!(
            room > 90.0,
            "the room is clamped, so this test proves nothing: {room}"
        );
        // The page was scrolled down by 120: the content moved up by 120 and
        // the top of the page moved up with it, the window stayed where it is.
        let scrolled = PageRoom {
            top: 0.0 - 120.0,
            height: 700.0,
            bottom: 700.0,
        };
        assert_eq!(scrolled.under(438.0 - 120.0), room);
        // The room is never negative: a list always has some space.
        assert!(page.under(10_000.0) >= 90.0);
    }

    /// The model list must not grow while the page is scrolled.
    ///
    /// The page is drawn in a scrolled state here, so the room that is left
    /// below the model list has to stay the same - otherwise the list grows
    /// with every scroll and the page gets longer and longer.
    #[test]
    fn the_model_list_does_not_grow_while_the_page_is_scrolled() {
        let mut app = headless_app();
        let ctx = egui::Context::default();
        // A window that is tall enough for the room below the list to be
        // bigger than the minimum: in a short window the room is clamped and
        // every scroll would look the same.
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, 700.0));
        app.models_ui = Some(ModelsUi {
            upstream_id: app.draft[0].id.clone(),
            running: false,
            models: (0..30).map(|i| format!("model-{i:02}")).collect(),
            error: None,
        });

        let render = |app: &mut TrayApp, ctx: &egui::Context, scroll: f32| {
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(screen);
            input.time = Some(0.0);
            input.predicted_dt = 0.05;
            ctx.run_ui(input, |ui| app.draw_page(ui, scroll)).textures_delta.clear();
        };

        render(&mut app, &ctx, 0.0);
        let room_before = app.model_room;
        let name_before = ctx
            .read_response(egui::Id::unique("editor.name"))
            .expect("the name field must be rendered")
            .rect;
        assert!(
            room_before > 90.0,
            "the room is clamped, so this test proves nothing: {room_before}"
        );

        // Draw the page scrolled down by 120 pixels. The first frame only
        // remembers the new scroll position, the second one uses it.
        render(&mut app, &ctx, 120.0);
        render(&mut app, &ctx, 120.0);

        let name_after = ctx
            .read_response(egui::Id::unique("editor.name"))
            .expect("the name field must be rendered")
            .rect;
        assert!(
            name_after.max.y < name_before.max.y - 10.0,
            "the page did not scroll, so this test proves nothing: {name_before:?} {name_after:?}"
        );
        assert!(
            (app.model_room - room_before).abs() < 0.5,
            "the room below the model list must not change when the page is scrolled: \
             {room_before} -> {}",
            app.model_room
        );
    }

    /// The model list must fill the room that is left in the window.
    ///
    /// Bug report: "the upstream has a lot of models, but the right hand side
    /// of the window still has a lot of empty space". A long list has to reach
    /// the bottom of the window, and it may never be taller than the room.
    #[test]
    fn the_model_list_fills_the_room_down_to_the_bottom() {
        let mut app = headless_app();
        let ctx = egui::Context::default();
        let height = 700.0;
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, height));
        app.models_ui = Some(ModelsUi {
            upstream_id: app.draft[0].id.clone(),
            running: false,
            models: (0..30).map(|i| format!("model-{i:02}")).collect(),
            error: None,
        });

        let mut input = egui::RawInput::default();
        input.screen_rect = Some(screen);
        ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();

        let list = app.model_list_rect;
        // The list takes the whole room that is left below the fields, so it
        // reaches the bottom of the window and leaves only a small margin.
        assert!(
            list.max.y > height - 40.0 && list.max.y <= height - 8.0,
            "the model list must reach the bottom of the window: {list:?}"
        );
        // And it is never taller than that room.
        assert!(
            list.height() <= app.model_room + 1.0,
            "the model list is taller than the room: {list:?} room {}",
            app.model_room
        );
    }

    /// The layout of the beautified window: the upstream list keeps a column
    /// of its own on the left and the editor sits next to it, with its fields
    /// stacked one under the other and lined up on the same label column.
    #[test]
    fn the_sidebar_and_the_editor_do_not_overlap() {
        let mut app = headless_app();
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(980.0, 720.0));
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(screen);
        ctx.run_ui(input, |ui| app.draw_ui(ui)).textures_delta.clear();

        let rect_of = |id: &str| {
            ctx.read_response(egui::Id::unique(id))
                .unwrap_or_else(|| panic!("the {id} field must be rendered"))
                .rect
        };
        let name = rect_of("editor.name");
        let base_url = rect_of("editor.base_url");
        let api_key = rect_of("editor.api_key");

        // The editor starts right of the fixed sidebar column.
        assert!(
            name.min.x >= SIDEBAR_WIDTH,
            "the editor runs into the sidebar: {name:?}"
        );

        // The fields are stacked, never side by side.
        assert!(
            base_url.min.y >= name.max.y - 1.0,
            "the base url sits next to the name: {name:?} {base_url:?}"
        );
        assert!(
            api_key.min.y >= base_url.max.y - 1.0,
            "the api key sits next to the base url: {base_url:?} {api_key:?}"
        );

        // All of them start on the same label column.
        assert!(
            (name.min.x - base_url.min.x).abs() < 1.0
                && (base_url.min.x - api_key.min.x).abs() < 1.0,
            "the fields are not aligned: {name:?} {base_url:?} {api_key:?}"
        );
    }

    /// What was typed in the editor must reach the configuration that is
    /// written to disk, and the API key must stay in plain text in memory
    /// (it is encrypted only on the way to the disk).
    #[test]
    fn edited_upstream_reaches_the_configuration() {
        let mut app = headless_app();
        app.draft[0].base_url = "http://new.example:9000/v1".into();
        app.draft[0].api_key = "sk-brand-new".into();

        let cfg = app.draft_config("127.0.0.1".into());
        assert_eq!(cfg.upstreams[0].base_url, "http://new.example:9000/v1");
        assert_eq!(cfg.upstreams[0].api_key, "sk-brand-new");
        assert_eq!(cfg.upstreams[0].id, app.draft[0].id);
        assert_eq!(cfg.active_id, app.draft[0].id);
    }

    /// The close button of the window must hide the window to the tray.
    ///
    /// Bug report: "the settings window cannot be closed". The close request
    /// has to be turned into a hide, the close itself has to be cancelled
    /// (otherwise the app would quit), and the window must not be shown again
    /// by the next frame.
    #[test]
    fn a_close_request_hides_the_window_to_the_tray() {
        let mut app = headless_app();
        let ctx = egui::Context::default();

        let mut raw = egui::RawInput::default();
        raw.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                events: vec![egui::ViewportEvent::Close],
                ..Default::default()
            },
        );
        let mut output = ctx.run_ui(raw, |ui| {
            app.handle_close_request(ui.ctx());
        });
        output.textures_delta.clear();

        assert!(
            !app.window_shown,
            "the window must be hidden after a close request"
        );
        assert!(
            !app.pending_restore,
            "a hidden window must not be restored again"
        );
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(
            commands.contains(&egui::ViewportCommand::CancelClose),
            "the close request must be cancelled, otherwise the app quits: {commands:?}"
        );
        assert!(
            commands.contains(&egui::ViewportCommand::Visible(false)),
            "the window must be hidden: {commands:?}"
        );
    }

    /// The window the tray brought back must stay on screen.
    ///
    /// Bug report: "after clicking the minimize button the window is gone, and
    /// the settings entry of the tray menu does not bring it back". The tray
    /// thread shows the window on its own, so the egui loop must not hide it
    /// again in the very same frame.
    #[test]
    fn the_window_the_tray_brought_back_is_not_hidden_again() {
        let mut app = headless_app();
        let ctx = egui::Context::default();

        // The window sits in the tray and the tray thread brings it back.
        app.window_shown = false;
        app.open_requested.store(true, Ordering::Release);

        assert!(
            app.take_open_request(),
            "the signal of the tray thread must be taken over"
        );
        assert!(
            app.window_shown,
            "the window that the tray showed counts as shown"
        );

        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.keep_hidden_until_opened(ui.ctx());
        });
        output.textures_delta.clear();

        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(
            !commands.contains(&egui::ViewportCommand::Visible(false)),
            "the window must not be hidden again right after the tray showed it: {commands:?}"
        );
    }

    /// The artwork is embedded in the executable: if it cannot be decoded, the
    /// tray would silently fall back to a plain blue badge.
    #[test]
    fn embedded_icons_decode() {
        let tray = image::load_from_memory(include_bytes!("../assets/icon-32.png"))
            .expect("the embedded tray icon must decode");
        assert_eq!((tray.width(), tray.height()), (32, 32));
        assert!(icon_from_png(include_bytes!("../assets/icon-32.png")).is_some());

        let window = window_icon().expect("the embedded window icon must decode");
        assert_eq!((window.width, window.height), (256, 256));
        assert_eq!(window.rgba.len(), 256 * 256 * 4);
    }

    /// The tray menu is the only way to switch upstreams, so the id -> action
    /// mapping must be exact: a wrong mapping switches the wrong upstream or
    /// quits the app by accident.
    #[test]
    fn maps_menu_ids_to_actions() {
        assert_eq!(
            parse_menu_action("upstream::u123"),
            Some(MenuAction::SelectUpstream("u123".into()))
        );
        assert_eq!(parse_menu_action(MENU_SETTINGS), Some(MenuAction::OpenSettings));
        assert_eq!(
            parse_menu_action(MENU_AUTOSTART),
            Some(MenuAction::ToggleAutostart)
        );
        assert_eq!(parse_menu_action(MENU_QUIT), Some(MenuAction::Quit));
        // Foreign or malformed ids must never be treated as an upstream.
        assert_eq!(parse_menu_action("upstream::"), None);
        assert_eq!(parse_menu_action("something-else"), None);
        assert_eq!(parse_menu_action(""), None);
    }

    /// The language entries of the tray menu must map to exactly one language
    /// each; an unknown code may not silently fall back to a language.
    #[test]
    fn maps_language_menu_ids() {
        assert_eq!(parse_menu_action("lang::zh"), Some(MenuAction::SetLang(Lang::Zh)));
        assert_eq!(parse_menu_action("lang::en"), Some(MenuAction::SetLang(Lang::En)));
        assert_eq!(parse_menu_action("lang::"), None);
        assert_eq!(parse_menu_action("lang::klingon"), None);
    }

    /// The key/value editor is how headers and model aliases are entered; a
    /// parsing slip here silently drops configuration.
    #[test]
    fn kv_editor_round_trips() {
        let mut map = HashMap::new();
        map.insert("X-Custom".to_string(), "v1".to_string());
        map.insert("Content-Type".to_string(), "application/json".to_string());
        let text = kv_to_text(&map);
        assert_eq!(text_to_kv(&text), map);
        // Comments and blank lines are ignored; keys and values are trimmed.
        let parsed = text_to_kv("# comment\n\nA = 1\nB=2\nbroken-line\n");
        assert_eq!(parsed.get("A").map(String::as_str), Some("1"));
        assert_eq!(parsed.get("B").map(String::as_str), Some("2"));
        assert_eq!(parsed.len(), 2);
    }

    /// The preset names follow the interface language.
    #[test]
    fn preset_names_follow_the_language() {
        assert_eq!(preset_name(2, Lang::Zh), "OpenAI 兼容通用");
        assert_eq!(preset_name(2, Lang::En), "Generic OpenAI-compatible");
    }
}
