//! Режим окна: окно экрана телефона и панель на одном цикле событий winit (FR113).
//!
//! * [`app`] — цикл событий и жизнь приложения (запуск, остановка, очередь команд сокета);
//! * [`camera_window`] — окно экрана телефона: такт, мышь, клавиши, показ и уход поверхности;
//! * [`geometry`] — размер окна: вписывание по монитору, шаги масштаба, пропорции телефона;
//! * [`input_map`] — перевод клавиш и колеса winit в нейтральные типы `desktop-platform`;
//! * [`surface`] — `wl_surface` и `wl_display` окна как `PlatformWindow` продукта;
//! * [`commands`] — очередь команд окну с потока сокета; [`panel`] — окно панели (egui).

mod app;
mod camera_window;
mod commands;
mod geometry;
mod input_map;
mod panel;
mod surface;

use std::sync::Arc;

use eframe::UserEvent;
use winit::event_loop::{ControlFlow, EventLoop};

use crate::cli::RunArgs;
use crate::run::{RunError, RunSummary};
use app::WindowApp;
use commands::WindowCommandQueue;
use panel::{PANEL_INITIAL_SIZE, PANEL_WINDOW_TITLE, Panel, PanelLink};
/// Поверхность окна нужна и проверке записи при экране в окне (`tests/recorder_window.rs`).
pub use surface::{SurfaceWindowError, WaylandSurfaceWindow};

/// Имя приложения панели для eframe (ключ его хранилища настроек окна).
const PANEL_APP_NAME: &str = "fasticamera-desktop-panel";

/// Запускает режим окна и возвращает итог после закрытия окон.
pub fn run_window_mode(args: &RunArgs) -> Result<RunSummary, RunError> {
    crate::log_bridge::install();
    let event_loop = EventLoop::<UserEvent>::with_user_event().build().map_err(|error| {
        RunError::Window(format!(
            "цикл событий не создан (нужна сессия Wayland: WAYLAND_DISPLAY): {error}"
        ))
    })?;
    // Цикл ждёт событий; сокет и панель будят его сами (`WindowApp::about_to_wait` ставит потолок ожидания).
    event_loop.set_control_flow(ControlFlow::Wait);
    let panel_link = PanelLink::default();
    let panel_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(PANEL_INITIAL_SIZE)
            .with_title(PANEL_WINDOW_TITLE),
        ..eframe::NativeOptions::default()
    };
    let eframe_app = eframe::create_native(
        PANEL_APP_NAME,
        panel_options,
        Box::new({
            let panel_link = panel_link.clone();
            move |_creation_context| Ok(Box::new(Panel::new(panel_link)))
        }),
        &event_loop,
    );
    let mut app = WindowApp::new(
        args.clone(),
        eframe_app,
        panel_link,
        Arc::new(WindowCommandQueue::default()),
    );
    event_loop
        .run_app(&mut app)
        .map_err(|error| RunError::Window(format!("цикл событий завершился с ошибкой: {error}")))?;
    app.into_result()
}
