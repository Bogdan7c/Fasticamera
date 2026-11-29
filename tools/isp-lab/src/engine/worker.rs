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

use super::api::{Comparison, EngineCommand, IspPath, PlaybackReport, SeriesSummary, SettingsSlot};
use super::frame_job::{ComposePlan, FrameJobError, GpuKit, OpenSeries, probe_report, run_compose_only, run_frame};
use super::sides::Sides;
use super::{RepaintRequest, SharedSnapshot};
use crate::config::LabConfig;
use crate::gpu::compose::Composer;
use crate::gpu::context::create_context;
use crate::playback::{FrameWork, MemoryContinuity, PlayState, Playback};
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
    loop {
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
        if commands
            .iter()
            .any(|command| matches!(command, EngineCommand::Shutdown))
        {
            break;
        }
        for command in commands {
            engine.handle(command);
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
    comparison: Comparison,
    path: IspPath,
    view: Option<ViewTransform>,
    viewport: Option<PixelExtent>,
    probe: Option<[u32; 2]>,
    series: Option<OpenSeries>,
    playback: Option<Playback>,
    summary: Option<SeriesSummary>,
    /// Вид, окно или курсор сменились: картинку надо пересобрать.
    needs_recompose: bool,
    /// Путь или сравнение сменились: текущий кадр надо пересчитать.
    needs_reprocess: bool,
    /// Окну надо показать новое состояние, даже если кадра нет (открытие серии, её ошибка).
    needs_publish: bool,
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
        registry.validate().map_err(|error| format!("реестр стадий: {error}"))?;
        let defaults = SettingsSet::defaults(&registry);
        Ok(Self {
            kit: GpuKit {
                context,
                submitter,
                composer,
                registry,
                wait: config.gpu_wait,
            },
            snapshot,
            warmup_frames: config.pause_warmup_frames,
            settings: [defaults.clone(), defaults],
            comparison: Comparison::before_after(),
            path: IspPath::Quality,
            view: None,
            viewport: None,
            probe: None,
            series: None,
            playback: None,
            summary: None,
            needs_recompose: false,
            needs_reprocess: false,
            needs_publish: false,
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
                let sides_changed =
                    (comparison.left, comparison.right) != (self.comparison.left, self.comparison.right);
                self.comparison = comparison;
                if sides_changed {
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
                }
                if let Some(playback) = &mut self.playback {
                    playback.settings_changed();
                }
            }
            EngineCommand::Shutdown => {}
        }
    }

    fn open_series(&mut self, directory: &std::path::Path) {
        self.series = None;
        self.playback = None;
        self.summary = None;
        self.stream_counter += 1;
        match OpenSeries::open(directory, self.settings.clone(), StreamGeneration(self.stream_counter)) {
            Ok((series, summary)) => {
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
        let needed = Sides::with_memory(&Sides::needed(self.path, &self.comparison));
        if needed.is_empty() {
            return Ok(());
        }
        run_frame(&mut self.kit, series, index, reset_memory, None, &needed, self.path).map(|_| ())
    }

    /// Кадр с показом.
    fn process(&mut self, index: u64, reset_memory: bool) -> Result<(), FrameJobError> {
        let plan = self.compose_plan();
        let Some(series) = self.series.as_mut() else {
            return Ok(());
        };
        let needed = Sides::needed(self.path, &self.comparison);
        let outcome = run_frame(&mut self.kit, series, index, reset_memory, plan, &needed, self.path)?;
        self.last_timings = outcome.timings;
        if let Some(composed) = outcome.composed {
            let probe = probe_report(series, self.path, &composed);
            self.snapshot.update(|state| {
                state.picture = Some(std::sync::Arc::new(composed.picture));
                state.probe = probe;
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
            .map(|series| series.sides.memory_report())
            .unwrap_or_default();
        self.snapshot.update(|state| {
            state.series = self.summary.clone();
            state.frame = frame;
            state.playback = playback;
            state.timings = self.last_timings.clone();
            state.memory = memory;
            state.path = Some(self.path);
            state.frame_extent = self.path_frame_extent();
            state.error = self.error.clone();
            if self.series.is_none() {
                state.picture = None;
                state.probe = None;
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
