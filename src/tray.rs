use crate::config::{decrypt_if_enc, encrypt_secret, set_auto_start, Config, Upstream};
use crate::proxy::ProxyState;
use anyhow::Result;
use eframe::egui;
use std::collections::HashMap;
use std::sync::{mpsc as std_mpsc, Arc};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub const MENU_SETTINGS: &str = "settings";
pub const MENU_QUIT: &str = "quit";
pub const MENU_AUTOSTART: &str = "autostart";
pub const MENU_PREFIX: &str = "upstream::";

pub enum Event {
    Quit,
}

const PRESETS: &[(&str, &str, &str, &str)] = &[
    ("One API", "https://your-one-api-host/v1", "Authorization", "Bearer "),
    ("AMD (aimlapi)", "https://api.aimlapi.com/v1", "Authorization", "Bearer "),
    ("OpenAI 兼容通用", "https://api.openai.com/v1", "Authorization", "Bearer "),
];

struct TrayApp {
    state: Arc<ProxyState>,
    tx: std_mpsc::Sender<Event>,
    tray: Option<TrayIcon>,
    ctx: Option<egui::Context>,
    _menu: Option<Menu>,
    error: Option<String>,
    notice: Option<String>,
    selected: usize,
    draft: Vec<Upstream>,
    draft_active_id: String,
    draft_port: u16,
    draft_autostart: bool,
    headers_text: String,
    models_text: String,
    preset_idx: usize,
}

pub fn run(state: Arc<ProxyState>, tx: std_mpsc::Sender<Event>, rx: std_mpsc::Receiver<Event>) -> Result<()> {
    let icon = make_icon();
    let (menu, _) = build_menu(&state.config.read());
    let tooltip = format!("local-api-switch · 127.0.0.1:{}", state.config.read().port);
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_icon(icon)
        .with_tooltip(tooltip)
        .with_menu_on_left_click(true)
        .build()?;

    let cfg = state.config.read().clone();
    let headers_text = kv_to_text(&cfg.upstreams.first().map(|u| u.headers.clone()).unwrap_or_default());
    let models_text = kv_to_text(&cfg.upstreams.first().map(|u| u.model_map.clone()).unwrap_or_default());
    let mut app = TrayApp {
        draft: cfg.upstreams.clone(),
        draft_active_id: cfg.active_id.clone(),
        draft_port: cfg.port,
        draft_autostart: cfg.auto_start,
        selected: 0,
        state,
        tx,
        tray: Some(tray),
        ctx: None,
        _menu: Some(menu),
        error: None,
        notice: None,
        headers_text,
        models_text,
        preset_idx: 0,
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([820.0, 580.0])
            .with_title("API 转发层设置")
            .with_visible(false)
            .with_taskbar(false),
        ..Default::default()
    };

    eframe::run_native(
        "API 转发层设置",
        options,
        Box::new(move |cc| {
            let ctx_wake = cc.egui_ctx.clone();
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |_| ctx_wake.request_repaint())));
            let ctx_wake2 = cc.egui_ctx.clone();
            TrayIconEvent::set_event_handler(Some(move |_| ctx_wake2.request_repaint()));
            app.ctx = Some(cc.egui_ctx.clone());
            Ok(Box::new(app))
        }),
    ).map_err(|e| anyhow::anyhow!("{e}"))?;
    let _ = rx;
    Ok(())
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

fn build_menu(cfg: &Config) -> (Menu, String) {
    let menu = Menu::new();
    let active = cfg.active_id.clone();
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
    (menu, active)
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
        let (menu, _) = build_menu(cfg);
        if let Some(tray) = &self.tray {
            tray.set_menu(Some(Box::new(menu.clone())));
            let _ = tray.set_tooltip(Some(format!("local-api-switch · 127.0.0.1:{}", cfg.port)));
        }
        self._menu = Some(menu);
    }

    fn save_draft(&mut self) {
        if let Err(e) = self.try_save_draft() {
            self.error = Some(format!("{e:#}"));
        } else {
            self.error = None;
            self.notice = Some("已保存，托盘菜单已更新".into());
        }
    }

    fn try_save_draft(&mut self) -> Result<()> {
        self.save_editor();
        let mut draft = self.draft.clone();
        for u in &mut draft {
            let plain = decrypt_if_enc(&u.api_key).unwrap_or_else(|_| u.api_key.clone());
            u.api_key = encrypt_secret(&plain)?;
        }
        let mut cfg = Config {
            port: self.draft_port,
            bind: self.state.config.read().bind.clone(),
            upstreams: draft,
            active_id: self.draft_active_id.clone(),
            auto_start: self.draft_autostart,
            log_requests: self.state.config.read().log_requests,
        };
        if cfg.active_id.is_empty() || !cfg.upstreams.iter().any(|u| u.id == cfg.active_id) {
            cfg.active_id = cfg.upstreams.first().map(|u| u.id.clone()).unwrap_or_default();
        }
        set_auto_start(cfg.auto_start)?;
        cfg.save()?;
        *self.state.config.write() = cfg.clone();
        self.draft = cfg.upstreams.clone();
        self.draft_active_id = cfg.active_id.clone();
        self.refresh_menu(&cfg);
        Ok(())
    }

    fn switch_to(&mut self, id: &str) {
        {
            let mut cfg = self.state.config.write();
            if !cfg.upstreams.iter().any(|u| u.id == id) { return; }
            cfg.active_id = id.to_string();
            if let Err(e) = cfg.save() {
                self.error = Some(format!("保存选择失败: {e:#}"));
                return;
            }
        }
        let cfg = self.state.config.read().clone();
        self.refresh_menu(&cfg);
        self.draft_active_id = id.to_string();
        self.error = None;
    }

    fn poll_menu(&mut self) {
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            let id = ev.id().as_ref();
            if let Some(uid) = id.strip_prefix(MENU_PREFIX) {
                self.switch_to(uid);
            } else if id == MENU_SETTINGS {
                self.sync_from_config();
                if let Some(ctx) = &self.ctx {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            } else if id == MENU_AUTOSTART {
                let next = !self.state.config.read().auto_start;
                if let Err(e) = set_auto_start(next) {
                    self.error = Some(format!("设置开机自启失败: {e:#}"));
                } else {
                    let cfg = {
                        let mut guard = self.state.config.write();
                        guard.auto_start = next;
                        if let Err(e) = guard.save() {
                            self.error = Some(format!("{e:#}"));
                        }
                        guard.clone()
                    };
                    self.draft_autostart = next;
                    self.refresh_menu(&cfg);
                }
            } else if id == MENU_QUIT {
                let _ = self.tx.send(Event::Quit);
                if let Some(ctx) = &self.ctx {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        while TrayIconEvent::receiver().try_recv().is_ok() {}
    }
}

impl eframe::App for TrayApp {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_menu();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("API 转发层 · 本地 127.0.0.1 代理");
            ui.small("APP 只需指向本地端口，托盘切换后面实际使用的上游；在途请求不会被切换打断。");
            ui.separator();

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
                            if let Err(e) = self.try_save_draft() { self.error = Some(format!("{e:#}")); }
                            else { self.switch_to(&id); self.notice = Some("已切换".into()); }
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
                            let mut plain = decrypt_if_enc(&u.api_key).unwrap_or_else(|_| u.api_key.clone());
                            if ui.add(egui::TextEdit::singleline(&mut plain).password(true).desired_width(320.0)).changed() {
                                u.api_key = plain;
                            }
                            ui.small("保存时本机 DPAPI 加密");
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
