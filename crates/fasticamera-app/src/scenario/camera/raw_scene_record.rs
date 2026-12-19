//! Шаг «запись сцены» сценария `video-budget`: ОДНА RAW-сцена заданной длины тем же нажатием `Record`, что и видео.
//!
//! Порядок (каждая стадия доказывается наблюдением, а не доставкой команды):
//! 1. `WaitArmed` — путь взведён под формат плана, видоискатель живой (то же условие, что у видео);
//! 2. `PreRecordWait` — пауза `pre_record_ms` (если задана);
//! 3. `Press` — нажатие `Record`;
//! 4. `WaitStart` — сцена началась: рекордер принял команду, затвор и рекордер показывают запись. Отказ, сбой или
//!    автоматический конец при старте (`RawSceneEnded { StartFailed }` приходит БЕЗ ответа на команду) — провал;
//! 5. `Hold` — держим запись заданное время по часам телефона, внутри идут действия плана (пауза, зум, переворот);
//! 6. `Stop` — нажатие стопа; `WaitEnded` — затвор и рекордер в покое и в каталоге сцен появилась НОВАЯ папка.
//!
//! Отличия от видео, и каждое — следствие устройства сцены, а не упрощение:
//! * нет кодера и файла: «запись идёт» выводится из затвора и фазы рекордера, а не из `encoder_attached`; конец —
//!   из покоя затвора и появления папки сцены, а не нового ролика;
//! * паузы в сцене нет (FR92): план с `pause_resume` отвергается до шагов, а пауза рекордера посреди записи — провал
//!   шага («пауза, которую сценарий не просил»);
//! * сцена может кончиться САМА посреди записи (предел объёма, место на накопителе): это законный исход, а не
//!   обрыв. Шаг переходит к ожиданию конца и записывает, что стоп нажимал рекордер, а не сценарий; приговор о том,
//!   «по плану» ли это, выносит вердикт по причине из манифеста сцены.
//!
//! Шаг не читает саму сцену: папка называется, чтение и числа — дело `raw_scene` после конца прогона. Итог шага
//! (сколько держали, кто остановил, действия, найденная папка) кладётся в [`SceneRunSlot`] один раз, в том числе при
//! провале шага: по частичным фактам видно, докуда дошли.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use camera_screen::ScreenAction;
use serde::Serialize;

use super::raw_scene_plan::SceneRunPlan;
use super::raw_scene_watch::{NewScene, NewScenes, SceneDirectoryWatch};
use super::video_budget_actions::{ActionPoll, ActionRun, ScheduledAction, schedule_of};
use super::video_budget_measurement::ActionRecord;
use super::video_budget_record::ARMED_TIMEOUT;
use super::video_ui_smoke_obs::TickObs;
use super::video_ui_smoke_steps::{Cmds, Poll, STAGE_TIMEOUT, SmokeStep, armed_spec_verdict, need_probe, need_ui};
use crate::camera_screen_recorder_phase::VideoRecorderPhase;
use crate::camera_screen_source::ShutterActivity;

/// Имя шага.
pub const STEP_NAME: &str = "raw_scene_record";
/// Сколько ждём конца сцены и появления её папки после стопа (закрытие пишет манифест и сводки датчиков).
pub const END_TIMEOUT: Duration = Duration::from_secs(60);

/// Кто остановил сцену.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopOrigin {
    /// Сценарий нажал стоп, продержав запись нужное время.
    PressedByScenario,
    /// Сцену кончила служба сцены сама, раньше нажатия стопа (предел объёма, место, фон, перегрев, потеря кадра):
    /// причина — в манифесте сцены.
    EndedByRecorder,
}

/// Что шаг выяснил про прогон; сцену читает оркестратор.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneRunFacts {
    /// Сколько запись шла по часам телефона до стопа (или до конца, который наступил сам), мс. `0` — не начиналась.
    pub recorded_ms: u64,
    /// Кто остановил; `None` — запись не дошла до остановки (шаг провален раньше).
    pub stop: Option<StopOrigin>,
    /// Выполненные действия плана.
    pub actions: Vec<ActionRecord>,
    /// Замечания, которые не проваливают шаг.
    pub warnings: Vec<String>,
    /// Новая папка сцены; `None` — не нашли (или нашли несколько: тогда причина — в провале шага).
    pub new_scene: Option<NewScene>,
}

/// Общий слот между шагом и сценарием (очередь хранит шаги как `Box<dyn SmokeStep>`, достать из них нельзя).
#[derive(Debug, Clone, Default)]
pub struct SceneRunSlot {
    cell: Arc<Mutex<Option<SceneRunFacts>>>,
}

impl SceneRunSlot {
    /// Кладёт итог (повторная запись затирает прежний).
    pub fn store(&self, facts: SceneRunFacts) {
        *self.cell.lock().unwrap_or_else(PoisonError::into_inner) = Some(facts);
    }

    /// Забирает итог (после этого слот пуст).
    pub fn take(&self) -> Option<SceneRunFacts> {
        self.cell.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    WaitArmed,
    PreRecordWait,
    Press,
    WaitStart,
    Hold,
    Stop,
    WaitEnded,
}

/// Счётчики на нажатии `Record`: от них считаются приращения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StartBaseline {
    accepted: u64,
    refused: u64,
    failed: u64,
    automatic_stops: u64,
}

impl StartBaseline {
    fn of(obs: &TickObs) -> Self {
        let video = &obs.screen.video;
        Self {
            accepted: video.accepted,
            refused: video.refused,
            failed: video.failed,
            automatic_stops: video.automatic_stops,
        }
    }
}

/// Действие, которое идёт сейчас, и когда оно началось.
struct RunningAction {
    run: ActionRun,
    started_at_ms: u64,
    started: Instant,
}

/// Шаг записи сцены.
pub struct SceneRecord {
    plan: SceneRunPlan,
    watch: SceneDirectoryWatch,
    slot: SceneRunSlot,
    stage: Stage,
    armed_since: Option<Instant>,
    armed_at: Option<Instant>,
    baseline: Option<StartBaseline>,
    /// Когда запись началась (по наблюдению), от него идёт «держим».
    started_at: Option<Instant>,
    /// Когда впервые увидели «затвор и рекордер в покое» после стопа: от него идёт ожидание папки.
    ended_seen_at: Option<Instant>,
    /// Когда начали ждать конца (нажали стоп или заметили, что сцена кончилась сама).
    waiting_end_since: Option<Instant>,
    stop: Option<StopOrigin>,
    recorded_ms: u64,
    schedule: Vec<ScheduledAction>,
    next_action: usize,
    current_action: Option<RunningAction>,
    finished_actions: Vec<ActionRecord>,
    warnings: Vec<String>,
    new_scene: Option<NewScene>,
}

impl SceneRecord {
    pub fn new(plan: SceneRunPlan, watch: SceneDirectoryWatch, slot: SceneRunSlot) -> Self {
        let schedule = schedule_of(&plan.actions, plan.duration);
        Self {
            plan,
            watch,
            slot,
            stage: Stage::WaitArmed,
            armed_since: None,
            armed_at: None,
            baseline: None,
            started_at: None,
            ended_seen_at: None,
            waiting_end_since: None,
            stop: None,
            recorded_ms: 0,
            schedule,
            next_action: 0,
            current_action: None,
            finished_actions: Vec::new(),
            warnings: Vec::new(),
            new_scene: None,
        }
    }

    /// Сколько записано по часам телефона.
    fn recorded_for(&self, now: Instant) -> Duration {
        self.started_at
            .map_or(Duration::ZERO, |started| now.saturating_duration_since(started))
    }

    /// Кладёт то, что известно, в слот (на любом исходе шага).
    fn store_facts(&self) {
        self.slot.store(SceneRunFacts {
            recorded_ms: self.recorded_ms,
            stop: self.stop,
            actions: self.finished_actions.clone(),
            warnings: self.warnings.clone(),
            new_scene: self.new_scene.clone(),
        });
    }

    /// Провал шага: факты уходят в слот, причина — наружу.
    fn fail(&self, reason: String) -> Poll {
        self.store_facts();
        Poll::Fail(reason)
    }

    fn wait_armed(&mut self, obs: &TickObs) -> Poll {
        let (ui, probe) = match (need_ui(obs), need_probe(obs)) {
            (Ok(ui), Ok(probe)) => (ui, probe),
            (Err(reason), _) | (_, Err(reason)) => return self.fail(reason),
        };
        let mismatch = match armed_spec_verdict(probe, ui, obs.stream_fps) {
            Ok(()) if obs.shows_live => None,
            Ok(()) => Some("видоискатель не показывает живую картинку".to_owned()),
            Err(mismatch) => Some(mismatch),
        };
        match mismatch {
            None => {
                self.armed_at = Some(obs.now);
                self.stage = if self.plan.pre_record.is_zero() {
                    Stage::Press
                } else {
                    Stage::PreRecordWait
                };
            }
            Some(mismatch) => {
                let since = *self.armed_since.get_or_insert(obs.now);
                if obs.now.saturating_duration_since(since) > ARMED_TIMEOUT {
                    return self.fail(format!("путь не взведён под план за {ARMED_TIMEOUT:?}: {mismatch}"));
                }
            }
        }
        Poll::Wait
    }

    fn pre_record_wait(&mut self, obs: &TickObs) -> Poll {
        let armed_at = *self.armed_at.get_or_insert(obs.now);
        if obs.now.saturating_duration_since(armed_at) >= self.plan.pre_record {
            self.stage = Stage::Press;
        }
        Poll::Wait
    }

    fn press(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        self.baseline = Some(StartBaseline::of(obs));
        cmds.actions.push(ScreenAction::ShutterTapped { at: obs.ts });
        self.stage = Stage::WaitStart;
        Poll::Wait
    }

    fn wait_start(&mut self, obs: &TickObs) -> Poll {
        let Some(baseline) = self.baseline else {
            return self.fail("запись сцены не начиналась: нет базовых счётчиков".to_owned());
        };
        let video = &obs.screen.video;
        if video.refused > baseline.refused || video.failed > baseline.failed {
            return self.fail(format!(
                "рекордер не принял старт сцены: отказов +{}, сбоев +{} (причина — в logcat, тег fasticamera::video_control)",
                video.refused - baseline.refused,
                video.failed - baseline.failed
            ));
        }
        let state = &obs.screen.state;
        let running = state.shutter_activity == ShutterActivity::Recording
            && state.video_recorder_recording
            && state.video_recorder_phase == VideoRecorderPhase::Recording;
        if running {
            if video.accepted <= baseline.accepted {
                return self
                    .fail("сцена идёт, но рекордер не подтвердил команду старта (accepted не вырос)".to_owned());
            }
            self.started_at = Some(obs.now);
            self.stage = Stage::Hold;
        } else if video.automatic_stops > baseline.automatic_stops {
            // Отказ старта сцены приходит одним событием `RawSceneEnded { StartFailed }` без ответа на команду:
            // по счётчикам видно только автоматический конец без записи.
            return self.fail(
                "сцена не началась: служба сцены закончила её автоматически при старте (RawSceneEnded StartFailed; \
                 причина — в logcat, тег fasticamera::video_control)"
                    .to_owned(),
            );
        }
        Poll::Wait
    }

    /// Рекордер на этом тике не пишет и не на паузе: сцену кончили без нас.
    fn recorder_ended_the_scene(obs: &TickObs) -> bool {
        matches!(
            obs.screen.state.video_recorder_phase,
            VideoRecorderPhase::Idle | VideoRecorderPhase::Stopping | VideoRecorderPhase::Failed
        )
    }

    fn hold(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        if Self::recorder_ended_the_scene(obs) {
            // Законный исход: предел объёма, место, фон. Что именно — скажет манифест сцены.
            self.recorded_ms = millis(self.recorded_for(obs.now));
            self.stop = Some(StopOrigin::EndedByRecorder);
            if let Some(action) = self.current_action.take() {
                self.warnings.push(format!(
                    "действие {:?} прервано концом сцены на {} мс записи",
                    action.run.action(),
                    self.recorded_ms
                ));
            }
            self.waiting_end_since = Some(obs.now);
            self.stage = Stage::WaitEnded;
            return Poll::Wait;
        }
        let pause_expected = self
            .current_action
            .as_ref()
            .is_some_and(|current| current.run.pause_is_expected());
        if obs.screen.state.video_recorder_phase == VideoRecorderPhase::Paused && !pause_expected {
            return self.fail("рекордер на паузе, которую сценарий не просил, до остановки".to_owned());
        }
        if let Err(reason) = self.drive_actions(obs, cmds) {
            return self.fail(reason);
        }
        if self.hold_is_over(obs.now) {
            self.recorded_ms = millis(self.recorded_for(obs.now));
            self.stage = Stage::Stop;
        }
        Poll::Wait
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
                        took_ms: millis(took),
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
                run: ActionRun::for_scene(due.action, self.plan.action_rules),
                started_at_ms: millis(recorded),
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
            && self.recorded_for(now) >= self.plan.duration
    }

    fn stop(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        cmds.actions.push(ScreenAction::ShutterTapped { at: obs.ts });
        self.stop = Some(StopOrigin::PressedByScenario);
        self.waiting_end_since = Some(obs.now);
        self.stage = Stage::WaitEnded;
        Poll::Wait
    }

    fn wait_ended(&mut self, obs: &TickObs) -> Poll {
        let state = &obs.screen.state;
        let at_rest =
            state.shutter_activity == ShutterActivity::Idle && state.video_recorder_phase == VideoRecorderPhase::Idle;
        let waiting_since = *self.waiting_end_since.get_or_insert(obs.now);
        if !at_rest {
            if obs.now.saturating_duration_since(waiting_since) > END_TIMEOUT {
                return self.fail(format!(
                    "сцена не закончилась за {END_TIMEOUT:?}: затвор {:?}, рекордер {:?}",
                    state.shutter_activity, state.video_recorder_phase
                ));
            }
            return Poll::Wait;
        }
        let ended_seen_at = *self.ended_seen_at.get_or_insert(obs.now);
        match self.watch.new_scenes() {
            Err(error) => self.fail(error.to_string()),
            Ok(NewScenes::One(scene)) => {
                let detail = format!(
                    "сцена {} закончилась ({:?}), записано {} мс, действий {}",
                    scene.name,
                    self.stop,
                    self.recorded_ms,
                    self.finished_actions.len()
                );
                self.new_scene = Some(scene);
                self.store_facts();
                Poll::Done(detail)
            }
            Ok(NewScenes::Several(names)) => self.fail(format!(
                "за прогон в каталоге сцен появилось {} новых папок ({}): какая из них снята этим прогоном — неизвестно, \
                 ни одна не названа",
                names.len(),
                names.join(", ")
            )),
            Ok(NewScenes::None) => {
                if obs.now.saturating_duration_since(ended_seen_at) > END_TIMEOUT {
                    return self.fail(format!(
                        "запись закончилась, но новой папки сцены в каталоге нет за {END_TIMEOUT:?}"
                    ));
                }
                Poll::Wait
            }
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl SmokeStep for SceneRecord {
    fn name(&self) -> &'static str {
        STEP_NAME
    }

    fn stage(&self) -> String {
        match (&self.current_action, self.stage) {
            (Some(action), Stage::Hold) => format!("Hold: {}", action.run.stage_name()),
            (_, stage) => format!("{stage:?}"),
        }
    }

    /// Держим запись законно всю её длину; ожидание конца — свой предел `END_TIMEOUT` у шага, сверх него общий срок.
    fn stage_timeout(&self) -> Duration {
        match (self.stage, &self.current_action) {
            (Stage::Hold, None) => self.plan.duration + STAGE_TIMEOUT,
            (Stage::PreRecordWait, _) => self.plan.pre_record + STAGE_TIMEOUT,
            (Stage::WaitEnded, _) => END_TIMEOUT + STAGE_TIMEOUT,
            _ => STAGE_TIMEOUT,
        }
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        match self.stage {
            Stage::WaitArmed => self.wait_armed(obs),
            Stage::PreRecordWait => self.pre_record_wait(obs),
            Stage::Press => self.press(obs, cmds),
            Stage::WaitStart => self.wait_start(obs),
            Stage::Hold => self.hold(obs, cmds),
            Stage::Stop => self.stop(obs, cmds),
            Stage::WaitEnded => self.wait_ended(obs),
        }
    }
}

#[cfg(test)]
#[path = "raw_scene_record_tests.rs"]
mod tests;
