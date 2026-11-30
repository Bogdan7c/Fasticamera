//! Приложение окна: собирает панели (справа — ручки, снизу — проигрывание и числа, слева — кадр), берёт
//! снимок движка и отправляет накопленные команды.

use crate::config::LabConfig;
use crate::engine::EngineHandle;

use super::frame_texture::FrameTexture;
use super::scopes_view::ScopesTextures;
use super::state::{BottomTab, UiState};
use super::transport::TransportState;
use super::{alignment_panel, facts, frame_view, keys, measures_panel, panel, scopes_view, transport};

/// Высота нижней панели при запуске (проигрывание, факты, приборы или меры), доля высоты окна: на экране 1080p это
/// ≈ 400 точек — картинки гистограммы и waveform (170 точек) видны целиком вместе с фактами.
const BOTTOM_DEFAULT_HEIGHT_SHARE: f32 = 0.42;
/// Наименьшая высота нижней панели: строка проигрывания и факты не пропадают, даже если панель стянули.
const BOTTOM_MIN_HEIGHT_SHARE: f32 = 0.2;
/// Наибольшая: кадр сверху не исчезает.
const BOTTOM_MAX_HEIGHT_SHARE: f32 = 0.7;

/// Окно стенда алгоритмов (приложение `eframe`).
pub struct LabApp {
    engine: EngineHandle,
    state: UiState,
    texture: FrameTexture,
    scopes: ScopesTextures,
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
        state.apply_start_preset(&config.start, config.open_series.is_some());
        Self {
            engine,
            state,
            texture: FrameTexture::default(),
            scopes: ScopesTextures::default(),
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
        self.scopes.update(ui.ctx(), snapshot.scopes.as_deref());
        keys::handle_keys(ui.ctx(), &mut self.state, &snapshot);

        // Порядок важен для egui: сначала панели по краям, центральная область — последней.
        panel::show(ui, &mut self.state, &snapshot);
        // Низ имеет гарантированную высоту (доля окна): приборы и таблица мер видны сразу, кадр берёт остаток.
        // Без явной высоты панель сжималась до строки проигрывания, а прокрутка внутри не появлялась.
        let window_height = ui.ctx().content_rect().height();
        egui::Panel::bottom("playback_and_numbers")
            .resizable(true)
            .default_size(window_height * BOTTOM_DEFAULT_HEIGHT_SHARE)
            .size_range(window_height * BOTTOM_MIN_HEIGHT_SHARE..=window_height * BOTTOM_MAX_HEIGHT_SHARE)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    transport::show(ui, &mut self.state, &snapshot, &mut self.transport);
                    ui.separator();
                    facts::show(ui, &self.state, &snapshot);
                    bottom_tabs(ui, &mut self.state);
                    match self.state.bottom_tab {
                        BottomTab::Scopes => scopes_view::show(ui, &mut self.state, &self.scopes),
                        BottomTab::Measures => measures_panel::show(ui, &mut self.state, &snapshot),
                        BottomTab::Alignment => alignment_panel::show(ui, &snapshot),
                    }
                });
            });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            frame_view::show(ui, &mut self.state, &snapshot, &self.texture);
        });

        self.flush_commands();
    }
}

/// Переключатель «Приборы / Меры / Совмещение» под фактами о кадре.
fn bottom_tabs(ui: &mut egui::Ui, state: &mut UiState) {
    ui.separator();
    ui.horizontal(|ui| {
        ui.selectable_value(&mut state.bottom_tab, BottomTab::Scopes, "Приборы")
            .on_hover_text("Гистограмма и waveform продукта по выходу выбранной стороны.");
        ui.selectable_value(&mut state.bottom_tab, BottomTab::Measures, "Меры шумодава")
            .on_hover_text(
                "Шум, фактура, цветные пятна, сдвиг среднего и мерцание по зонам яркости для серии со штатива.",
            );
        ui.selectable_value(&mut state.bottom_tab, BottomTab::Alignment, "Совмещение")
            .on_hover_text(
                "Как текущий кадр лёг на прошлый: откуда ответ, ошибка, плитки, сдвиг у оптической оси, разность.",
            );
    });
}
