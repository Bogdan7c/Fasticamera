//! Шаг «запись» сценария `video-budget`: ОДНА запись заданной длины через настоящий экран `VIDEO` с окном замера.
//!
//! Порядок (каждая стадия доказывается наблюдением, а не доставкой команды):
//! 1. `WaitArmed` — видеопуть взведён под формат плана, видоискатель живой;
//! 2. маска подавления работ (если план просит): команда рендеру → ждём, пока СТАТУС рендера покажет ровно эту
//!    маску. Показ экрана (`screen_presentation`) сюда не входит: пока он подавлен, экран не принимает нажатий
//!    (источник UI не получает `produce_frame`), поэтому он включается только внутри записи и снимается перед стопом;
//! 3. окно замера: команда «начать окно» → ждём, пока `window.number` в статусе вырастет. ТОЛЬКО ПОСЛЕ ЭТОГО
//!    нажимается `Record`: окно начинается строго до записи;
//! 4. запись: `Hold` держит её нужное время по часам, внутри выполняются действия плана по расписанию;
//! 5. перед стопом снимается снимок сводок окна (до стопа, чтобы хвост остановки не размывал круги потока), потом
//!    нажимается стоп и ждётся файл; счётчики потерь берутся на тике «файл сохранён».
//!
//! Итог шаг кладёт в [`MeasurementSlot`]; отчёт собирает сценарий (`video_budget_report`).

use std::time::{Duration, Instant};

use render_loop::viewfinder::GpuWorkSuppression;

use super::video_budget_actions::{ActionPoll, ActionRun, ScheduledAction, recorder_problem, schedule_of};
use super::video_budget_denoiser::{DenoiserSnapshot, DenoiserWindowRecorder};
use super::video_budget_measurement::{ActionRecord, MeasurementSlot, RecordingMeasurement};
use super::video_budget_obs::MeasureObs;
use super::video_budget_stabilizer::{StabilizerSnapshot, StabilizerWindowRecorder};
use super::video_budget_three_a::{ThreeASnapshot, ThreeAWindowRecorder};
use super::video_render_integrity::RenderRecordingIntegrity;
use super::video_ui_smoke_clips::ClipRecord;
use super::video_ui_smoke_obs::TickObs;
use super::video_ui_smoke_steps::{
    ClipRun, Cmds, Poll, RenderRequest, STAGE_TIMEOUT, SmokeStep, armed_spec_verdict, need_probe, need_ui,
};
use super::video_ui_smoke_steps_record::DUAL_CAM_MAX_FPS;
use crate::video_budget_config::{BudgetAcceptance, BudgetAction, VideoBudgetPlan};

/// Имя шага (оно же `expect.step` у ролика).
pub const STEP_NAME: &str = "video_budget_record";
/// Сколько ждём, пока статус рендера подтвердит маску подавления (команда доставляется за тик-два).
pub const MASK_CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);
/// Сколько ждём взвода пути под план, прежде чем провалиться с причиной расхождения.
pub const ARMED_TIMEOUT: Duration = Duration::from_secs(15);

/// Что шагу записи нужно от плана (без лишнего: остальное плана шаг не касается).
#[derive(Debug, Clone, PartialEq)]
pub struct RecordSettings {
    pub duration: Duration,
    /// Пауза между «путь взведён» и нажатием `Record` (`pre_record_ms` плана; `0` — без паузы).
    pub pre_record: Duration,
    pub actions: Vec<BudgetAction>,
    /// Маска, безопасная до записи (показ экрана не подавлен).
    pub early_mask: GpuWorkSuppression,
    /// Полная маска плана (внутри записи).
    pub full_mask: GpuWorkSuppression,
    /// План подавляет показ экрана: он включается внутри записи и снимается перед стопом.
    pub screen_presentation_inside_recording: bool,
    pub acceptance: BudgetAcceptance,
    /// Потолок частоты файла по плану (`Dual-Cam`).
    pub max_fps: Option<u32>,
}

impl RecordSettings {
    pub fn of(plan: &VideoBudgetPlan) -> Self {
        Self {
            duration: plan.duration(),
            pre_record: plan.pre_record(),
            actions: plan.actions.clone(),
            early_mask: plan.suppression_mask_with_screen_alive(),
            full_mask: plan.suppression_mask(),
            screen_presentation_inside_recording: plan.suppresses_screen_presentation(),
            acceptance: plan.acceptance,
            max_fps: plan.dual_cam.then_some(DUAL_CAM_MAX_FPS),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    WaitArmed,
    /// Пауза `pre_record_ms`: путь взведён, стабилизатор работает, `Record` ещё не нажат.
    PreRecordWait,
    EarlyMask,
    WaitEarlyMask,
    StartWindow,
    WaitWindow,
    Press,
    WaitStart,
    LateMask,
    WaitLateMask,
    Hold,
    LiftMask,
    WaitMaskLifted,
    Stop,
    WaitSaved,
}

/// Исход проверки маски по статусу рендера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MaskCheck {
    Pending,
    Applied,
    NotApplied,
}

/// Снимок на выходе из записи (до нажатия стопа).
#[derive(Debug, Clone)]
struct StopSnapshot {
    timing: render_loop::path_timing::VideoPathTiming,
    suppression: GpuWorkSuppression,
    late_latch: render_loop::config::LateLatchMode,
    recorded_ms: u64,
    window_ms: u64,
    session_fps: Option<f64>,
    stream_fps: Option<u32>,
}

/// Действие, которое идёт сейчас, и когда оно началось.
struct RunningAction {
    run: ActionRun,
    started_at_ms: u64,
    started: Instant,
}

/// Шаг записи.
pub struct BudgetRecord {
    settings: RecordSettings,
    slot: MeasurementSlot,
    run: ClipRun,
    stage: Stage,
    /// Куда идти после подтверждения окна (после раннего окна — на `Press`, после позднего — в `Hold`).
    after_window: Stage,
    window_number_before: u64,
    window_started_at: Option<Instant>,
    mask_since: Option<Instant>,
    armed_since: Option<Instant>,
    /// Тик, на котором путь впервые оказался взведённым под план и показывает живую картинку: от него идёт пауза.
    armed_at: Option<Instant>,
    suppression_confirmed: bool,
    warnings: Vec<String>,
    integrity_before: Option<RenderRecordingIntegrity>,
    /// Снимки счётчиков стабилизатора на нажатии `Record` и перед `Stop`; итог собирается при сохранении файла.
    stabilizer: StabilizerWindowRecorder,
    /// То же для шумодава: снимки на нажатии `Record` и перед `Stop`.
    denoiser: DenoiserWindowRecorder,
    three_a: ThreeAWindowRecorder,
    schedule: Vec<ScheduledAction>,
    next_action: usize,
    current_action: Option<RunningAction>,
    finished_actions: Vec<ActionRecord>,
    snapshot: Option<StopSnapshot>,
    clip: Option<ClipRecord>,
}

impl BudgetRecord {
    pub fn new(settings: RecordSettings, slot: MeasurementSlot) -> Self {
        let schedule = schedule_of(&settings.actions, settings.duration);
        Self {
            settings,
            slot,
            run: ClipRun::new(STEP_NAME),
            stage: Stage::WaitArmed,
            after_window: Stage::Press,
            window_number_before: 0,
            window_started_at: None,
            mask_since: None,
            armed_since: None,
            armed_at: None,
            suppression_confirmed: true,
            warnings: Vec::new(),
            integrity_before: None,
            stabilizer: StabilizerWindowRecorder::default(),
            denoiser: DenoiserWindowRecorder::default(),
            three_a: ThreeAWindowRecorder::default(),
            schedule,
            next_action: 0,
            current_action: None,
            finished_actions: Vec::new(),
            snapshot: None,
            clip: None,
        }
    }

    /// Проверка маски по статусу; `mask_since` заводит таймер подтверждения при первом вопросе.
    fn check_mask(&mut self, measure: &MeasureObs, wanted: GpuWorkSuppression, now: Instant) -> MaskCheck {
        if measure.gpu_work_suppression == wanted {
            return MaskCheck::Applied;
        }
        let since = *self.mask_since.get_or_insert(now);
        if now.saturating_duration_since(since) > MASK_CONFIRM_TIMEOUT {
            MaskCheck::NotApplied
        } else {
            MaskCheck::Pending
        }
    }

    /// Маска не подтвердилась: «обязательная приёмка» — провал, «только измерить» — запись идёт, но отчёт честно
    /// говорит, что состояние не действовало.
    fn mask_not_applied(&mut self, wanted: GpuWorkSuppression, measure: &MeasureObs) -> Result<(), String> {
        let reason = format!(
            "статус рендера не подтвердил маску подавления {wanted:?} за {MASK_CONFIRM_TIMEOUT:?}: действует {:?}",
            measure.gpu_work_suppression
        );
        match self.settings.acceptance {
            BudgetAcceptance::Enforce => Err(reason),
            BudgetAcceptance::MeasureOnly => {
                self.suppression_confirmed = false;
                self.warnings.push(reason);
                Ok(())
            }
        }
    }

    fn request_mask(&mut self, mask: GpuWorkSuppression, cmds: &mut Cmds, now: Instant) {
        cmds.render.push(RenderRequest::SuppressGpuWork(mask));
        self.mask_since = Some(now);
    }

    fn request_window(&mut self, measure: &MeasureObs, cmds: &mut Cmds) {
        self.window_number_before = measure.timing.window.number;
        cmds.render.push(RenderRequest::StartTimingWindow);
    }

    /// Сколько записано по часам телефона.
    fn recorded_for(&self, now: Instant) -> Duration {
        self.run.recorded_for(now)
    }

    /// Одно действие плана: начать по расписанию или продвинуть идущее. `Err` — причина провала шага.
    fn drive_actions(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Result<(), String> {
        let recorded = self.recorded_for(obs.now);
        if let Some(current) = self.current_action.as_mut() {
            match current.run.poll(obs, cmds) {
                ActionPoll::Running => {}
                ActionPoll::Done(detail) => {
                    let took = obs.now.saturating_duration_since(current.started);
                    self.finished_actions.push(ActionRecord {
                        action: current.run.action(),
                        started_at_ms: current.started_at_ms,
                        took_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
                        detail,
                    });
                    self.current_action = None;
                }
                ActionPoll::Fail(reason) => return Err(reason),
            }
        } else if let Some(due) = self.schedule.get(self.next_action)
            && recorded >= due.due
        {
            self.current_action = Some(RunningAction {
                run: ActionRun::new(due.action),
                started_at_ms: u64::try_from(recorded.as_millis()).unwrap_or(u64::MAX),
                started: obs.now,
            });
            self.next_action += 1;
        }
        Ok(())
    }

    /// Запись отработала нужное время и все действия выполнены.
    fn hold_is_over(&self, now: Instant) -> bool {
        self.current_action.is_none()
            && self.next_action >= self.schedule.len()
            && self.recorded_for(now) >= self.settings.duration
    }

    fn take_snapshot(&self, obs: &TickObs, measure: &MeasureObs) -> StopSnapshot {
        let window_ms = self.window_started_at.map_or(0, |started| {
            u64::try_from(obs.now.saturating_duration_since(started).as_millis()).unwrap_or(u64::MAX)
        });
        StopSnapshot {
            timing: measure.timing,
            suppression: measure.gpu_work_suppression,
            late_latch: measure.late_latch,
            recorded_ms: u64::try_from(self.recorded_for(obs.now).as_millis()).unwrap_or(u64::MAX),
            window_ms,
            session_fps: obs.engine.measured_fps,
            stream_fps: obs.stream_fps,
        }
    }

    fn poll_stage(&mut self, obs: &TickObs, measure: &MeasureObs, cmds: &mut Cmds) -> Poll {
        let now = obs.now;
        match self.stage {
            Stage::WaitArmed => {
                let (ui, probe) = match (need_ui(obs), need_probe(obs)) {
                    (Ok(ui), Ok(probe)) => (ui, probe),
                    (Err(reason), _) | (_, Err(reason)) => return Poll::Fail(reason),
                };
                let mismatch = match armed_spec_verdict(probe, ui, obs.stream_fps) {
                    Ok(()) if obs.shows_live => None,
                    Ok(()) => Some("видоискатель не показывает живую картинку".to_owned()),
                    Err(mismatch) => Some(mismatch),
                };
                match mismatch {
                    None => {
                        self.armed_at = Some(now);
                        self.stage = if self.settings.pre_record.is_zero() {
                            Stage::EarlyMask
                        } else {
                            Stage::PreRecordWait
                        };
                    }
                    Some(mismatch) => {
                        let since = *self.armed_since.get_or_insert(now);
                        if now.saturating_duration_since(since) > ARMED_TIMEOUT {
                            return Poll::Fail(format!("путь не взведён под план за {ARMED_TIMEOUT:?}: {mismatch}"));
                        }
                    }
                }
            }
            Stage::PreRecordWait => {
                // Ожидание по часам сценария, без блокировки потока: шаг просто не двигает стадию до срока.
                let armed_at = *self.armed_at.get_or_insert(now);
                if now.saturating_duration_since(armed_at) >= self.settings.pre_record {
                    self.stage = Stage::EarlyMask;
                }
            }
            Stage::EarlyMask => {
                if self.settings.early_mask == GpuWorkSuppression::NONE {
                    self.stage = Stage::StartWindow;
                } else {
                    self.request_mask(self.settings.early_mask, cmds, now);
                    self.stage = Stage::WaitEarlyMask;
                }
            }
            Stage::WaitEarlyMask => match self.check_mask(measure, self.settings.early_mask, now) {
                MaskCheck::Pending => {}
                MaskCheck::Applied => self.stage = Stage::StartWindow,
                MaskCheck::NotApplied => match self.mask_not_applied(self.settings.early_mask, measure) {
                    Ok(()) => self.stage = Stage::StartWindow,
                    Err(reason) => return Poll::Fail(reason),
                },
            },
            Stage::StartWindow => {
                self.request_window(measure, cmds);
                self.stage = Stage::WaitWindow;
            }
            Stage::WaitWindow => {
                if measure.timing.window.number > self.window_number_before {
                    self.window_started_at = Some(now);
                    self.stage = self.after_window;
                }
            }
            Stage::Press => match self.run.press_when_armed(obs, cmds, self.settings.max_fps) {
                Ok(true) => {
                    // Счётчики «до» берутся в тик нажатия: накопленное раньше в потери этой записи не попадёт.
                    self.integrity_before = Some(measure.integrity.clone());
                    self.stabilizer
                        .note_record_pressed(StabilizerSnapshot::at(measure.stabilizer, obs.boottime_ns));
                    self.denoiser
                        .note_record_pressed(DenoiserSnapshot::at(measure.denoiser, obs.boottime_ns));
                    self.three_a
                        .note_record_pressed(ThreeASnapshot::at(measure.three_a, obs.boottime_ns));
                    self.stage = Stage::WaitStart;
                }
                Ok(false) => {}
                Err(reason) => return Poll::Fail(reason),
            },
            Stage::WaitStart => match self.run.recording_started(obs) {
                Ok(true) => {
                    self.stage = if self.settings.screen_presentation_inside_recording {
                        Stage::LateMask
                    } else {
                        Stage::Hold
                    };
                }
                Ok(false) => {}
                Err(reason) => return Poll::Fail(reason),
            },
            Stage::LateMask => {
                self.request_mask(self.settings.full_mask, cmds, now);
                self.stage = Stage::WaitLateMask;
            }
            Stage::WaitLateMask => match self.check_mask(measure, self.settings.full_mask, now) {
                MaskCheck::Pending => {}
                MaskCheck::Applied => {
                    // Окно замера начинается заново: в него не должны попасть секунды записи с живым показом.
                    self.after_window = Stage::Hold;
                    self.stage = Stage::StartWindow;
                }
                MaskCheck::NotApplied => match self.mask_not_applied(self.settings.full_mask, measure) {
                    Ok(()) => self.stage = Stage::Hold,
                    Err(reason) => return Poll::Fail(reason),
                },
            },
            Stage::Hold => {
                // Пауза действия `pause_resume` — не обрыв: различаем по состоянию рекордера, а не по «пишет ли».
                let pause_expected = self
                    .current_action
                    .as_ref()
                    .is_some_and(|current| current.run.pause_is_expected());
                if let Some(problem) = recorder_problem(obs, pause_expected) {
                    return Poll::Fail(format!("{problem} до остановки"));
                }
                if let Err(reason) = self.drive_actions(obs, cmds) {
                    return Poll::Fail(reason);
                }
                if self.hold_is_over(now) {
                    self.snapshot = Some(self.take_snapshot(obs, measure));
                    self.stabilizer
                        .note_stop_due(StabilizerSnapshot::at(measure.stabilizer, obs.boottime_ns));
                    self.denoiser
                        .note_stop_due(DenoiserSnapshot::at(measure.denoiser, obs.boottime_ns));
                    self.three_a
                        .note_stop_due(ThreeASnapshot::at(measure.three_a, obs.boottime_ns));
                    self.stage = if self.settings.screen_presentation_inside_recording {
                        Stage::LiftMask
                    } else {
                        Stage::Stop
                    };
                }
            }
            Stage::LiftMask => {
                self.request_mask(self.settings.early_mask, cmds, now);
                self.stage = Stage::WaitMaskLifted;
            }
            Stage::WaitMaskLifted => match self.check_mask(measure, self.settings.early_mask, now) {
                MaskCheck::Pending => {}
                MaskCheck::Applied => self.stage = Stage::Stop,
                MaskCheck::NotApplied => {
                    return Poll::Fail(format!(
                        "показ экрана не вернулся за {MASK_CONFIRM_TIMEOUT:?}: экран не примет нажатие стопа"
                    ));
                }
            },
            Stage::Stop => {
                self.run.press_stop(obs, cmds);
                self.stage = Stage::WaitSaved;
            }
            Stage::WaitSaved => {
                if let Some(clip) = self.run.saved_clip(obs) {
                    return self.finish(clip, obs, measure);
                }
            }
        }
        Poll::Wait
    }

    /// Файл сохранён: итог — в слот, шаг пройден.
    fn finish(&mut self, clip: ClipRecord, obs: &TickObs, measure: &MeasureObs) -> Poll {
        let stabilizer_window = self
            .stabilizer
            .finish(StabilizerSnapshot::at(measure.stabilizer, obs.boottime_ns));
        let denoiser_window = self
            .denoiser
            .finish(DenoiserSnapshot::at(measure.denoiser, obs.boottime_ns));
        let three_a_window = self
            .three_a
            .finish(ThreeASnapshot::at(measure.three_a, obs.boottime_ns));
        let (Some(snapshot), Some(integrity_before), Some(stabilizer), Some(denoiser), Some(three_a)) = (
            self.snapshot.take(),
            self.integrity_before.take(),
            stabilizer_window,
            denoiser_window,
            three_a_window,
        ) else {
            return Poll::Fail("внутренняя ошибка: нет снимка записи или счётчиков «до»".to_owned());
        };
        let detail = format!(
            "запись {} мс по часам, файл {}, окно {} мс, действий {}",
            snapshot.recorded_ms,
            clip.uri,
            snapshot.window_ms,
            self.finished_actions.len()
        );
        self.slot.store(RecordingMeasurement {
            integrity_before,
            integrity_after: measure.integrity.clone(),
            stabilizer,
            denoiser,
            three_a,
            timing_at_stop: snapshot.timing,
            gpu_work_suppression_at_stop: snapshot.suppression,
            suppression_confirmed: self.suppression_confirmed,
            late_latch: snapshot.late_latch,
            recorded_ms: snapshot.recorded_ms,
            window_ms: snapshot.window_ms,
            session_fps: snapshot.session_fps,
            stream_fps: snapshot.stream_fps,
            actions: std::mem::take(&mut self.finished_actions),
            warnings: std::mem::take(&mut self.warnings),
        });
        self.clip = Some(clip);
        Poll::Done(detail)
    }
}

impl SmokeStep for BudgetRecord {
    fn name(&self) -> &'static str {
        STEP_NAME
    }

    fn stage(&self) -> String {
        match (&self.current_action, self.stage) {
            (Some(action), Stage::Hold) => format!("Hold: {}", action.run.stage_name()),
            (None, stage) => format!("{stage:?}"),
            (Some(_), stage) => format!("{stage:?}"),
        }
    }

    /// Стадия «держим запись» законно длится всю запись; остальные стадии — обычные 20 секунд.
    fn stage_timeout(&self) -> Duration {
        match (self.stage, &self.current_action) {
            (Stage::Hold, None) => self.settings.duration + STAGE_TIMEOUT,
            (Stage::PreRecordWait, _) => self.settings.pre_record + STAGE_TIMEOUT,
            _ => STAGE_TIMEOUT,
        }
    }

    fn clips(&self) -> Vec<ClipRecord> {
        self.clip.iter().cloned().collect()
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        let Some(measure) = obs.measure.as_ref() else {
            // Рендер ещё не отдал статус видоискателя (камеру перенастраивают): ждём, таймаут стадии назовёт стадию.
            return Poll::Wait;
        };
        self.poll_stage(obs, measure, cmds)
    }
}

#[cfg(test)]
#[path = "video_budget_record_tests.rs"]
mod tests;
