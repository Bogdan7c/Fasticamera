//! Состояние окна без рисования: выбранное сравнение, наборы A и B, вид (масштаб и центр), шторка, имя файла,
//! последние отправленные значения.
//!
//! Правила:
//! * Состояние не знает про egui: виджеты читают поля (`pub(super)`), а меняют их **только методами** —
//!   так каждое изменение само решает, нужно ли что-то отправить движку.
//! * Команды движку не уходят сразу: методы кладут их в очередь ([`UiState::drain_commands`]), а окно
//!   отправляет очередь в конце кадра. Поэтому переходы проверяются тестами без движка и без экрана.
//! * Команда не отправляется, если значение не изменилось (вид, размер области, проба, набор).

use std::path::PathBuf;

use lab_stages::{SettingsSet, StageRegistry};

use crate::catalog::{SeriesCatalog, read_catalog};
use crate::config::{StartPreset, StartTab};
use crate::engine::api::{
    Comparison, EngineCommand, EngineSnapshot, IspPath, LabDemosaic, ScopesTarget, SettingsSlot, SideSource,
};
use crate::engine::measure_api::MeasureRequest;
use crate::playback::{LoopMode, PlayState, PlaybackCommand, Tempo};
use crate::removed_gain::RemovedGain;
use crate::view::{PixelExtent, Placement, Rotation, ViewTransform, Zoom};

use super::comparison_mode::ComparisonMode;
use super::format;
use super::settings_edit::{StageEdit, apply_edit};
use super::settings_files::{list_settings_files, load_settings, save_settings};
use super::view_math::{
    DragTarget, RotationDirection, WheelAccumulator, ZoomDirection, drag_target, pan_center, panel_under,
    split_from_cursor, step_zoom, zoom_about_cursor,
};

/// Положение шторки при запуске (доля ширины).
const INITIAL_SHUTTER_SPLIT: f32 = 0.5;

/// Каталог серий: прочитан или не прочитан (с причиной).
#[derive(Debug, Clone)]
pub(super) enum CatalogState {
    /// Прочитан.
    Loaded(SeriesCatalog),
    /// Не прочитан: текст ошибки для окна.
    Failed(String),
}

/// Сообщение пользователю в панели.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Notice {
    /// Ошибка (красным).
    Error(String),
    /// Подтверждение действия.
    Info(String),
}

/// Что показано внизу под кадром, кроме проигрывания и фактов: приборы или таблица мер.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BottomTab {
    /// Гистограмма и waveform.
    Scopes,
    /// Меры шумодава.
    Measures,
    /// Числа вида «Совмещение».
    Alignment,
}

/// Состояние окна (см. модуль).
pub(super) struct UiState {
    registry: StageRegistry,
    series_root: PathBuf,
    settings_dir: PathBuf,
    /// Каталог серий.
    pub(super) catalog: CatalogState,
    /// Серия, выбранная в списке.
    pub(super) selected_series: Option<PathBuf>,
    /// Режим сравнения.
    pub(super) mode: ComparisonMode,
    /// Путь ISP.
    pub(super) path: IspPath,
    /// Усиление разности видов «что убрано» и «Совмещение» (одна ручка: оба вида — серая разность 0,5 + Δ·усиление).
    pub(super) removed_gain: RemovedGain,
    /// По какой стороне считать приборы продукта.
    pub(super) scopes: ScopesTarget,
    /// Вкладка внизу.
    pub(super) bottom_tab: BottomTab,
    /// Сколько первых кадров серии мерить (0 — половина серии, остальное идёт в эталон).
    pub(super) measured_frames: u64,
    /// Сколько кадров взять в эталон (0 — все оставшиеся).
    pub(super) reference_frames: u64,
    /// Набор A.
    pub(super) set_a: SettingsSet,
    /// Набор B.
    pub(super) set_b: SettingsSet,
    /// Демозаик сторон A и B.
    demosaic: [LabDemosaic; 2],
    /// Вид кадра.
    pub(super) view: ViewTransform,
    /// Поле «имя файла набора».
    pub(super) file_name: String,
    /// Файлы наборов в каталоге.
    pub(super) files: Vec<String>,
    /// Последнее сообщение (ошибка или подтверждение).
    pub(super) notice: Option<Notice>,
    shutter_split: f32,
    /// Размер кадра открытой серии.
    frame: Option<PixelExtent>,
    /// Серия, чьё состояние окно уже учло (чтобы сбросить вид при смене серии).
    shown_series: Option<String>,
    /// Размер области кадра, физические пиксели (последний отправленный).
    viewport: Option<PixelExtent>,
    /// Последняя отправленная проба (`None` снаружи — ещё ничего не слали).
    probe_sent: Option<Option<[u32; 2]>>,
    drag: DragTarget,
    wheel: WheelAccumulator,
    outbox: Vec<EngineCommand>,
}

impl UiState {
    /// Состояние при запуске: наборы по умолчанию, «до / после», путь «Качество». Движку при первом кадре
    /// уходит всё это ([`Self::drain_commands`]), чтобы окно и движок начали с одного и того же.
    pub(super) fn new(series_root: PathBuf, settings_dir: PathBuf) -> Self {
        let registry = StageRegistry::builtin();
        let defaults = SettingsSet::defaults(&registry);
        let mut state = Self {
            registry,
            series_root,
            settings_dir,
            catalog: CatalogState::Loaded(SeriesCatalog::default()),
            selected_series: None,
            mode: ComparisonMode::BeforeAfter,
            path: IspPath::Quality,
            removed_gain: RemovedGain::default(),
            scopes: ScopesTarget::Side(SideSource::SetA),
            bottom_tab: BottomTab::Scopes,
            measured_frames: 0,
            reference_frames: 0,
            set_a: defaults.clone(),
            set_b: defaults,
            demosaic: [LabDemosaic::default(); 2],
            view: ViewTransform {
                zoom: Zoom::Fit,
                center: [0.0, 0.0],
                rotation: Rotation::None,
            },
            file_name: String::new(),
            files: Vec::new(),
            notice: None,
            shutter_split: INITIAL_SHUTTER_SPLIT,
            frame: None,
            shown_series: None,
            viewport: None,
            probe_sent: None,
            drag: DragTarget::None,
            wheel: WheelAccumulator::default(),
            outbox: Vec::new(),
        };
        state.refresh_catalog();
        state.refresh_files();
        state.queue_full_state();
        state
    }

    /// Забирает накопленные команды движку.
    pub(super) fn drain_commands(&mut self) -> Vec<EngineCommand> {
        std::mem::take(&mut self.outbox)
    }

    /// Кладёт в очередь всё, что движок должен знать с самого начала.
    fn queue_full_state(&mut self) {
        self.outbox.push(EngineCommand::SetPath(self.path));
        self.outbox.push(EngineCommand::SetSettings {
            slot: SettingsSlot::A,
            settings: self.set_a.clone(),
        });
        self.outbox.push(EngineCommand::SetSettings {
            slot: SettingsSlot::B,
            settings: self.set_b.clone(),
        });
        self.outbox.push(EngineCommand::SetComparison(self.comparison()));
        self.outbox.push(EngineCommand::SetRemovedGain(self.removed_gain));
        self.outbox.push(EngineCommand::SetScopes(self.scopes));
        self.outbox.push(EngineCommand::SetView(self.view));
    }

    // ---- Серии ----

    /// Перечитывает каталог серий.
    pub(super) fn refresh_catalog(&mut self) {
        self.catalog = match read_catalog(&self.series_root) {
            Ok(catalog) => CatalogState::Loaded(catalog),
            Err(error) => CatalogState::Failed(error.to_string()),
        };
    }

    /// Открывает серию.
    pub(super) fn open_series(&mut self, directory: PathBuf) {
        self.selected_series = Some(directory.clone());
        self.outbox.push(EngineCommand::OpenSeries(directory));
    }

    /// Окно узнаёт о серии из снимка движка: смена серии (или её размера кадра) сбрасывает вид на «вписать».
    pub(super) fn sync_with_snapshot(&mut self, snapshot: &EngineSnapshot) {
        let series_id = snapshot.series.as_ref().map(|series| series.id.clone());
        // Размер кадра даёт путь ISP (видоискатель вдвое меньше качества), поэтому смена пути — тоже новый вид.
        if series_id == self.shown_series && snapshot.frame_extent == self.frame {
            return;
        }
        // Новая серия — поворот как на экране телефона (ориентация сенсора); смена пути той же серии — поворот,
        // который выбрал пользователь, остаётся.
        let rotation = if series_id == self.shown_series {
            self.view.rotation
        } else {
            snapshot
                .series
                .as_ref()
                .map_or(Rotation::None, |series| series.upright_rotation)
        };
        self.shown_series = series_id;
        self.frame = snapshot.frame_extent;
        match self.frame {
            Some(frame) => self.set_view(ViewTransform::fit_rotated(frame, rotation)),
            None => {
                self.view = ViewTransform {
                    zoom: Zoom::Fit,
                    center: [0.0, 0.0],
                    rotation,
                };
            }
        }
    }

    /// Поворачивает показ на 90° (по часовой или против) и вписывает кадр заново.
    pub(super) fn rotate(&mut self, direction: RotationDirection) {
        let Some(frame) = self.frame else {
            return;
        };
        let rotation = match direction {
            RotationDirection::Clockwise => self.view.rotation.turned_clockwise(),
            RotationDirection::Counterclockwise => self.view.rotation.turned_counterclockwise(),
        };
        self.set_view(ViewTransform::fit_rotated(frame, rotation));
    }

    // ---- Путь ISP и сравнение ----

    /// Выбирает путь ISP.
    pub(super) fn set_path(&mut self, path: IspPath) {
        if self.path != path {
            self.path = path;
            self.outbox.push(EngineCommand::SetPath(path));
        }
    }

    /// Выбирает режим сравнения.
    pub(super) fn set_mode(&mut self, mode: ComparisonMode) {
        if self.mode != mode {
            self.mode = mode;
            self.outbox.push(EngineCommand::SetComparison(self.comparison()));
        }
    }

    /// Меняет усиление вида «что убрано» (ввод с клавиатуры приводится к допустимому диапазону).
    pub(super) fn set_removed_gain(&mut self, factor: f32) {
        let gain = RemovedGain::clamped(factor);
        if self.removed_gain != gain {
            self.removed_gain = gain;
            self.outbox.push(EngineCommand::SetRemovedGain(gain));
        }
    }

    /// Выбирает, по какой стороне считать приборы (или выключает их).
    pub(super) fn set_scopes(&mut self, target: ScopesTarget) {
        if self.scopes != target {
            self.scopes = target;
            self.outbox.push(EngineCommand::SetScopes(target));
        }
    }

    /// Применяет стартовые настройки окна (`--start-view`, `--start-tab`, `--run-measures`). Меры сразу после
    /// запуска считаются, только если серия открыта аргументом `--open` (иначе считать не по чему).
    pub(super) fn apply_start_preset(&mut self, preset: &StartPreset, series_opened: bool) {
        self.set_path(start_isp_path(preset.path));
        self.set_mode(ComparisonMode::from_start_view(preset.view));
        self.bottom_tab = match preset.tab {
            // Приборы — умолчание вкладки; у вида «Совмещение» умолчание — его числа.
            StartTab::Scopes if self.mode.shows_alignment() => BottomTab::Alignment,
            StartTab::Scopes => BottomTab::Scopes,
            StartTab::Measures => BottomTab::Measures,
            StartTab::Alignment => BottomTab::Alignment,
        };
        if let (Some(frame), true) = (preset.frame, series_opened) {
            self.outbox.push(EngineCommand::Playback(PlaybackCommand::Seek(frame)));
        }
        if let Some(file) = &preset.set_a_file {
            self.file_name = file.clone();
            self.load_into(SettingsSlot::A);
        }
        if let Some(file) = &preset.set_b_file {
            self.file_name = file.clone();
            self.load_into(SettingsSlot::B);
        }
        self.set_demosaic(SettingsSlot::A, preset.demosaic_a);
        self.set_demosaic(SettingsSlot::B, preset.demosaic_b);
        if preset.run_measures && series_opened {
            self.start_measures();
        }
    }

    /// Запускает расчёт мер по открытой серии и набору A.
    pub(super) fn start_measures(&mut self) {
        let measured_frames = (self.measured_frames > 0).then_some(self.measured_frames);
        let reference_frames = (self.reference_frames > 0).then_some(self.reference_frames);
        self.outbox.push(EngineCommand::StartMeasures(MeasureRequest {
            measured_frames,
            reference_frames,
        }));
    }

    /// Прерывает расчёт мер.
    pub(super) fn cancel_measures(&mut self) {
        self.outbox.push(EngineCommand::CancelMeasures);
    }

    /// Сравнение, как его видит движок.
    pub(super) fn comparison(&self) -> Comparison {
        self.mode.comparison(self.shutter_split)
    }

    fn set_shutter_split(&mut self, split: f32) {
        // Сравнение чисел с плавающей точкой: «не изменилось» — это ровно то же число, ничего менее точного не нужно.
        if self.shutter_split != split {
            self.shutter_split = split;
            if self.mode.has_shutter() {
                self.outbox.push(EngineCommand::SetComparison(self.comparison()));
            }
        }
    }

    // ---- Наборы настроек ----

    /// Выбранный демозаик стороны A или B.
    pub(super) fn demosaic(&self, slot: SettingsSlot) -> LabDemosaic {
        match slot {
            SettingsSlot::A => self.demosaic[0],
            SettingsSlot::B => self.demosaic[1],
        }
    }

    /// Меняет демозаик стороны A или B; команда уходит движку только при изменении.
    pub(super) fn set_demosaic(&mut self, slot: SettingsSlot, demosaic: LabDemosaic) {
        let index = match slot {
            SettingsSlot::A => 0,
            SettingsSlot::B => 1,
        };
        if self.demosaic[index] != demosaic {
            self.demosaic[index] = demosaic;
            self.outbox.push(EngineCommand::SetDemosaic { slot, demosaic });
        }
    }

    /// Набор по слоту.
    pub(super) fn settings(&self, slot: SettingsSlot) -> &SettingsSet {
        match slot {
            SettingsSlot::A => &self.set_a,
            SettingsSlot::B => &self.set_b,
        }
    }

    fn settings_mut(&mut self, slot: SettingsSlot) -> &mut SettingsSet {
        match slot {
            SettingsSlot::A => &mut self.set_a,
            SettingsSlot::B => &mut self.set_b,
        }
    }

    fn queue_settings(&mut self, slot: SettingsSlot) {
        let settings = self.settings(slot).clone();
        self.outbox.push(EngineCommand::SetSettings { slot, settings });
    }

    /// Применяет правку набора; движку уходит набор, только если он изменился. Ошибка попадает в сообщение.
    pub(super) fn edit_settings(&mut self, slot: SettingsSlot, edit: StageEdit) {
        match apply_edit(self.settings_mut(slot), edit) {
            Ok(true) => self.queue_settings(slot),
            Ok(false) => {}
            Err(error) => self.notice = Some(Notice::Error(error.to_string())),
        }
    }

    /// «B = A».
    pub(super) fn copy_a_to_b(&mut self) {
        self.set_b = self.set_a.clone();
        self.queue_settings(SettingsSlot::B);
        self.notice = Some(Notice::Info("Набор B теперь равен набору A".to_owned()));
    }

    /// Сбрасывает память стадий обоих наборов.
    pub(super) fn reset_memory(&mut self) {
        self.outbox.push(EngineCommand::ResetMemory);
    }

    /// Строки «Различия A ↔ B».
    pub(super) fn difference_lines(&self) -> Vec<String> {
        self.set_a
            .differences(&self.set_b)
            .iter()
            .map(|difference| format::describe_difference(difference, &self.set_a))
            .collect()
    }

    // ---- Файлы наборов ----

    /// Перечитывает список файлов наборов.
    pub(super) fn refresh_files(&mut self) {
        match list_settings_files(&self.settings_dir) {
            Ok(files) => self.files = files,
            Err(error) => self.notice = Some(Notice::Error(error.to_string())),
        }
    }

    /// Сохраняет набор A в файл с введённым именем.
    pub(super) fn save_set_a(&mut self) {
        self.notice = Some(match save_settings(&self.settings_dir, &self.file_name, &self.set_a) {
            Ok(path) => Notice::Info(format!("Набор A сохранён: {}", path.display())),
            Err(error) => Notice::Error(error.to_string()),
        });
        self.refresh_files_keeping_notice();
    }

    /// Загружает файл с введённым именем в набор слота; движку уходит новый набор.
    pub(super) fn load_into(&mut self, slot: SettingsSlot) {
        match load_settings(&self.settings_dir, &self.file_name, &self.registry) {
            Ok(settings) => {
                *self.settings_mut(slot) = settings;
                self.queue_settings(slot);
                self.notice = Some(Notice::Info(format!(
                    "Файл «{}» загружен в набор {}",
                    self.file_name,
                    slot_name(slot)
                )));
            }
            Err(error) => self.notice = Some(Notice::Error(error.to_string())),
        }
    }

    /// Список файлов обновляется, но сообщение о только что сделанном действии остаётся.
    fn refresh_files_keeping_notice(&mut self) {
        let notice = self.notice.take();
        self.refresh_files();
        if self.notice.is_none() {
            self.notice = notice;
        }
    }

    // ---- Вид кадра ----

    /// Размер области кадра изменился (физические пиксели).
    pub(super) fn set_viewport(&mut self, viewport: PixelExtent) {
        if self.viewport != Some(viewport) {
            self.viewport = Some(viewport);
            self.outbox.push(EngineCommand::SetViewport(viewport));
        }
    }

    /// Раскладка кадра в области; `None` — нет серии или области нулевого размера.
    pub(super) fn placement(&self) -> Option<Placement> {
        let frame = self.frame?;
        let viewport = self.viewport?;
        let degenerate = frame.width == 0 || frame.height == 0 || viewport.width == 0 || viewport.height == 0;
        (!degenerate).then(|| Placement::new(viewport, frame, self.comparison().layout, self.view))
    }

    fn set_view(&mut self, view: ViewTransform) {
        if self.view != view {
            self.view = view;
            self.outbox.push(EngineCommand::SetView(view));
        }
    }

    /// Меняет масштаб на `steps` ступеней (положительные — крупнее); курсор — физические пиксели области,
    /// `None` — центр области (клавиатура).
    pub(super) fn zoom_steps(&mut self, steps: i32, cursor: Option<[u32; 2]>) {
        let direction = if steps > 0 {
            ZoomDirection::In
        } else {
            ZoomDirection::Out
        };
        let mut zoom = self.view.zoom;
        for _ in 0..steps.unsigned_abs() {
            zoom = step_zoom(zoom, direction);
        }
        self.set_zoom(zoom, cursor);
    }

    /// Ставит масштаб, удерживая под курсором тот же пиксель кадра.
    pub(super) fn set_zoom(&mut self, zoom: Zoom, cursor: Option<[u32; 2]>) {
        let (Some(placement), Some(viewport), Some(frame)) = (self.placement(), self.viewport, self.frame) else {
            return;
        };
        let cursor = cursor.unwrap_or([viewport.width / 2, viewport.height / 2]);
        let Some(panel) = panel_under(&placement, cursor) else {
            return;
        };
        self.set_view(zoom_about_cursor(&panel, cursor, zoom, frame));
    }

    /// Колесо мыши: щелчки (положительные — приблизить) копятся в ступени масштаба.
    pub(super) fn wheel_notches(&mut self, notches: f32, cursor: Option<[u32; 2]>) {
        let steps = self.wheel.feed(notches);
        if steps != 0 {
            self.zoom_steps(steps, cursor);
        }
    }

    /// Начало перетаскивания: нажатие у шторки двигает шторку, иначе увеличенный кадр.
    pub(super) fn begin_drag(&mut self, press_x_px: f32, grab_radius_px: f32) {
        let shutter_x = self.placement().and_then(|placement| placement.shutter_x);
        self.drag = drag_target(press_x_px, shutter_x, self.view.zoom, grab_radius_px);
    }

    /// Перетаскивание на `delta_px` (физические пиксели); `cursor_x_px` — курсор по горизонтали.
    pub(super) fn drag_by(&mut self, delta_px: [f32; 2], cursor_x_px: f32) {
        match self.drag {
            DragTarget::None => {}
            DragTarget::Shutter => {
                if let Some(viewport) = self.viewport {
                    self.set_shutter_split(split_from_cursor(cursor_x_px, viewport.width));
                }
            }
            DragTarget::Pan => {
                let (Some(placement), Some(frame)) = (self.placement(), self.frame) else {
                    return;
                };
                let Some(panel) = placement.panels.iter().flatten().next() else {
                    return;
                };
                let center = pan_center(
                    self.view.center,
                    [f64::from(delta_px[0]), f64::from(delta_px[1])],
                    panel.scale,
                    panel.rotation,
                    frame,
                );
                self.set_view(ViewTransform { center, ..self.view });
            }
        }
    }

    /// Конец перетаскивания.
    pub(super) fn end_drag(&mut self) {
        self.drag = DragTarget::None;
    }

    /// Что сейчас перетаскивают.
    pub(super) fn drag_target(&self) -> DragTarget {
        self.drag
    }

    /// Пиксель области под курсором по последней пробе (`None` — курсор вне кадра).
    pub(super) fn hover_pixel(&self) -> Option<[u32; 2]> {
        self.probe_sent.flatten()
    }

    /// Курсор над областью кадра (физические пиксели) или вне её.
    pub(super) fn set_probe(&mut self, pixel: Option<[u32; 2]>) {
        if self.probe_sent != Some(pixel) {
            self.probe_sent = Some(pixel);
            self.outbox.push(EngineCommand::SetProbe(pixel));
        }
    }

    // ---- Проигрывание ----

    /// Команда проигрывания.
    pub(super) fn playback(&mut self, command: PlaybackCommand) {
        self.outbox.push(EngineCommand::Playback(command));
    }

    /// Пробел: играет — пауза, стоит — играть.
    pub(super) fn toggle_play(&mut self, state: Option<PlayState>) {
        let command = match state {
            Some(PlayState::Playing) => PlaybackCommand::Pause,
            Some(PlayState::Paused) | None => PlaybackCommand::Play,
        };
        self.playback(command);
    }

    /// Переключает петлю.
    pub(super) fn toggle_loop(&mut self, current: LoopMode) {
        let next = match current {
            LoopMode::Loop => LoopMode::StopAtEnd,
            LoopMode::StopAtEnd => LoopMode::Loop,
        };
        self.playback(PlaybackCommand::SetLoop(next));
    }

    /// Выбирает темп.
    pub(super) fn set_tempo(&mut self, tempo: Tempo) {
        self.playback(PlaybackCommand::SetTempo(tempo));
    }
}

fn slot_name(slot: SettingsSlot) -> &'static str {
    match slot {
        SettingsSlot::A => "A",
        SettingsSlot::B => "B",
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;

/// Путь ISP стартового аргумента `--start-path` (тот же выбор у окна и у снимка без окна).
pub fn start_isp_path(path: crate::config::StartPath) -> IspPath {
    match path {
        crate::config::StartPath::Quality => IspPath::Quality,
        crate::config::StartPath::Viewfinder => IspPath::Viewfinder,
    }
}
