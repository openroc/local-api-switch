use crate::config::{set_auto_start, Config, Upstream};
use crate::proxy::ProxyState;
use anyhow::Result;
use eframe::egui;
use std::collections::HashMap;
use std::sync::{mpsc::{channel, Receiver}, Arc, Mutex};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub const MENU_SETTINGS: &str = "settings";
pub const MENU_QUIT: &str = "quit";
pub const MENU_AUTOSTART: &str = "autostart";
pub const MENU_PREFIX: &str = "upstream::";

/// Events coming from the tray icon / tray menu.
///
/// `muda` and `tray-icon` stop feeding their own `receiver()` channels as soon
/// as an event handler is installed, so every event is funnelled through this
/// private channel and picked up by the egui event loop.
enum UiEvent {
    Menu(String),
    TrayClick,
}

const PRESETS: &[(&str, &str, &str, &str)] = &[
    ("One API", "https://your-one-api-host/v1", "Authorization", "Bearer "),
    ("AMD (aimlapi)", "https://api.aimlapi.com/v1", "Authorization", "Bearer "),
    ("OpenAI 兼容通用", "https://api.openai.com/v1", "Authorization", "Bearer "),
];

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
        crate::config::log_line(&format!(
            "字体 {file} 已载入但缺少中文字形，尝试下一个候选字体"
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
    match id {
        MENU_SETTINGS => Some(MenuAction::OpenSettings),
        MENU_AUTOSTART => Some(MenuAction::ToggleAutostart),
        MENU_QUIT => Some(MenuAction::Quit),
        _ => None,
    }
}

struct TrayApp {
    state: Arc<ProxyState>,
    rx: Receiver<UiEvent>,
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
    draft_autostart: bool,
    headers_text: String,
    models_text: String,
    preset_idx: usize,
    /// Set once the user asked for a real shutdown; the window close request
    /// is then honoured instead of being turned into "hide to tray".
    quitting: bool,
    /// Set once the settings window was opened on purpose. Until then the
    /// window must stay in the tray: eframe shows the window after the first
    /// frame regardless of `with_visible(false)`.
    window_shown: bool,
}

pub fn run(state: Arc<ProxyState>, start_warning: Option<String>) -> Result<()> {
    let (tx, rx) = channel::<UiEvent>();
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));

    {
        let tx = tx.clone();
        let slot = ctx_slot.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |ev| {
            let _ = tx.send(UiEvent::Menu(ev.id.0.clone()));
            wake(&slot);
        })));
    }
    {
        let tx = tx.clone();
        let slot = ctx_slot.clone();
        TrayIconEvent::set_event_handler(Some(move |ev| {
            if let TrayIconEvent::Click { button, button_state, .. } = ev {
                if button == MouseButton::Left && button_state == MouseButtonState::Down {
                    let _ = tx.send(UiEvent::TrayClick);
                }
            }
            wake(&slot);
        }));
    }
    drop(tx);

    let cfg = state.config.read().clone();
    let icon = make_icon();
    let menu = build_menu(&cfg);
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_icon(icon)
        .with_tooltip(format!("local-api-switch · 127.0.0.1:{}", cfg.port))
        .with_menu_on_left_click(false)
        .build()?;

    let headers_text = kv_to_text(&cfg.upstreams.first().map(|u| u.headers.clone()).unwrap_or_default());
    let models_text = kv_to_text(&cfg.upstreams.first().map(|u| u.model_map.clone()).unwrap_or_default());
    let mut app = TrayApp {
        draft: cfg.upstreams.clone(),
        draft_active_id: cfg.active_id.clone(),
        draft_port: cfg.port,
        draft_autostart: cfg.auto_start,
        selected: 0,
        state,
        rx,
        tray: Some(tray),
        ctx: None,
        menu: Some(menu),
        error: start_warning,
        notice: None,
        headers_text,
        models_text,
        preset_idx: 0,
        quitting: false,
        window_shown: false,
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([860.0, 620.0])
            .with_title("API 转发层设置")
            .with_visible(false)
            .with_taskbar(false),
        ..Default::default()
    };

    let slot = ctx_slot.clone();
    eframe::run_native(
        "API 转发层设置",
        options,
        Box::new(move |cc| {
            app.ctx = Some(cc.egui_ctx.clone());
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(cc.egui_ctx.clone());
            }
            match install_cjk_font(&cc.egui_ctx) {
                Some(file) => crate::config::log_line(&format!("中文字体已载入: {file}")),
                None => crate::config::log_line(
                    "未找到可用的中文字体，界面中的中文可能显示为方块",
                ),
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

fn make_icon() -> Icon {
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
        let _ = menu.append(&MenuItem::new("(未配置上游，点「设置」添加)", true, None));
    } else {
        let submenu = Submenu::new("选择上游", true);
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
    let _ = menu.append(&MenuItem::with_id(MENU_SETTINGS, "设置…", true, None));
    let autostart = CheckMenuItem::builder()
        .id(MenuId::new(MENU_AUTOSTART))
        .text("开机自启")
        .checked(cfg.auto_start)
        .build();
    let _ = menu.append(&autostart);
    let _ = menu.append(&MenuItem::with_id(MENU_QUIT, "退出", true, None));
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

impl TrayApp {
    fn sync_from_config(&mut self) {
        let cfg = self.state.config.read().clone();
        self.draft_active_id = cfg.active_id.clone();
        self.draft = cfg.upstreams.clone();
        self.draft_port = cfg.port;
        self.draft_autostart = cfg.auto_start;
        if self.selected >= self.draft.len() {
            self.selected = self.draft.len().saturating_sub(1);
        }
        self.load_editor();
        self.refresh_menu(&cfg);
    }

    fn load_editor(&mut self) {
        if let Some(u) = self.draft.get(self.selected) {
            self.headers_text = kv_to_text(&u.headers);
            self.models_text = kv_to_text(&u.model_map);
        } else {
            self.headers_text.clear();
            self.models_text.clear();
        }
    }

    fn save_editor(&mut self) {
        if let Some(u) = self.draft.get_mut(self.selected) {
            u.headers = text_to_kv(&self.headers_text);
            u.model_map = text_to_kv(&self.models_text);
        }
    }

    fn refresh_menu(&mut self, cfg: &Config) {
        let menu = build_menu(cfg);
        let bound = self
            .state
            .status
            .read()
            .bound
            .map(|a| a.port().to_string())
            .unwrap_or_else(|| cfg.port.to_string());
        if let Some(tray) = &self.tray {
            let _ = tray.set_menu(Some(Box::new(menu.clone())));
            let _ = tray.set_tooltip(Some(format!("local-api-switch · 127.0.0.1:{bound}")));
        }
        self.menu = Some(menu);
    }

    fn show_window(&mut self) {
        self.window_shown = true;
        if let Some(ctx) = &self.ctx {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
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
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.quitting {
            return;
        }
        let requested = ctx.input(|i| i.viewport().close_requested());
        if requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.window_shown = false;
            self.notice = Some("窗口已隐藏到托盘（托盘图标可再次打开，菜单「退出」可彻底关闭）".into());
        }
    }

    fn save_draft(&mut self) {
        match self.try_save_draft() {
            Ok(warning) => {
                self.error = warning;
                self.notice = Some("已保存，转发层已生效".into());
            }
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                self.notice = None;
            }
        }
    }

    /// Persist the draft. Returns `Ok(Some(warning))` when the configuration was
    /// saved but a side task (boot autostart) failed.
    fn try_save_draft(&mut self) -> Result<Option<String>> {
        self.save_editor();
        let mut cfg = Config {
            port: self.draft_port,
            bind: self.state.config.read().bind.clone(),
            upstreams: self.draft.clone(),
            active_id: self.draft_active_id.clone(),
            auto_start: self.draft_autostart,
            log_requests: self.state.config.read().log_requests,
        };
        if cfg.active_id.is_empty() || !cfg.upstreams.iter().any(|u| u.id == cfg.active_id) {
            cfg.active_id = cfg.upstreams.first().map(|u| u.id.clone()).unwrap_or_default();
        }
        // A failing autostart toggle must not block the upstream configuration.
        let mut warning = None;
        if let Err(e) = set_auto_start(cfg.auto_start) {
            warning = Some(format!("开机自启设置失败（上游配置已正常保存）: {e:#}"));
            cfg.auto_start = self.state.config.read().auto_start;
        }
        cfg.save()?;
        *self.state.config.write() = cfg.clone();
        self.draft = cfg.upstreams.clone();
        self.draft_active_id = cfg.active_id.clone();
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
            self.error = Some(format!("保存选择失败: {e:#}"));
            return;
        }
        self.refresh_menu(&cfg);
        self.draft_active_id = id.to_string();
        self.error = None;
        self.notice = Some(format!("已切换到上游：{name}"));
    }

    fn toggle_autostart(&mut self) {
        let current = self.state.config.read().auto_start;
        let next = !current;
        if let Err(e) = set_auto_start(next) {
            self.error = Some(format!("设置开机自启失败: {e:#}"));
            return;
        }
        let cfg = {
            let mut guard = self.state.config.write();
            guard.auto_start = next;
            guard.clone()
        };
        if let Err(e) = cfg.save() {
            self.error = Some(format!("保存自启状态失败: {e:#}"));
            return;
        }
        self.draft_autostart = next;
        self.refresh_menu(&cfg);
        self.error = None;
        self.notice = Some(if next {
            "已开启开机自启".into()
        } else {
            "已关闭开机自启".into()
        });
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::Menu(id) => match parse_menu_action(&id) {
                    Some(MenuAction::SelectUpstream(uid)) => {
                        crate::config::log_line(&format!("托盘菜单：切换上游 {uid}"));
                        self.switch_to(&uid);
                    }
                    Some(MenuAction::OpenSettings) => {
                        crate::config::log_line("托盘菜单：打开设置窗口");
                        self.sync_from_config();
                        self.show_window();
                    }
                    Some(MenuAction::ToggleAutostart) => {
                        crate::config::log_line("托盘菜单：切换开机自启");
                        self.toggle_autostart();
                    }
                    Some(MenuAction::Quit) => {
                        crate::config::log_line("托盘菜单：退出");
                        self.quitting = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    None => {
                        crate::config::log_line(&format!("托盘菜单：忽略未知菜单项 {id}"));
                    }
                },
                UiEvent::TrayClick => {
                    crate::config::log_line("托盘图标：单击打开设置窗口");
                    self.sync_from_config();
                    self.show_window();
                }
            }
        }
    }
}

impl eframe::App for TrayApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events(ctx);
        self.keep_hidden_until_opened(ctx);
        self.handle_close_request(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_close_request(ui.ctx());
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("API 转发层 · 本地 127.0.0.1 代理");
            ui.small("APP 只需指向本地端口，托盘切换后面实际使用的上游；在途请求不会被切换打断。");
            ui.separator();

            let (bound, proxy_error) = {
                let st = self.state.status.read();
                (st.bound.map(|a| a.to_string()), st.error.clone())
            };
            ui.horizontal(|ui| {
                ui.label("监听地址");
                match &bound {
                    Some(addr) => {
                        ui.label(egui::RichText::new(addr.clone()).strong().color(egui::Color32::from_rgb(40, 170, 90)));
                    }
                    None => {
                        ui.label(egui::RichText::new("未监听（端口被占用？）").strong().color(egui::Color32::RED));
                    }
                }
                if let Some(e) = &proxy_error {
                    ui.colored_label(egui::Color32::RED, e);
                }
            });

            ui.horizontal(|ui| {
                ui.label("监听端口");
                ui.add(egui::DragValue::new(&mut self.draft_port).range(1..=65535));
                ui.label("当前上游");
                let active_name = self.draft.iter()
                    .find(|u| u.id == self.draft_active_id)
                    .map(|u| u.name.clone()).unwrap_or_else(|| "(未选择)".into());
                ui.label(egui::RichText::new(active_name).strong().color(egui::Color32::from_rgb(60, 140, 240)));
                ui.checkbox(&mut self.draft_autostart, "开机自启");
                if ui.button("保存全部").clicked() { self.save_draft(); }
            });
            if let Some(err) = &self.error { ui.colored_label(egui::Color32::RED, err); }
            if let Some(ok) = &self.notice { ui.colored_label(egui::Color32::from_rgb(40, 170, 90), ok); }
            ui.separator();

            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(210.0);
                    ui.label("上游列表");
                    ui.horizontal(|ui| {
                        if ui.button("＋ 新增").clicked() {
                            self.save_editor();
                            let (n, u, h, p) = PRESETS[self.preset_idx];
                            let mut up = Upstream::new(n, u);
                            up.auth_header = h.into();
                            up.auth_prefix = p.into();
                            self.draft.push(up);
                            self.selected = self.draft.len() - 1;
                            self.load_editor();
                            self.notice = None;
                        }
                        ui.add(egui::DragValue::new(&mut self.preset_idx).range(0..=PRESETS.len() - 1));
                        ui.small("模板");
                    });
                    egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                        for i in 0..self.draft.len() {
                            let u = &self.draft[i];
                            let is_active = u.id == self.draft_active_id;
                            let label = format!("{}{}", if is_active { "● " } else { "   " }, u.name);
                            if ui.selectable_label(self.selected == i, label).clicked() {
                                self.save_editor();
                                self.selected = i;
                                self.load_editor();
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("上移").clicked() && self.selected > 0 {
                            self.save_editor();
                            self.draft.swap(self.selected, self.selected - 1);
                            self.selected -= 1;
                        }
                        if ui.button("下移").clicked() && self.selected + 1 < self.draft.len() {
                            self.save_editor();
                            self.draft.swap(self.selected, self.selected + 1);
                            self.selected += 1;
                        }
                        if ui.button("删除").clicked() && !self.draft.is_empty() {
                            self.draft.remove(self.selected);
                            if self.selected >= self.draft.len() {
                                self.selected = self.draft.len().saturating_sub(1);
                            }
                            if !self.draft.iter().any(|u| u.id == self.draft_active_id) {
                                self.draft_active_id = self.draft.first().map(|u| u.id.clone()).unwrap_or_default();
                            }
                            self.load_editor();
                        }
                    });
                    if ui.button("设为此上游").clicked() {
                        let new_id = self.draft.get(self.selected).map(|u| u.id.clone());
                        if let Some(id) = new_id {
                            match self.try_save_draft() {
                                Ok(warning) => {
                                    self.error = warning;
                                    self.switch_to(&id);
                                }
                                Err(e) => { self.error = Some(format!("{e:#}")); }
                            }
                        }
                    }
                });
                ui.separator();

                if let Some(u) = self.draft.get_mut(self.selected) {
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new("编辑上游").strong());
                        ui.horizontal(|ui| {
                            ui.label("名称");
                            ui.text_edit_singleline(&mut u.name);
                        });
                        ui.horizontal(|ui| {
                            ui.label("Base URL");
                            ui.text_edit_singleline(&mut u.base_url);
                        });
                        ui.horizontal(|ui| {
                            ui.label("API Key");
                            ui.add(egui::TextEdit::singleline(&mut u.api_key).password(true).desired_width(320.0));
                            ui.small("保存时本机 DPAPI 加密落盘");
                        });
                        ui.horizontal(|ui| {
                            ui.label("鉴权头");
                            ui.text_edit_singleline(&mut u.auth_header);
                            ui.label("前缀");
                            ui.text_edit_singleline(&mut u.auth_prefix);
                            ui.label("超时(s)");
                            ui.add(egui::DragValue::new(&mut u.timeout_secs).range(0..=3600));
                        });
                        ui.label("额外请求头（每行 Key=Value，可选）");
                        ui.add(egui::TextEdit::multiline(&mut self.headers_text).desired_rows(3).desired_width(f32::INFINITY));
                        ui.label("模型别名（每行 统一名=上游真实名，可选；响应 model 会反向改回）");
                        ui.add(egui::TextEdit::multiline(&mut self.models_text).desired_rows(3).desired_width(f32::INFINITY));
                        ui.small(format!("本地调用示例: curl http://127.0.0.1:{}/v1/chat/completions -d '{{\"model\":\"...\",\"messages\":[]}}'", self.draft_port));
                    });
                } else {
                    ui.label("暂无上游，点击「＋ 新增」添加一个。");
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
