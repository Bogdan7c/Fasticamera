//! Приложение окна: собирает панели (справа — ручки, снизу — проигрывание и числа, слева — кадр), берёт
//! снимок движка и отправляет накопленные команды.

use crate::config::LabConfig;
use crate::engine::EngineHandle;

use super::frame_texture::FrameTexture;
use super::state::UiState;
use super::transport::TransportState;
use super::{facts, frame_view, keys, panel, transport};

/// Окно стенда алгоритмов (приложение `eframe`).
pub struct LabApp {
    engine: EngineHandle,
    state: UiState,
    texture: FrameTexture,
    transport: TransportState,
}

impl LabApp {
    /// Приложение над запущенным движком; каталоги серий и наборов — из настроек запуска.
    pub fn new(engine: EngineHandle, config: &LabConfig) -> Self {
        let mut state = UiState::new(config.series_root.clone(), config.settings_dir.clone());
        // Серия из аргумента `--open` открывается сразу (запуск «на конкретной серии» без выбора в списке).
        if let Some(directory) = &config.open_series {
            state.open_series(directory.clone());
        }
        Self {
            engine,
            state,
            texture: FrameTexture::default(),
            transport: TransportState::default(),
        }
    }

    /// Отправляет движку команды, накопленные за кадр окна.
    fn flush_commands(&mut self) {
        for command in self.state.drain_commands() {
            self.engine.send(command);
        }
    }
}

impl eframe::App for LabApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let snapshot = self.engine.snapshot();
        self.state.sync_with_snapshot(&snapshot);
        self.texture.update(ui.ctx(), snapshot.picture.as_deref());
        keys::handle_keys(ui.ctx(), &mut self.state, &snapshot);

        // Порядок важен для egui: сначала панели по краям, центральная область — последней.
        panel::show(ui, &mut self.state, &snapshot);
        egui::Panel::bottom("playback_and_numbers")
            .resizable(false)
            .show(ui, |ui| {
                transport::show(ui, &mut self.state, &snapshot, &mut self.transport);
                ui.separator();
                facts::show(ui, &self.state, &snapshot);
            });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            frame_view::show(ui, &mut self.state, &snapshot, &self.texture);
        });

        self.flush_commands();
    }
}
