//! 系统托盘与原生渲染降级（§9.5 / §10.5 / 已知差距 3）。
//!
//! · Tray：急停、Ask 响应、退出入口，走事件循环分发到 Runtime 回调。
//! · 原生渲染：egui/eframe 作为 WebView 不可用时的降级后端，复用模式色彩语义。
//! 两者都不是主路径；主路径仍是 `ui/` 的 HTML + CSS + Canvas + WASM。

use std::sync::Arc;
use std::thread::JoinHandle;

use pexus_types::Mode;
use pexus_types::{PexusError, Result};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use winit::application::ApplicationHandler;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
#[cfg(target_os = "linux")]
use winit::platform::wayland::EventLoopBuilderExtWayland;
#[cfg(target_os = "linux")]
use winit::platform::x11::EventLoopBuilderExtX11;
use winit::window::WindowId;

/// 托盘动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    Halt,
    AnswerAsk { id: String, accept: bool },
    ShowStatus,
    Quit,
}

type ActionHandler = Arc<dyn Fn(TrayAction) + Send + Sync>;

#[derive(Debug)]
enum UserEvent {
    Menu(String),
    Close,
}

struct TrayRuntime {
    handler: ActionHandler,
}

impl ApplicationHandler<UserEvent> for TrayRuntime {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        _event: winit::event::WindowEvent,
    ) {
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Menu(id) => {
                let action = match id.as_str() {
                    "halt" => TrayAction::Halt,
                    "status" => TrayAction::ShowStatus,
                    "quit" => TrayAction::Quit,
                    other if other.starts_with("ask:yes:") => TrayAction::AnswerAsk {
                        id: other.trim_start_matches("ask:yes:").to_string(),
                        accept: true,
                    },
                    other if other.starts_with("ask:no:") => TrayAction::AnswerAsk {
                        id: other.trim_start_matches("ask:no:").to_string(),
                        accept: false,
                    },
                    _ => TrayAction::ShowStatus,
                };
                (self.handler)(action);
                if id == "quit" {
                    event_loop.exit();
                }
            }
            UserEvent::Close => event_loop.exit(),
        }
    }
}

fn tray_icon() -> Result<Icon> {
    // 32×32 紫色等离子体图标（与主设计 token #5B0FCF 对齐）。
    let mut rgba = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32 {
        for x in 0..32 {
            let edge = x == 0 || y == 0 || x == 31 || y == 31;
            let (r, g, b, a) = if edge {
                (0x8B, 0x5C, 0xF6, 0xFF)
            } else {
                (0x5B, 0x0F, 0xCF, 0xFF)
            };
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }
    Icon::from_rgba(rgba, 32, 32)
        .map_err(|e| PexusError::External(format!("创建托盘图标失败: {e}")))
}

/// 启动系统托盘；返回事件循环线程句柄。
/// 在无图形会话的环境（CI/服务器）中返回 Err，调用方可降级到 CLI。
pub fn spawn_tray(handler: ActionHandler) -> Result<JoinHandle<()>> {
    // winit 在 Linux 非主线程创建 EventLoop 会直接 panic；且无图形会话时
    // build() 也会失败。提前检测并优雅降级，避免后台线程 panic 污染进程。
    let has_display =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    if !has_display {
        return Err(PexusError::External(
            "系统托盘不可用：未检测到图形会话（DISPLAY/WAYLAND_DISPLAY）".into(),
        ));
    }
    std::thread::Builder::new()
        .name("pexus-tray".into())
        .spawn(move || {
            // 托盘运行在后台线程：显式允许非主线程创建 EventLoop，避免 winit panic。
            let mut builder = EventLoop::<UserEvent>::with_user_event();
            #[cfg(target_os = "linux")]
            {
                EventLoopBuilderExtX11::with_any_thread(&mut builder, true);
                EventLoopBuilderExtWayland::with_any_thread(&mut builder, true);
            }
            let event_loop = match builder.build() {
                Ok(loop_) => loop_,
                Err(e) => {
                    eprintln!("系统托盘不可用（无图形会话？）: {e}");
                    return;
                }
            };
            event_loop.set_control_flow(ControlFlow::Wait);

            let proxy: EventLoopProxy<UserEvent> = event_loop.create_proxy();
            let menu_proxy = proxy.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
                let _ = menu_proxy.send_event(UserEvent::Menu(event.id.0.clone()));
            })));

            let menu = Menu::new();
            let halt = MenuItem::with_id("halt", "紧急停止 (H)", true, None);
            let status = MenuItem::with_id("status", "查看状态", true, None);
            let quit = PredefinedMenuItem::quit(None);
            menu.append(&halt)
                .map_err(|e| eprintln!("添加急停菜单失败: {e}"))
                .ok();
            menu.append(&status)
                .map_err(|e| eprintln!("添加状态菜单失败: {e}"))
                .ok();
            menu.append(&quit)
                .map_err(|e| eprintln!("添加退出菜单失败: {e}"))
                .ok();

            let _tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("Pexus Unification · 本地 Agent 运行时")
                .with_icon(match tray_icon() {
                    Ok(icon) => icon,
                    Err(e) => {
                        eprintln!("{e}");
                        return;
                    }
                })
                .build();

            let mut runtime = TrayRuntime { handler };
            let _ = event_loop.run_app(&mut runtime);
        })
        .map_err(|e| PexusError::External(format!("启动托盘线程失败: {e}")))
}

/// 向托盘动态添加 Ask 响应项。
pub fn add_ask_items(menu: &Menu, ask_ids: &[String]) -> Result<()> {
    for id in ask_ids {
        let yes = MenuItem::with_id(format!("ask:yes:{id}"), format!("批准 {id}"), true, None);
        let no = MenuItem::with_id(format!("ask:no:{id}"), format!("拒绝 {id}"), true, None);
        menu.append(&yes)
            .map_err(|e| PexusError::External(format!("添加批准项失败: {e}")))?;
        menu.append(&no)
            .map_err(|e| PexusError::External(format!("添加拒绝项失败: {e}")))?;
    }
    Ok(())
}

// ---------- 原生渲染降级 ----------

pub use eframe::egui;

/// 原生渲染动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeAction {
    Halt,
    SetMode(Mode),
    AnswerAsk { id: String, accept: bool },
}

/// 原生渲染应用（非主路径）。
pub struct NativeApp {
    mode: Mode,
    halted: bool,
    pending_asks: Vec<String>,
    on_action: Arc<dyn Fn(NativeAction) + Send + Sync>,
}

impl NativeApp {
    pub fn new(on_action: Arc<dyn Fn(NativeAction) + Send + Sync>) -> Self {
        Self {
            mode: Mode::Standard,
            halted: false,
            pending_asks: Vec::new(),
            on_action,
        }
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    pub fn set_halted(&mut self, halted: bool) {
        self.halted = halted;
    }

    pub fn set_pending_asks(&mut self, asks: Vec<String>) {
        self.pending_asks = asks;
    }

    fn mode_color(&self) -> egui::Color32 {
        match self.mode {
            Mode::Standard => egui::Color32::from_rgb(0x5B, 0x0F, 0xCF),
            Mode::Ptc => egui::Color32::from_rgb(0x4C, 0x1D, 0x95),
            Mode::Creative => egui::Color32::from_rgb(0x8B, 0x5C, 0xF6),
            Mode::Benchmark => egui::Color32::from_rgb(0x4B, 0x55, 0x63),
        }
    }
}

impl eframe::App for NativeApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.colored_label(self.mode_color(), format!("地平线 · {:?}", self.mode));
        ui.heading("Pexus Unification（原生降级视图）");
        ui.label(format!("模式: {:?}", self.mode));
        ui.label(if self.halted {
            "状态: 已急停"
        } else {
            "状态: 运行中"
        });
        ui.separator();
        for mode in [Mode::Standard, Mode::Ptc, Mode::Creative, Mode::Benchmark] {
            if ui.button(format!("切换到 {mode:?}")).clicked() {
                (self.on_action)(NativeAction::SetMode(mode));
            }
        }
        ui.separator();
        if ui.button("紧急停止").clicked() {
            (self.on_action)(NativeAction::Halt);
        }
        ui.separator();
        ui.label(format!("待处理 Ask: {}", self.pending_asks.len()));
        for id in self.pending_asks.clone() {
            ui.horizontal(|ui| {
                if ui.button(format!("批准 {id}")).clicked() {
                    (self.on_action)(NativeAction::AnswerAsk {
                        id: id.clone(),
                        accept: true,
                    });
                }
                if ui.button(format!("拒绝 {id}")).clicked() {
                    (self.on_action)(NativeAction::AnswerAsk {
                        id: id.clone(),
                        accept: false,
                    });
                }
            });
        }
    }
}

/// 启动原生渲染；无图形会话时由调用方降级到 CLI。
pub fn run_native(app: NativeApp) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Pexus Unification",
        options,
        Box::new(move |_cc| Ok(Box::new(app))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_colors_follow_design_tokens() {
        let app = NativeApp::new(Arc::new(|_| {}));
        assert_eq!(app.mode_color(), egui::Color32::from_rgb(0x5B, 0x0F, 0xCF));
        let mut app = app;
        app.set_mode(Mode::Creative);
        assert_eq!(app.mode_color(), egui::Color32::from_rgb(0x8B, 0x5C, 0xF6));
        app.set_halted(true);
        assert!(app.halted);
        app.set_pending_asks(vec!["q1".into()]);
        assert_eq!(app.pending_asks, vec!["q1".to_string()]);
    }

    #[test]
    fn tray_icon_is_valid_rgba() {
        assert!(tray_icon().is_ok());
    }
}
