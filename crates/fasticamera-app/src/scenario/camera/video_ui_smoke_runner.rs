//! Исполнитель очереди шагов экрана `VIDEO`, общий для сценариев `video` и `video-budget`.
//!
//! Раньше эта машина жила внутри `video_ui_smoke.rs`. Второму сценарию (`video-budget`) нужна ровно та же:
//! подготовка (экран нарисовал кадр) → успокоение → шаги по очереди, у каждого своя стадия и таймаут стадии.
//! Здесь она вынесена без изменения поведения; отличия сценариев — в очереди шагов и в том, как собирается отчёт.
//!
//! Исполнитель ничего не судит сам: вердикт каждого шага — по наблюдению тика (`video_ui_smoke_steps`). Он только
//! (1) снимает наблюдение [`TickObs`], (2) опрашивает текущий шаг, (3) доставляет его команды экрану и рендеру,
//! (4) ведёт запись о каждом шаге и ролики.

use std::time::{Duration, Instant};

use camera_screen::CameraPresence;
use shell_contract::clock::MonotonicNanos;
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};

use super::engine_watch::fatal_failure;
use super::video_budget_obs::MeasureObs;
use super::video_ui_smoke_clips::ClipRecord;
use super::video_ui_smoke_obs::{ProbeObs, ScreenSlice, TickObs, video_ui_of};
use super::video_ui_smoke_report::VideoUiStepRecord;
use super::video_ui_smoke_steps::{Cmds, Poll, RenderRequest, SmokeStep};
use super::zoom_views::{EngineView, screen_shows_live_picture_of};
use crate::camera_presentation::CameraPresentationObservation;
use crate::camera_screen_input::{InputDelivery, ScreenInputInjector};
use crate::scenario::observing::{ScenarioContext, stage_fields};

/// Сколько ждём, пока экран камеры нарисует первый кадр.
const READY_TIMEOUT: Duration = Duration::from_secs(12);
/// Пауза после первого живого кадра: UI успокаивается, замер UI-бюджета стартует с чистого листа.
const SETTLE_BEFORE_STEPS: Duration = Duration::from_millis(500);

/// Снимать ли на каждом тике срез рендера для замера бюджета ([`MeasureObs`]). Копия статуса рендера на каждом тике
/// стоит дорого, поэтому сценарий `video` его не просит.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasureCapture {
    /// Не снимать: `TickObs::measure == None`.
    Skip,
    /// Снимать на каждом тике.
    EveryTick,
}

/// Фаза исполнителя.
enum Phase {
    Preparing {
        started_at: Instant,
    },
    Settling {
        since: Instant,
    },
    /// Идёт шаг `index`; `stage` и `stage_since` — текущая стадия шага и когда она началась (для таймаута).
    Running {
        index: usize,
        stage: String,
        stage_since: Instant,
        step_started: Instant,
    },
}

/// Итог одного тика исполнителя.
#[derive(Debug, PartialEq, Eq)]
pub enum RunnerTick {
    Continue,
    /// Очередь закончена: `None` — все шаги пройдены, `Some` — причина провала.
    Finished(Option<String>),
}

/// Что исполнитель накопил к концу прогона (для отчёта сценария).
pub struct RunnerOutcome {
    pub records: Vec<VideoUiStepRecord>,
    pub clips: Vec<ClipRecord>,
    pub input_refusals: u64,
    pub baseline_videos: usize,
    pub baseline_stills: usize,
}

/// Исполнитель очереди шагов.
pub struct StepRunner {
    injector: ScreenInputInjector,
    phase: Phase,
    steps: Vec<Box<dyn SmokeStep>>,
    measure: MeasureCapture,
    baseline_videos: usize,
    baseline_stills: usize,
    input_refusals: u64,
    records: Vec<VideoUiStepRecord>,
    clips: Vec<ClipRecord>,
}

impl StepRunner {
    /// Принимает очередь шагов. Отказ — причина текстом (камера не запущена, экран не установлен).
    pub fn start(
        context: &mut ScenarioContext<'_>,
        steps: Vec<Box<dyn SmokeStep>>,
        measure: MeasureCapture,
    ) -> Result<Self, String> {
        if let Err(unavailable) = context.camera.running() {
            return Err(unavailable.to_string());
        }
        let Some(injector) = context.camera_screen.input_injector() else {
            return Err(format!(
                "экран камеры не установлен ({:?})",
                context.camera_screen.status()
            ));
        };
        let (baseline_videos, baseline_stills) = context.camera_screen.recorded_video_media();
        context.emit_stage("started", stage_fields([("steps", steps.len().into())]));
        Ok(Self {
            injector,
            phase: Phase::Preparing {
                started_at: context.now,
            },
            measure,
            baseline_videos: baseline_videos.len(),
            baseline_stills: baseline_stills.len(),
            input_refusals: 0,
            records: Vec::with_capacity(steps.len()),
            clips: Vec::new(),
            steps,
        })
    }

    /// Один тик: наблюдение, опрос шага, доставка команд. `on_settled` вызывается один раз, когда экран успокоился
    /// и очередь шагов вот-вот начнётся (сценарий `video` снимает здесь счётчики UI «до»).
    pub fn tick(
        &mut self,
        context: &mut ScenarioContext<'_>,
        on_settled: impl FnOnce(&mut ScenarioContext<'_>),
    ) -> RunnerTick {
        let Ok(running) = context.camera.running() else {
            return RunnerTick::Continue;
        };
        let status = running.handle().status();
        if let Some(failure) = fatal_failure(&status) {
            return RunnerTick::Finished(Some(failure.describe()));
        }
        let Some(report) = context.camera_screen.report() else {
            if matches!(self.phase, Phase::Preparing { started_at } if context.now.duration_since(started_at) > READY_TIMEOUT)
            {
                return RunnerTick::Finished(Some("экран камеры не нарисовал первый кадр".to_owned()));
            }
            return RunnerTick::Continue;
        };
        let engine = EngineView::of(&status);
        let shows_live = match (context.gpu.observe_camera_presentation(), engine.active.as_ref()) {
            (CameraPresentationObservation::Live(pres), Some(active)) => pres
                .viewfinder
                .as_ref()
                .is_some_and(|vf| screen_shows_live_picture_of(&vf.continuity.recent_frames, &active.camera)),
            _ => false,
        };
        let ts = match context.time.monotonic() {
            Ok(ts) => ts,
            Err(error) => return RunnerTick::Finished(Some(format!("часы CLOCK_MONOTONIC: {error}"))),
        };
        let (all_videos, all_stills) = context.camera_screen.recorded_video_media();
        let render_observation = context.gpu.render.observe();
        let obs = TickObs {
            screen: ScreenSlice::of(&report),
            ui: video_ui_of(&report),
            sessions_configured: status.counters.sessions_configured,
            stream_fps: status
                .configured
                .as_ref()
                .map(|configured| configured.stream.frame_rate.frames_per_second()),
            engine_facing: engine.active.as_ref().map(|active| active.facing),
            engine,
            probe: ProbeObs::from_render(&render_observation),
            measure: match self.measure {
                MeasureCapture::Skip => None,
                // Движок и бэкенд камеры отдают свою часть счётчиков 3A (в статусе рендера её нет).
                MeasureCapture::EveryTick => MeasureObs::from_render(&render_observation)
                    .map(|measure| measure.with_backend(&status, &running.diagnostics_snapshot())),
            },
            clip_uris: all_videos.into_iter().skip(self.baseline_videos).collect(),
            still_uris: all_stills.into_iter().skip(self.baseline_stills).collect(),
            shows_live,
            surface: context.display.surface_size(),
            now: context.now,
            boottime_ns: context.time.boottime().ok().map(|moment| moment.as_nanos()),
            ts,
        };
        self.drive(&obs, context, on_settled)
    }

    /// Накопленное к концу прогона (после этого исполнитель больше не нужен).
    pub fn into_outcome(self) -> RunnerOutcome {
        RunnerOutcome {
            records: self.records,
            clips: self.clips,
            input_refusals: self.input_refusals,
            baseline_videos: self.baseline_videos,
            baseline_stills: self.baseline_stills,
        }
    }

    fn note_delivery(&mut self, delivery: InputDelivery) {
        if delivery != InputDelivery::Queued {
            self.input_refusals += 1;
        }
    }

    /// Вкладывает команды шага: сначала просьбы рендеру, потом действия экрана и образцы касания (доли поверхности
    /// -> пиксели).
    fn deliver(&mut self, cmds: Cmds, obs: &TickObs, context: &ScenarioContext<'_>) -> Result<(), String> {
        for request in cmds.render {
            let delivery = match request {
                RenderRequest::StartTimingWindow => context.gpu.start_video_path_timing_window(),
                RenderRequest::SuppressGpuWork(mask) => context.gpu.suppress_gpu_work_for_scenario(mask),
            };
            if !delivery.is_delivered() {
                return Err(format!("рендер не принял просьбу {request:?}: {delivery:?}"));
            }
        }
        for action in cmds.actions {
            let delivery = self.injector.inject(action);
            self.note_delivery(delivery);
        }
        for (phase, (x_fraction, y_fraction)) in cmds.touches {
            let Some(surface) = obs.surface else {
                return Err("размер поверхности неизвестен: некуда положить палец".to_owned());
            };
            let sample = touch_sample(
                phase,
                (x_fraction, y_fraction),
                surface.width_px,
                surface.height_px,
                obs.ts,
            );
            let delivery = self.injector.inject_touch(sample);
            self.note_delivery(delivery);
        }
        Ok(())
    }

    /// Один тик машины шагов: подготовка, успокоение, затем опрос текущего шага.
    fn drive(
        &mut self,
        obs: &TickObs,
        context: &mut ScenarioContext<'_>,
        on_settled: impl FnOnce(&mut ScenarioContext<'_>),
    ) -> RunnerTick {
        let now = obs.now;
        match &self.phase {
            Phase::Preparing { .. } => {
                if obs.screen.presence == CameraPresence::Live && obs.shows_live {
                    self.phase = Phase::Settling { since: now };
                }
                return RunnerTick::Continue;
            }
            Phase::Settling { since } => {
                if now.duration_since(*since) >= SETTLE_BEFORE_STEPS {
                    on_settled(context);
                    context.emit_stage("video_ready", stage_fields([]));
                    context.emit_stage(self.steps[0].name(), stage_fields([]));
                    self.phase = Phase::Running {
                        index: 0,
                        stage: self.steps[0].stage(),
                        stage_since: now,
                        step_started: now,
                    };
                }
                return RunnerTick::Continue;
            }
            Phase::Running { .. } => {}
        }
        let Phase::Running {
            index,
            stage,
            stage_since,
            step_started,
        } = &self.phase
        else {
            return RunnerTick::Continue;
        };
        let (index, stage, stage_since, step_started) = (*index, stage.clone(), *stage_since, *step_started);
        let mut cmds = Cmds::default();
        let poll = self.steps[index].poll(obs, &mut cmds);
        let (name, stage_now) = (self.steps[index].name(), self.steps[index].stage());
        if let Err(reason) = self.deliver(cmds, obs, context) {
            return RunnerTick::Finished(Some(format!("шаг {name}: {reason}")));
        }
        let duration_ms = u64::try_from(now.saturating_duration_since(step_started).as_millis()).unwrap_or(u64::MAX);
        match poll {
            Poll::Fail(reason) => {
                self.records.push(VideoUiStepRecord {
                    name,
                    passed: false,
                    duration_ms,
                    detail: reason.clone(),
                });
                RunnerTick::Finished(Some(format!("шаг {name} провален: {reason}")))
            }
            Poll::Done(detail) => {
                self.clips.extend(self.steps[index].clips());
                self.records.push(VideoUiStepRecord {
                    name,
                    passed: true,
                    duration_ms,
                    detail,
                });
                let next = index + 1;
                if next >= self.steps.len() {
                    return RunnerTick::Finished(None);
                }
                context.emit_stage(self.steps[next].name(), stage_fields([]));
                self.phase = Phase::Running {
                    index: next,
                    stage: self.steps[next].stage(),
                    stage_since: now,
                    step_started: now,
                };
                RunnerTick::Continue
            }
            Poll::Wait => {
                // Таймер стадии: смена стадии шага его сбрасывает, зависание на одной стадии — провал.
                let stage_timeout = self.steps[index].stage_timeout();
                if stage_now != stage {
                    self.phase = Phase::Running {
                        index,
                        stage: stage_now,
                        stage_since: now,
                        step_started,
                    };
                } else if now.saturating_duration_since(stage_since) > stage_timeout {
                    let reason = format!("таймаут {stage_timeout:?} на стадии «{stage_now}»");
                    self.records.push(VideoUiStepRecord {
                        name,
                        passed: false,
                        duration_ms,
                        detail: reason.clone(),
                    });
                    return RunnerTick::Finished(Some(format!("шаг {name} провален: {reason}")));
                }
                RunnerTick::Continue
            }
        }
    }
}

/// Образец касания пальца 0 в пикселях поверхности по долям экрана.
fn touch_sample(
    phase: TouchPhase,
    fraction: (f64, f64),
    width_px: u32,
    height_px: u32,
    at: MonotonicNanos,
) -> TouchSample {
    TouchSample {
        pointer: PointerId::new(0),
        phase,
        position: SurfacePoint {
            x_px: (fraction.0 * f64::from(width_px)) as f32,
            y_px: (fraction.1 * f64::from(height_px)) as f32,
        },
        time: at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_fractions_become_surface_pixels() {
        let sample = touch_sample(
            TouchPhase::Moved,
            (0.25, 0.5),
            1080,
            2400,
            MonotonicNanos::from_nanos(7),
        );
        assert_eq!(sample.phase, TouchPhase::Moved);
        assert_eq!(sample.position.x_px, 270.0);
        assert_eq!(sample.position.y_px, 1200.0);
        assert_eq!(sample.time, MonotonicNanos::from_nanos(7));
    }
}
