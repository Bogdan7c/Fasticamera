//! Стенд алгоритмов Fasticamera: окно на ПК, где записанные серии RAW играют через ISP продукта.
//!
//! Точка входа читает аргументы, запускает движок (поток с GPU) внутри создания окна и отдаёт управление
//! `eframe` (рисование OpenGL через `glow`). Вся логика окна — в `isp_lab::ui`.

use std::process::ExitCode;

use isp_lab::config::LabConfig;
use isp_lab::engine::EngineHandle;
use isp_lab::ui::LabApp;

/// Заголовок окна и имя приложения.
const WINDOW_TITLE: &str = "Fasticamera — стенд алгоритмов";
/// Размер окна при запуске, точки.
const INITIAL_WINDOW_SIZE: [f32; 2] = [1600.0, 950.0];
/// Наименьший размер окна, точки.
const MIN_WINDOW_SIZE: [f32; 2] = [1000.0, 650.0];
/// Код выхода при неверных аргументах.
const EXIT_BAD_ARGUMENTS: u8 = 2;

fn main() -> ExitCode {
    let config = match LabConfig::from_args(std::env::args().skip(1)) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("isp-lab: {error}");
            return ExitCode::from(EXIT_BAD_ARGUMENTS);
        }
    };
    // Снимок без окна: движок, картинка в PNG, выход (агенту не нужен экран владельца).
    if config.snapshot.is_some() {
        return match isp_lab::snapshot::run(&config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("isp-lab: снимок не получился: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match run_window(config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("isp-lab: окно не запустилось или закрылось с ошибкой: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Открывает окно и крутит его до закрытия.
fn run_window(config: LabConfig) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_inner_size(INITIAL_WINDOW_SIZE)
            .with_min_inner_size(MIN_WINDOW_SIZE),
        ..eframe::NativeOptions::default()
    };
    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(move |creation| {
            // Движок будит окно через клон контекста: `request_repaint` можно звать из любого потока.
            let context = creation.egui_ctx.clone();
            let engine = EngineHandle::spawn(config.clone(), Box::new(move || context.request_repaint()))?;
            Ok(Box::new(LabApp::new(engine, &config)))
        }),
    )
}
