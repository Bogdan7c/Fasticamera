//! Сценарий adb `raw-series` (только сборка REC): снять серию RAW по плану из экстры `raw_series_plan`.
//!
//! Шаги (всё по тикам маршрутизатора, ничего не блокируется):
//! 1. заявить камеру сценарию и переключиться на `camera_id` (общий запуск [`ViewfinderSession`]: закрыть → открыть
//!    → режим → поток → первый показанный кадр);
//! 2. ручная экспозиция (если `manual`): проверка пределов камеры, команда движку, ожидание применения по
//!    результатам кадров; предел устройства — отказ с цифрами;
//! 3. пауза `settle_ms`;
//! 4. серия: ТОТ ЖЕ рабочий и тот же рекордер, что у затвора ([`SeriesRun`]), происхождение `Scenario`;
//! 5. ожидание конца серии и результат: id, каталог, исход, записано/пропущено, потери камеры, длительность и к/с
//!    по меткам сенсора.
//!
//! Любой провал на ходу отменяет идущую серию (рекордер закроет её исходом «отменена») и возвращает автоматику.

use std::time::{Duration, Instant};

use camera_contract::control::ManualControl;
use camera_contract::ids::{CameraId, CameraTarget};
use serde::Serialize;
use serde_json::json;

use super::begin_worker::SeriesEnd;
use super::plan::RawSeriesPlan;
use super::plate::describe_refusal;
use super::registry;
use super::scenario_exposure::{check_within_device_limits, exposure_applied, manual_control_of};
use super::scenario_report::{SeriesReport, read_timing, series_report, violations_of};
use super::series_run::{RunPoll, SeriesRun, describe_submit_refusal};
use super::session::RecAccess;
use crate::camera_scenario_config::ResolvedStep;
use crate::camera_service::RunningCamera;
use crate::scenario::camera::viewfinder_session::{SessionStage, SessionTick, SessionTiming, ViewfinderSession};
use crate::scenario::observing::{
    ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed, judged, stage_fields,
};
use crate::viewfinder_scenario_config::ViewfinderScenarioConfig;

/// Фаза прогона.
enum Phase {
    /// Камера открывается и показывает кадры.
    Starting,
    /// Ждём, пока результаты кадров покажут заказанную экспозицию.
    ApplyingExposure { deadline: Instant },
    /// Пауза перед серией.
    Settling { until: Instant },
    /// Серия идёт (или ждёт первого кадра).
    Recording { run: SeriesRun, deadline: Instant },
}

/// Что сценарий сообщает в итоге (кроме отчёта о серии).
#[derive(Debug, Serialize)]
struct RunReport {
    camera_id: &'static str,
    manual: Option<serde_json::Value>,
    /// Применённая экспозиция по последнему результату кадра.
    applied_exposure: Option<serde_json::Value>,
    /// Отказ начать серию словами.
    refusal: Option<String>,
    series: Option<SeriesReport>,
}

struct Run {
    plan: RawSeriesPlan,
    access: RecAccess,
    session: ViewfinderSession,
    phase: Phase,
    applied_exposure: Option<serde_json::Value>,
}

/// Чем кончился тик прогона.
enum Advance {
    Continue,
    Done(crate::scenario::ScenarioOutcome),
}

/// Сценарий `raw-series`.
pub struct RawSeriesScenario {
    access: Option<RecAccess>,
    run: Option<Run>,
}

impl RawSeriesScenario {
    /// Для реестра сценариев: вход рекордера берётся из процессного реестра на старте.
    pub fn new() -> Self {
        Self {
            access: registry::installed(),
            run: None,
        }
    }

    /// Для тестов и сборок без реестра: вход рекордера задан явно.
    pub fn with_access(access: RecAccess) -> Self {
        Self {
            access: Some(access),
            run: None,
        }
    }
}

impl Default for RawSeriesScenario {
    fn default() -> Self {
        Self::new()
    }
}

/// Шаг запуска: камера плана и режим продуктового видоискателя.
fn step_for(plan: &RawSeriesPlan, viewfinder: &ViewfinderScenarioConfig) -> Result<ResolvedStep, String> {
    let mut step = viewfinder
        .product_step()
        .map_err(|error| format!("camera.scenarios.viewfinder: {error}"))?;
    let camera = CameraId::new(plan.camera_id.id()).map_err(|error| format!("camera_id: {error}"))?;
    step.target = CameraTarget::Camera(camera);
    Ok(step)
}

impl Run {
    fn emit(context: &mut ScenarioContext<'_>, stages: Vec<SessionStage>) {
        for stage in stages {
            context.emit_stage(stage.stage, stage.fields);
        }
    }

    /// Один тик. Любой провал отменяет серию и возвращает автоматику.
    fn advance(&mut self, context: &mut ScenarioContext<'_>, running: &RunningCamera) -> Advance {
        let tick = self.session.tick(context, running);
        Self::emit(context, self.session.take_stages());
        match tick {
            SessionTick::Preparing => Advance::Continue,
            SessionTick::Failed(failure) => self.abort(running, format!("камера: {}", failure.describe())),
            SessionTick::BecameLive(_) | SessionTick::Live(_) => self.advance_live(context, running),
        }
    }

    fn advance_live(&mut self, context: &mut ScenarioContext<'_>, running: &RunningCamera) -> Advance {
        let now = context.now;
        let tuning = self.access.tuning;
        match &self.phase {
            Phase::Starting => match self.begin_exposure(context, running) {
                Ok(()) => Advance::Continue,
                Err(reason) => self.abort(running, reason),
            },
            Phase::ApplyingExposure { deadline } => {
                let deadline = *deadline;
                let result = running.handle().status().three_a.last_result;
                let applied = self.plan.manual.is_some_and(|manual| {
                    exposure_applied(
                        manual,
                        result.and_then(|last| last.exposure_time),
                        result.and_then(|last| last.sensitivity_iso),
                        tuning.apply_tolerance_fraction,
                    )
                });
                if applied {
                    self.applied_exposure = result.map(|last| {
                        json!({"exposure_ns": last.exposure_time.map(|time| time.as_nanos() as u64), "iso": last.sensitivity_iso})
                    });
                    context.emit_stage(
                        "exposure_applied",
                        stage_fields([("applied", self.applied_exposure.clone().into())]),
                    );
                    self.phase = self.settling_phase(now);
                    Advance::Continue
                } else if now >= deadline {
                    let seen =
                        result.map(|last| (last.exposure_time.map(|time| time.as_nanos()), last.sensitivity_iso));
                    self.abort(
                        running,
                        format!(
                            "экспозиция не применилась за {} мс: заказано {:?}, последний результат кадра (нс, ISO) {seen:?}",
                            tuning.apply_timeout_ms, self.plan.manual
                        ),
                    )
                } else {
                    Advance::Continue
                }
            }
            Phase::Settling { until } => {
                if now < *until {
                    return Advance::Continue;
                }
                match self.start_series(context) {
                    Ok(()) => Advance::Continue,
                    Err(reason) => self.abort(running, reason),
                }
            }
            Phase::Recording { run, deadline } => {
                let deadline = *deadline;
                match run.poll() {
                    RunPoll::Pending { .. } if now >= deadline => self.abort(
                        running,
                        format!("серия не закончилась за {} мс", tuning.max_series_wait_ms),
                    ),
                    RunPoll::Pending { .. } => Advance::Continue,
                    RunPoll::Refused(outcome) => {
                        let reason = describe_refusal(&outcome);
                        self.finish(running, None, Some(reason))
                    }
                    RunPoll::Ended { end, .. } => self.finish(running, Some(end), None),
                }
            }
        }
    }

    fn settling_phase(&self, now: Instant) -> Phase {
        Phase::Settling {
            until: now + Duration::from_millis(self.plan.settle_ms),
        }
    }

    /// Ручная экспозиция (или сразу пауза, если автоэкспозиция).
    fn begin_exposure(&mut self, context: &mut ScenarioContext<'_>, running: &RunningCamera) -> Result<(), String> {
        let now = context.now;
        let Some(manual) = self.plan.manual else {
            self.phase = self.settling_phase(now);
            return Ok(());
        };
        let status = running.handle().status();
        let ranges = status
            .configured
            .as_ref()
            .and_then(|configured| status.catalog.camera(&configured.stream.camera))
            .map(|camera| camera.capabilities.manual_sensor)
            .ok_or_else(|| "каталог камеры не знает пределов ручного сенсора".to_owned())?;
        check_within_device_limits(manual, ranges)?;
        let control: ManualControl = manual_control_of(manual)?;
        running
            .handle()
            .apply_controls(control)
            .map_err(|rejected| format!("apply_controls не принят движком: {rejected}"))?;
        self.phase = Phase::ApplyingExposure {
            deadline: now + Duration::from_millis(self.access.tuning.apply_timeout_ms),
        };
        Ok(())
    }

    fn start_series(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), String> {
        let run = SeriesRun::submit(
            &self.access.worker,
            self.access.refusals.clone(),
            self.plan.series_target(),
            self.plan.region_plan(),
        )
        .map_err(|refusal| describe_submit_refusal(refusal).to_owned())?;
        context.emit_stage(
            "series_requested",
            stage_fields([("camera", self.plan.camera_id.id().into())]),
        );
        self.phase = Phase::Recording {
            run,
            deadline: context.now + Duration::from_millis(self.access.tuning.max_series_wait_ms),
        };
        Ok(())
    }

    /// Возврат автоматики; отказ очереди — причина в итоге, а не тишина.
    fn restore_automatic(&self, running: &RunningCamera) -> Option<String> {
        self.plan.manual?;
        running
            .handle()
            .apply_controls(ManualControl::AUTOMATIC)
            .err()
            .map(|rejected| format!("возврат автоэкспозиции не принят: {rejected}"))
    }

    /// Провал на ходу: идущую серию отменяем, автоматику возвращаем.
    fn abort(&mut self, running: &RunningCamera, reason: String) -> Advance {
        self.cancel_series();
        let restore = self.restore_automatic(running);
        let reason = restore.map_or(reason.clone(), |note| format!("{reason}; {note}"));
        Advance::Done(failed(reason))
    }

    /// Отменяет заявку сценария, если она уже подана. Идёт через рабочего, а не прямо в рекордер:
    /// `recorder.cancel()` — пустая операция, пока заявка не дошла до `begin` (рекордер ещё `Idle`), и серия
    /// стартовала бы уже ПОСЛЕ провала сценария. Рабочий и отменяет идущую серию, и не даёт начаться стоящей.
    fn cancel_series(&self) {
        if matches!(self.phase, Phase::Recording { .. }) {
            self.access.worker.cancel_in_flight();
        }
    }

    /// Серия закончилась (или не началась): отчёт и вердикт.
    fn finish(&mut self, running: &RunningCamera, end: Option<SeriesEnd>, refusal: Option<String>) -> Advance {
        let restore = self.restore_automatic(running);
        let series = match &end {
            Some(SeriesEnd::Closed(last)) => {
                let timing = read_timing(&last.directory);
                Some(series_report(last, timing))
            }
            Some(SeriesEnd::ResultMissing { .. }) | None => None,
        };
        let mut violations = series.as_ref().map(violations_of).unwrap_or_default();
        if let Some(reason) = &refusal {
            violations.push(format!("серия не началась: {reason}"));
        }
        if matches!(end, Some(SeriesEnd::ResultMissing { .. })) {
            violations.push("рекордер не отдал итог серии".to_owned());
        }
        if let Some(note) = restore {
            violations.push(note);
        }
        let report = RunReport {
            camera_id: self.plan.camera_id.id(),
            manual: self
                .plan
                .manual
                .map(|manual| json!({"iso": manual.iso, "exposure_ns": manual.exposure_ns})),
            applied_exposure: self.applied_exposure.clone(),
            refusal,
            series,
        };
        Advance::Done(judged(report, violations))
    }
}

impl ObservingScenario for RawSeriesScenario {
    fn name(&self) -> &'static str {
        super::series_run::SCENARIO_NAME
    }

    fn start(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(access) = self.access.clone() else {
            return ScenarioStep::Finished(failed("запись серий не поднялась в этом процессе (нет рекордера)"));
        };
        let Some(plan) = context.camera.scenarios().raw_series.clone() else {
            return ScenarioStep::Finished(failed("нет плана: передайте экстру raw_series_plan (JSON)"));
        };
        let running = match context.camera.running() {
            Ok(running) => running,
            Err(unavailable) => return ScenarioStep::Finished(failed(unavailable.to_string())),
        };
        let viewfinder = context.camera.scenarios().viewfinder.clone();
        let step = match step_for(&plan, &viewfinder) {
            Ok(step) => step,
            Err(reason) => return ScenarioStep::Finished(failed(reason)),
        };
        let session = match ViewfinderSession::start(context, running, &step, SessionTiming::of(&viewfinder)) {
            Ok(session) => session,
            Err(failure) => return ScenarioStep::Finished(failed(failure.describe())),
        };
        context.emit_stage("started", stage_fields([("camera", plan.camera_id.id().into())]));
        self.run = Some(Run {
            plan,
            access,
            session,
            phase: Phase::Starting,
            applied_exposure: None,
        });
        ScenarioStep::Continue
    }

    fn on_event(&mut self, _event: ObservedEvent, _context: &mut ScenarioContext<'_>) -> ScenarioStep {
        ScenarioStep::Continue
    }

    fn on_tick(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let (Ok(running), Some(run)) = (context.camera.running(), self.run.as_mut()) else {
            return ScenarioStep::Continue;
        };
        match run.advance(context, running) {
            Advance::Continue => ScenarioStep::Continue,
            Advance::Done(outcome) => {
                self.run = None;
                ScenarioStep::Finished(outcome)
            }
        }
    }
}

impl Drop for RawSeriesScenario {
    fn drop(&mut self) {
        // Сценарий уничтожен посреди серии (маршрутизатор остановили): серия не должна остаться без хозяина.
        if let Some(run) = &self.run {
            run.cancel_series();
        }
    }
}
