//! Поток движка: команды окна → состояние → работа над кадром → снимок для окна.
//!
//! # Цикл
//! 1. Собрать все пришедшие команды (их много, пока тянут ползунок: применяется последнее состояние).
//! 2. Спросить автомат проигрывания, что делать: кадр, пересчёт кадра с разбегом или ничего.
//! 3. Если кадр не нужен, но сменился вид, курсор или окно — пересобрать картинку из того, что уже посчитано.
//! 4. Опубликовать снимок и разбудить окно.
//!
//! Темп: при игре следующий кадр начинается не раньше, чем через `1 / (частота съёмки · темп)` после прошлого.
//! Быстрее GPU не будет: каждый кадр обрабатывается (решение сессии 02).

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use gpu_vulkan::one_shot_queue::OneShotSubmitter;
use isp_vulkan::quality::StreamGeneration;
use lab_stages::{SettingsSet, StageRegistry};

use super::alignment::setup::{LoadedMotionProfile, load_motion_profile};
use super::api::{
    Comparison, EngineCommand, IspPath, PlaybackReport, ScopesTarget, SeriesSummary, SettingsSlot, SideSource,
};
use super::frame_job::{ComposePlan, FrameJobError, GpuKit, OpenSeries, probe_report, run_compose_only, run_frame};
use super::measure_api::{MeasureRequest, MeasuresState};
use super::measure_job::{MeasureEnd, run_measures};
use super::measure_watch::InboxWatcher;
use super::sides::Sides;
use super::stage_facts::noise::{LoadedNoiseTable, load_noise_table};
use super::{RepaintRequest, SharedSnapshot};
use crate::config::LabConfig;
use crate::gpu::compose::Composer;
use crate::gpu::context::create_context;
use crate::gpu::mosaic_tap::TapDemand;
use crate::gpu::stand_scopes::StandScopes;
use crate::playback::{FrameWork, MemoryContinuity, PlayState, Playback};
use crate::removed_gain::RemovedGain;
use crate::view::{PixelExtent, ViewTransform};

/// Слотов очереди отправок: кадр в полёте один, запас — на кадр, чьё завершение ещё не наблюдено.
const SUBMIT_SLOTS: usize = 2;
/// Сколько последних кадров усредняет счётчик «играет N к/с».
const FPS_WINDOW_FRAMES: usize = 30;
/// Сколько ждать GPU при остановке движка.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(5);

/// Цикл движка (см. модуль).
pub(crate) fn run(
    config: LabConfig,
    registry: StageRegistry,
    inbox: Receiver<EngineCommand>,
    snapshot: SharedSnapshot,
    repaint: RepaintRequest,
) {
    let mut engine = match Engine::start(&config, registry, snapshot.clone()) {
        Ok(engine) => engine,
        Err(message) => {
            snapshot.update(|state| state.error = Some(message));
            repaint();
            // Без GPU делать нечего: ждём остановки, чтобы окно могло показать ошибку.
            while let Ok(command) = inbox.recv() {
                if matches!(command, EngineCommand::Shutdown) {
                    break;
                }
            }
            return;
        }
    };
    'engine: loop {
        let commands = match engine.wait_budget() {
            None => match inbox.recv() {
                Ok(command) => std::iter::once(command).chain(inbox.try_iter()).collect::<Vec<_>>(),
                Err(_) => break,
            },
            Some(wait) => match inbox.recv_timeout(wait) {
                Ok(command) => std::iter::once(command).chain(inbox.try_iter()).collect(),
                Err(RecvTimeoutError::Timeout) => Vec::new(),
                Err(RecvTimeoutError::Disconnected) => break,
            },
        };
        // Команды выполняются по порядку; работа над мерами откладывает всё, что пришло за её время, и эти команды
        // встают в голову очереди (после работы они выполнятся в порядке прихода).
        let mut queue: VecDeque<EngineCommand> = commands.into();
        while let Some(command) = queue.pop_front() {
            if matches!(command, EngineCommand::Shutdown) {
                break 'engine;
            }
            engine.handle(command);
            if let Some(request) = engine.take_measure_request() {
                // Команды, уже взятые из очереди, работа видит сама: она вернёт их вместе с пришедшими позже.
                let already_received: Vec<EngineCommand> = queue.drain(..).collect();
                queue.extend(engine.run_measures(request, already_received, &inbox, &repaint));
            }
        }
        if engine.step() {
            engine.publish();
            repaint();
        }
    }
    engine.shutdown();
}

/// Состояние движка.
struct Engine {
    kit: GpuKit,
    snapshot: SharedSnapshot,
    warmup_frames: u64,
    settings: [SettingsSet; 2],
    demosaic: [super::api::LabDemosaic; 2],
    comparison: Comparison,
    path: IspPath,
    view: Option<ViewTransform>,
    viewport: Option<PixelExtent>,
    probe: Option<[u32; 2]>,
    /// Усиление вида «что убрано».
    removed_gain: RemovedGain,
    /// По какой стороне считать приборы продукта.
    scopes: ScopesTarget,
    /// Профиль движения устройства для вида «Совмещение»: прочитан при запуске (или причина, почему нет).
    motion_profile: LoadedMotionProfile,
    /// Таблица шума устройства для стадий: прочитана при запуске (или причина, почему нет); разбирается на серию.
    noise_table: LoadedNoiseTable,
    series: Option<OpenSeries>,
    playback: Option<Playback>,
    summary: Option<SeriesSummary>,
    /// Вид, окно или курсор сменились: картинку надо пересобрать.
    needs_recompose: bool,
    /// Путь или сравнение сменились: текущий кадр надо пересчитать.
    needs_reprocess: bool,
    /// Окну надо показать новое состояние, даже если кадра нет (открытие серии, её ошибка).
    needs_publish: bool,
    /// Меры шумодава: последнее состояние для окна.
    measures: MeasuresState,
    /// Запрос на расчёт мер, который цикл выполнит сразу после обработки команды.
    pending_measures: Option<MeasureRequest>,
    picture_generation: u64,
    stream_counter: u64,
    frame_started: Option<Instant>,
    shown_times: VecDeque<Instant>,
    last_timings: Vec<super::api::SideTiming>,
    error: Option<String>,
}

impl Engine {
    fn start(config: &LabConfig, registry: StageRegistry, snapshot: SharedSnapshot) -> Result<Self, String> {
        let context = create_context(config).map_err(|error| format!("GPU не поднялся: {error}"))?;
        let submitter =
            OneShotSubmitter::new(&context, SUBMIT_SLOTS).map_err(|error| format!("очередь отправок: {error}"))?;
        let composer = Composer::new(&context).map_err(|error| format!("сборка картинки окна: {error}"))?;
        let scopes = StandScopes::new(&context).map_err(|error| format!("приборы: {error}"))?;
        registry.validate().map_err(|error| format!("реестр стадий: {error}"))?;
        let defaults = SettingsSet::defaults(&registry);
        Ok(Self {
            kit: GpuKit {
                context,
                submitter,
                composer,
                scopes,
                registry,
                wait: config.gpu_wait,
            },
            snapshot,
            warmup_frames: config.pause_warmup_frames,
            settings: [defaults.clone(), defaults],
            demosaic: [super::api::LabDemosaic::default(); 2],
            comparison: Comparison::before_after(),
            path: IspPath::Quality,
            view: None,
            viewport: None,
            probe: None,
            removed_gain: RemovedGain::default(),
            scopes: ScopesTarget::Side(SideSource::SetA),
            motion_profile: load_motion_profile(&config.motion_profile),
            noise_table: load_noise_table(&config.noise_table),
            series: None,
            playback: None,
            summary: None,
            needs_recompose: false,
            needs_reprocess: false,
            needs_publish: false,
            measures: MeasuresState::Idle,
            pending_measures: None,
            picture_generation: 0,
            stream_counter: 0,
            frame_started: None,
            shown_times: VecDeque::new(),
            last_timings: Vec::new(),
            error: None,
        })
    }

    /// Сколько можно ждать команды: `None` — сколько угодно (делать нечего), иначе до срока следующего кадра.
    ///
    /// Каждый флаг работы снимается тем шагом, который вернул «пора» (см. [`Self::step`]): ожидание нулевой
    /// длины не повторяется без дела.
    fn wait_budget(&self) -> Option<Duration> {
        if self.needs_publish || self.needs_recompose {
            return Some(Duration::ZERO);
        }
        let playback = self.playback.as_ref()?;
        if self.needs_reprocess {
            return Some(Duration::ZERO);
        }
        match playback.next_work() {
            FrameWork::Idle => None,
            FrameWork::Rerender { .. } => Some(Duration::ZERO),
            FrameWork::Process { .. } => Some(self.until_next_frame_due(playback)),
        }
    }

    fn until_next_frame_due(&self, playback: &Playback) -> Duration {
        let (Some(started), Some(summary)) = (self.frame_started, self.summary.as_ref()) else {
            return Duration::ZERO;
        };
        if playback.state() != PlayState::Playing || summary.capture_fps <= 0.0 {
            return Duration::ZERO;
        }
        let interval = Duration::from_secs_f64(1.0 / (summary.capture_fps * playback.tempo().fraction()));
        interval.saturating_sub(started.elapsed())
    }

    fn handle(&mut self, command: EngineCommand) {
        match command {
            EngineCommand::OpenSeries(directory) => self.open_series(&directory),
            EngineCommand::Playback(command) => {
                if let Some(playback) = &mut self.playback {
                    playback.command(command);
                }
            }
            EngineCommand::SetPath(path) => {
                // Вид не сбрасывается: им владеет окно (оно пришлёт «вписать» для нового размера кадра).
                if self.path != path {
                    self.path = path;
                    self.needs_reprocess = true;
                }
            }
            EngineCommand::SetComparison(comparison) => {
                // Пересчёт нужен, когда меняется то, что считает кадр (стороны и срезы), а не просто пара источников:
                // `Single(Left)` ↔ `Single(Right)` с той же парой показывает другую сторону, которую могли не считать.
                let work_changed =
                    Sides::work_differs(self.path, &self.comparison, &comparison, self.scopes.quality_side());
                self.comparison = comparison;
                if work_changed {
                    self.needs_reprocess = true;
                } else {
                    self.needs_recompose = true;
                }
            }
            EngineCommand::SetSettings { slot, settings } => {
                let index = match slot {
                    SettingsSlot::A => 0,
                    SettingsSlot::B => 1,
                };
                self.settings[index] = settings.clone();
                if let Some(series) = &mut self.series {
                    series.sides.set_settings(slot, settings);
                }
                if let Some(playback) = &mut self.playback {
                    playback.settings_changed();
                }
            }
            EngineCommand::SetDemosaic { slot, demosaic } => {
                let index = match slot {
                    SettingsSlot::A => 0,
                    SettingsSlot::B => 1,
                };
                if self.demosaic[index] != demosaic {
                    self.demosaic[index] = demosaic;
                    if let Some(series) = &mut self.series {
                        series.sides.set_demosaic(slot, demosaic);
                    }
                    self.needs_reprocess = true;
                    if let Some(playback) = &mut self.playback {
                        playback.settings_changed();
                    }
                }
            }
            EngineCommand::SetViewport(viewport) => {
                if self.viewport != Some(viewport) {
                    self.viewport = Some(viewport);
                    self.needs_recompose = true;
                }
            }
            EngineCommand::SetView(view) => {
                self.view = Some(view);
                self.needs_recompose = true;
            }
            EngineCommand::SetProbe(probe) => {
                if self.probe != probe {
                    self.probe = probe;
                    self.needs_recompose = true;
                }
            }
            EngineCommand::ResetMemory => {
                if let Some(series) = &mut self.series {
                    series.sides.reset_all_memory();
                    series.alignment.forget();
                }
                if let Some(playback) = &mut self.playback {
                    playback.settings_changed();
                }
            }
            EngineCommand::SetRemovedGain(gain) => {
                if self.removed_gain != gain {
                    self.removed_gain = gain;
                    // Срезы лежат в буферах: вид пересобирается из них, кадр не пересчитывается.
                    self.needs_recompose = true;
                }
            }
            EngineCommand::SetScopes(target) => {
                if self.scopes != target {
                    self.scopes = target;
                    self.needs_reprocess = true;
                    if target == ScopesTarget::Off {
                        self.snapshot.update(|state| state.scopes = None);
                    }
                }
            }
            EngineCommand::StartMeasures(request) => self.pending_measures = Some(request),
            // Расчёта нет (иначе команда прервала бы его раньше, чем сюда попала): отменять нечего.
            EngineCommand::CancelMeasures => {}
            EngineCommand::Shutdown => {}
        }
    }

    /// Запрос на расчёт мер, ждущий выполнения (забирается один раз).
    fn take_measure_request(&mut self) -> Option<MeasureRequest> {
        self.pending_measures.take()
    }

    /// Считает меры по текущей серии и набору A, пока не закончит или пока не придёт прерывающая команда. Отдаёт
    /// все команды, пришедшие за время работы: цикл выполнит их после неё в том же порядке.
    fn run_measures(
        &mut self,
        request: MeasureRequest,
        already_received: Vec<EngineCommand>,
        inbox: &Receiver<EngineCommand>,
        repaint: &RepaintRequest,
    ) -> Vec<EngineCommand> {
        let Some(series) = self.series.as_mut() else {
            self.measures = MeasuresState::Failed("серия не открыта: меры считать не по чему".to_owned());
            self.needs_publish = true;
            return already_received;
        };
        let mut watcher = InboxWatcher::new(inbox, &self.snapshot, repaint, already_received);
        let result = run_measures(&mut self.kit, series, request, &mut watcher);
        let deferred = watcher.into_deferred();
        self.measures = match result {
            Ok(MeasureEnd::Finished(table)) => MeasuresState::Finished(std::sync::Arc::new(*table)),
            Ok(MeasureEnd::Interrupted(progress)) => MeasuresState::Interrupted(progress),
            Err(error) => {
                if matches!(error, super::measure_job::MeasureJobError::Frame(_)) {
                    // Кадр отказал посреди работы: состояние сторон неизвестно, как и после сбоя обычного кадра.
                    self.recover_after_failure();
                }
                MeasuresState::Failed(error.to_string())
            }
        };
        // Работа использовала сторону A и срез: показанный кадр надо посчитать заново.
        self.needs_reprocess = true;
        self.needs_publish = true;
        deferred
    }

    fn open_series(&mut self, directory: &std::path::Path) {
        self.series = None;
        self.playback = None;
        self.summary = None;
        self.stream_counter += 1;
        self.measures = MeasuresState::Idle;
        match OpenSeries::open_with_motion(
            directory,
            self.settings.clone(),
            StreamGeneration(self.stream_counter),
            &self.motion_profile,
            &self.noise_table,
        ) {
            Ok((mut series, summary)) => {
                series.sides.set_demosaic(SettingsSlot::A, self.demosaic[0]);
                series.sides.set_demosaic(SettingsSlot::B, self.demosaic[1]);
                self.playback = Some(Playback::new(summary.frames_written, self.warmup_frames));
                self.summary = Some(summary);
                self.series = Some(series);
                self.error = None;
            }
            Err(message) => self.error = Some(message),
        }
        // И удача, и отказ меняют то, что видит окно (серия, ошибка, пустая картинка).
        self.needs_publish = true;
    }

    /// Один шаг работы. `true` — есть что показать окну.
    fn step(&mut self) -> bool {
        let publish = std::mem::take(&mut self.needs_publish);
        let Some(playback) = self.playback.as_ref() else {
            // Серии нет: пересобирать и пересчитывать нечего, флаги снимаются, чтобы поток не крутился вхолостую.
            self.needs_recompose = false;
            self.needs_reprocess = false;
            return publish;
        };
        let playing = playback.state() == PlayState::Playing;
        let mut work = playback.next_work();
        if playing {
            // При игре новое сравнение или путь и так придут со следующим кадром.
            self.needs_reprocess = false;
        }
        if work == FrameWork::Idle
            && std::mem::take(&mut self.needs_reprocess)
            && let Some(index) = playback.shown()
        {
            work = FrameWork::Rerender {
                warmup_from: index.saturating_sub(self.warmup_frames),
                index,
            };
        }
        let frame_not_due = matches!(work, FrameWork::Process { .. }) && !self.until_next_frame_due(playback).is_zero();
        if work == FrameWork::Idle || frame_not_due {
            // Между кадрами (или на паузе) вид, курсор и окно пересобираются сразу, не дожидаясь кадра.
            if std::mem::take(&mut self.needs_recompose) {
                self.recompose();
                return true;
            }
            return publish;
        }
        self.frame_started = Some(Instant::now());
        let shown = match work {
            FrameWork::Idle => Ok(()),
            FrameWork::Process { index, memory } => self.process(index, memory == MemoryContinuity::ResetBefore),
            FrameWork::Rerender { warmup_from, index } => self.rerender(warmup_from, index),
        };
        self.finish_work(work, shown)
    }

    /// Пересчёт кадра с разбегом: память стадий сбрасывается и набирается заново по кадрам перед `index`.
    fn rerender(&mut self, warmup_from: u64, index: u64) -> Result<(), FrameJobError> {
        for warmup in warmup_from..index {
            self.warm_up(warmup, warmup == warmup_from)?;
        }
        self.process(index, warmup_from == index)
    }

    fn finish_work(&mut self, work: FrameWork, shown: Result<(), FrameJobError>) -> bool {
        self.needs_recompose = false;
        self.needs_reprocess = false;
        match shown {
            Ok(()) => {
                if let Some(playback) = &mut self.playback {
                    playback.done(work);
                }
                self.error = None;
                self.note_shown();
            }
            Err(error) => {
                self.error = Some(error.to_string());
                // Кадр не показан: автомат не сдвигается, игра встаёт (иначе ошибка мигала бы на каждом кадре).
                if let Some(playback) = &mut self.playback {
                    playback.abandon(work);
                }
                self.recover_after_failure();
            }
        }
        true
    }

    /// После сбоя кадра состояние сторон и сборки неизвестно (часть команд записана, слоты не освобождены).
    /// GPU дожидается, стороны и сборка пересоздаются с нуля: память стадий начнётся заново, а следующий кадр не
    /// упрётся в «слот уже привязан».
    fn recover_after_failure(&mut self) {
        if let Err(error) = self.kit.context.wait_idle() {
            self.error = Some(format!(
                "{}; GPU не дождались после сбоя: {error}",
                self.error.clone().unwrap_or_default()
            ));
        }
        if let Some(series) = &mut self.series {
            series.sides.discard_all();
            series.alignment.discard_gpu();
            series.shown = None;
        }
        match Composer::new(&self.kit.context) {
            Ok(composer) => self.kit.composer = composer,
            Err(error) => self.error = Some(format!("сборка картинки окна не пересоздалась: {error}")),
        }
    }

    /// Кадр разбега: считают только стороны с памятью стадий (продукту и видоискателю разбег не нужен), картинка
    /// окна не собирается.
    fn warm_up(&mut self, index: u64, reset_memory: bool) -> Result<(), FrameJobError> {
        let Some(series) = self.series.as_mut() else {
            return Ok(());
        };
        let needed = Sides::with_memory(&Sides::needed_with_scopes(
            self.path,
            &self.comparison,
            self.scopes.quality_side(),
        ));
        if needed.is_empty() {
            return Ok(());
        }
        // Кадры разбега ничего не показывают: срез им не нужен.
        series.sides.set_tap_demand(SettingsSlot::A, TapDemand::Off);
        series.sides.set_tap_demand(SettingsSlot::B, TapDemand::Off);
        run_frame(&mut self.kit, series, index, reset_memory, None, &needed, self.path).map(|_| ())
    }

    /// Кадр с показом.
    fn process(&mut self, index: u64, reset_memory: bool) -> Result<(), FrameJobError> {
        let plan = self.compose_plan();
        let Some(series) = self.series.as_mut() else {
            return Ok(());
        };
        let needed = Sides::needed_with_scopes(self.path, &self.comparison, self.scopes.quality_side());
        // Срез мозаики нужен только наборам, чей вид «что убрано» показан.
        let removed = Sides::removed_slots(self.path, &self.comparison);
        for slot in [SettingsSlot::A, SettingsSlot::B] {
            let demand = if removed.contains(&slot) {
                TapDemand::Wanted
            } else {
                TapDemand::Off
            };
            series.sides.set_tap_demand(slot, demand);
        }
        let outcome = run_frame(&mut self.kit, series, index, reset_memory, plan, &needed, self.path)?;
        self.last_timings = outcome.timings;
        if let Some(composed) = outcome.composed {
            let probe = probe_report(series, self.path, &composed);
            let scopes = outcome.scopes.map(std::sync::Arc::new);
            self.snapshot.update(|state| {
                state.picture = Some(std::sync::Arc::new(composed.picture));
                state.probe = probe;
                state.scopes = scopes;
            });
        }
        Ok(())
    }

    /// Пересборка картинки без нового кадра (вид, окно, курсор).
    fn recompose(&mut self) {
        let Some(plan) = self.compose_plan() else {
            return;
        };
        let Some(series) = self.series.as_mut() else {
            return;
        };
        if series.shown.is_none() {
            // Кадр обработан без картинки (окно ещё не прислало размер) или стороны пересозданы после сбоя:
            // собирать не из чего — кадр пересчитывается.
            self.needs_reprocess = true;
            return;
        }
        match run_compose_only(&mut self.kit, series, plan) {
            Ok(composed) => {
                let probe = probe_report(series, self.path, &composed);
                self.snapshot.update(|state| {
                    state.picture = Some(std::sync::Arc::new(composed.picture));
                    state.probe = probe;
                });
            }
            Err(error) => {
                self.error = Some(error.to_string());
                self.recover_after_failure();
            }
        }
    }

    /// План сборки картинки: нужно знать окно; вид по умолчанию — «вписать».
    fn compose_plan(&mut self) -> Option<ComposePlan> {
        let viewport = self.viewport?;
        if viewport.width == 0 || viewport.height == 0 {
            return None;
        }
        let frame = self.path_frame_extent()?;
        let view = *self.view.get_or_insert_with(|| ViewTransform::fit(frame));
        self.picture_generation += 1;
        Some(ComposePlan {
            path: self.path,
            comparison: self.comparison,
            view,
            viewport,
            probe: self.probe,
            generation: self.picture_generation,
            removed_gain: self.removed_gain,
            scopes: self.scopes,
        })
    }

    /// Размер кадра текущего пути: качество — полезная область, видоискатель — ячейка 2×2 → один пиксель.
    fn path_frame_extent(&self) -> Option<PixelExtent> {
        let frame = self.summary.as_ref()?.frame;
        Some(match self.path {
            IspPath::Quality => frame,
            IspPath::Viewfinder => PixelExtent {
                width: frame.width / 2,
                height: frame.height / 2,
            },
        })
    }

    fn note_shown(&mut self) {
        self.shown_times.push_back(Instant::now());
        while self.shown_times.len() > FPS_WINDOW_FRAMES {
            self.shown_times.pop_front();
        }
    }

    fn achieved_fps(&self) -> f64 {
        match (self.shown_times.front(), self.shown_times.back()) {
            (Some(first), Some(last)) if self.shown_times.len() > 1 => {
                let seconds = last.duration_since(*first).as_secs_f64();
                if seconds > 0.0 {
                    (self.shown_times.len() - 1) as f64 / seconds
                } else {
                    0.0
                }
            }
            _ => 0.0,
        }
    }

    fn publish(&self) {
        let playback = self.playback.as_ref().map(|playback| PlaybackReport {
            state: playback.state(),
            loop_mode: playback.loop_mode(),
            tempo: playback.tempo(),
            achieved_fps: if playback.state() == PlayState::Playing {
                self.achieved_fps()
            } else {
                0.0
            },
        });
        let frame = self
            .series
            .as_ref()
            .and_then(|series| series.shown.as_ref())
            .map(|shown| shown.report.clone());
        let memory = self
            .series
            .as_ref()
            .map(|series| series.sides.memory_report(self.path))
            .unwrap_or_default();
        let stage_outcomes = self
            .series
            .as_ref()
            .map(|series| series.sides.stage_outcomes(self.path))
            .unwrap_or_default();
        // Причина «нет модели шума» — серии (или таблицы, если серия не открыта): окно показывает её словами.
        let noise_model_problem = match &self.series {
            Some(series) => series.stage_facts.noise_problem().map(str::to_owned),
            None => self.noise_table.as_ref().err().cloned(),
        };
        // Числа совмещения нужны, только пока вид показан: иначе окно показывало бы устаревший ответ.
        let alignment_shown = !Sides::alignment_displays(self.path, &self.comparison).is_empty();
        let alignment = self
            .series
            .as_ref()
            .filter(|_| alignment_shown)
            .and_then(|series| series.alignment.report().cloned());
        self.snapshot.update(|state| {
            state.series = self.summary.clone();
            state.frame = frame;
            state.playback = playback;
            state.timings = self.last_timings.clone();
            state.memory = memory;
            state.stage_outcomes = stage_outcomes;
            state.noise_model_problem = noise_model_problem;
            state.path = Some(self.path);
            state.frame_extent = self.path_frame_extent();
            state.error = self.error.clone();
            state.measures = self.measures.clone();
            state.alignment = alignment;
            if self.series.is_none() {
                state.picture = None;
                state.probe = None;
                state.scopes = None;
            }
        });
    }

    fn shutdown(&mut self) {
        // Серия и стороны отпускаются раньше, чем очередь дождётся GPU: ожидание — с таймаутом, без вечных ждунов.
        if let Err(error) = self.kit.submitter.drain(SHUTDOWN_DRAIN) {
            eprintln!("isp-lab: GPU не дождались при остановке: {error}");
        }
        self.series = None;
    }
}
