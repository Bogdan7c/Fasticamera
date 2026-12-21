//! Действия сценария `video-budget` ВО ВРЕМЯ записи: пауза с продолжением, фото из записи, зум до `2×`, переворот на
//! фронталку и обратно. Смена объектива — в `video_budget_lens`, управление кадром — в `video_budget_control`.
//!
//! Две части:
//! * [`schedule_of`] — когда начинать каждое действие: моменты распределяются по длительности сами, `k`-е из `n`
//!   действий — на доле `k / (n + 1)` записи (равные промежутки между действиями и от краёв записи);
//! * [`ActionRun`] — как исполняется одно действие. Действие не объявляет себя выполненным само: оно ждёт
//!   НАБЛЮДАЕМОГО результата (затвор на паузе, новый файл фото, коэффициент зума дошёл до цели, камера на нужной
//!   стороне), как шаги сценария `video` (`video_ui_smoke_steps_record`), и падает с причиной, если запись оборвалась.

use std::time::{Duration, Instant};

use camera_contract::ids::LensFacing;
use camera_screen::ScreenAction;

use super::video_budget_control::ControlRun;
use super::video_budget_lens::{LensRun, NeighbourCamera};
use super::video_ui_smoke_obs::TickObs;
use super::video_ui_smoke_steps::{Cmds, zoom_reached};
use super::video_ui_smoke_steps_record::{FRONT_HOLD, ZOOM_TARGET_RATIO};
use super::zoom_plan::nearest_stop;
use crate::camera_screen_recorder_phase::VideoRecorderPhase;
use crate::camera_screen_source::ShutterActivity;
use crate::video_budget_config::BudgetAction;

/// Сколько держим паузу, прежде чем продолжить.
pub const PAUSE_HOLD: Duration = Duration::from_millis(450);

/// Действие и момент (от начала записи), когда его пора начинать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduledAction {
    pub action: BudgetAction,
    pub due: Duration,
}

/// Расписание: действия идут в порядке плана; `k`-е из `n` начинается на доле `(k + 1) / (n + 1)` длительности.
pub fn schedule_of(actions: &[BudgetAction], duration: Duration) -> Vec<ScheduledAction> {
    let slots = u32::try_from(actions.len() + 1).unwrap_or(u32::MAX);
    actions
        .iter()
        .enumerate()
        .map(|(index, action)| {
            let slot = u32::try_from(index + 1).unwrap_or(u32::MAX);
            ScheduledAction {
                action: *action,
                due: duration * slot / slots,
            }
        })
        .collect()
}

/// Итог опроса действия на одном тике.
#[derive(Debug, PartialEq, Eq)]
pub enum ActionPoll {
    /// Действие ещё идёт.
    Running,
    /// Наблюдаемый результат получен; текст — что именно наблюдали.
    Done(String),
    /// Действие опровергнуто наблюдением (или запись оборвалась).
    Fail(String),
}

/// Что не так с рекордером на этом тике, если что-то не так (`None` — всё в порядке).
///
/// Пауза и обрыв различаются состоянием рекордера, а не признаком «пишет ли»: на паузе рекордер законно не пишет,
/// но только пока `pause_expected` (действие паузы идёт). Пауза без такого действия — посторонняя (её поставил
/// не сценарий), и это тоже провал. `Idle`/`Stopping`/`Failed` посреди записи — обрыв.
pub fn recorder_problem(obs: &TickObs, pause_expected: bool) -> Option<String> {
    match obs.screen.state.video_recorder_phase {
        VideoRecorderPhase::Recording => None,
        VideoRecorderPhase::Paused if pause_expected => None,
        VideoRecorderPhase::Paused => Some("рекордер на паузе, которую сценарий не просил".to_owned()),
        phase @ (VideoRecorderPhase::Idle | VideoRecorderPhase::Stopping | VideoRecorderPhase::Failed) => {
            Some(format!("запись оборвалась (рекордер: {phase:?}, не пауза)"))
        }
    }
}

/// Чем подтверждается пауза и продолжение записи.
///
/// У видео пауза видна рендеру (`probe.paused`: кодер перестал получать кадры). У RAW-сцены кодера нет, рендер остаётся
/// во взведённом состоянии и паузы не показывает: её видно по затвору и по фазе рекордера (`Paused`/`Recording`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PauseProof {
    /// Затвор и флаг `paused` видеопути рендера.
    #[default]
    ShutterAndRenderProbe,
    /// Затвор и фаза рекордера: запись RAW-сцены.
    ShutterAndRecorderPhase,
}

impl PauseProof {
    /// Запись стоит на паузе по этому доказательству.
    fn shows_paused(self, obs: &TickObs) -> bool {
        match self {
            Self::ShutterAndRenderProbe => obs.probe.as_ref().is_some_and(|probe| probe.paused),
            Self::ShutterAndRecorderPhase => obs.screen.state.video_recorder_phase == VideoRecorderPhase::Paused,
        }
    }

    /// Запись снова идёт по этому доказательству (не на паузе).
    fn shows_resumed(self, obs: &TickObs) -> bool {
        match self {
            Self::ShutterAndRenderProbe => !self.shows_paused(obs),
            Self::ShutterAndRecorderPhase => obs.screen.state.video_recorder_phase == VideoRecorderPhase::Recording,
        }
    }
}

/// Когда исполняется действие относительно записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordingContext {
    /// Внутри записи: рекордер обязан писать (или стоять на паузе, которую просило само действие).
    DuringRecording,
    /// До нажатия `Record` (`actions_before_recording`): рекордер обязан простаивать, иначе запись началась раньше срока.
    BeforeRecording,
}

/// Стадия действия.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Действие ещё не начато: команда не отправлена.
    Begin,
    /// Пауза: ждём затвор в `Paused` и рендер в `paused`.
    WaitPaused,
    /// Пауза держится с этого момента.
    Paused { since: Instant },
    /// Продолжение: ждём затвор в `Recording` и рендер без `paused`.
    WaitResumed,
    /// Фото: ждём новый файл в журнале.
    WaitStill,
    /// Зум: ждём, пока коэффициент дойдёт до цели и перестанет плыть.
    WaitZoom,
    /// Переворот: ждём фронталку на экране и в движке.
    WaitFront,
    /// На фронталке с этого момента.
    FrontHeld { since: Instant },
    /// Возврат: ждём заднюю на экране и в движке.
    WaitBack,
}

/// Исполнение одного действия.
#[derive(Debug)]
pub struct ActionRun {
    action: BudgetAction,
    phase: Phase,
    /// Сколько фото было в журнале до действия (для `Still`).
    stills_before: usize,
    /// Коэффициент зума до действия и цель, тысячные (для `Zoom`).
    zoom_before_milli: u32,
    zoom_target_milli: u32,
    /// Исполнение действия управления кадром (тап, блокировка, EV, ручная экспозиция, белое); `None` у прежних четырёх.
    control: Option<ControlRun>,
    /// Исполнение смены объектива; `None` у остальных действий.
    lens: Option<LensRun>,
    /// Чем подтверждается пауза (у видео и у RAW-сцены разное).
    pause_proof: PauseProof,
    /// Сколько держать фронтальную при перевороте.
    front_hold: Duration,
    /// До записи или внутри неё: от этого зависит, что считается обрывом.
    context: RecordingContext,
}

/// Что в исполнении действий зависит от плана прогона.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionRules {
    /// Сколько держать фронтальную при перевороте.
    pub front_hold: Duration,
    /// Какой должна быть соседняя камера во время щипка.
    pub neighbour: NeighbourCamera,
}

impl Default for ActionRules {
    /// Видео и сцены на обычной частоте.
    fn default() -> Self {
        Self {
            front_hold: FRONT_HOLD,
            neighbour: NeighbourCamera::Warm,
        }
    }
}

impl ActionRun {
    /// Действие в записи видео.
    pub fn new(action: BudgetAction) -> Self {
        Self::build(action, PauseProof::ShutterAndRenderProbe, ActionRules::default())
    }

    /// Действие в записи RAW-сцены: пауза подтверждается фазой рекордера, а не рендером; правила даёт план сцены.
    pub fn for_scene(action: BudgetAction, rules: ActionRules) -> Self {
        Self::build(action, PauseProof::ShutterAndRecorderPhase, rules)
    }

    /// Действие ДО записи (`actions_before_recording`): тот же словарь и те же наблюдаемые доказательства, но рекордер
    /// обязан простаивать. Пауза и фото без записи не бывают (план отвергает их раньше).
    pub fn before_recording(action: BudgetAction, rules: ActionRules) -> Self {
        let mut run = Self::build(action, PauseProof::ShutterAndRenderProbe, rules);
        run.context = RecordingContext::BeforeRecording;
        run
    }

    fn build(action: BudgetAction, pause_proof: PauseProof, rules: ActionRules) -> Self {
        Self {
            context: RecordingContext::DuringRecording,
            pause_proof,
            front_hold: rules.front_hold,
            action,
            phase: Phase::Begin,
            stills_before: 0,
            zoom_before_milli: 0,
            zoom_target_milli: 0,
            control: action.is_camera_control().then(|| ControlRun::new(action)),
            lens: LensRun::for_action(action, rules.neighbour),
        }
    }

    pub fn action(&self) -> BudgetAction {
        self.action
    }

    /// Имя стадии для причины таймаута: смена стадии сбрасывает таймер стадии шага.
    pub fn stage_name(&self) -> String {
        format!("{:?}/{}", self.action, self.phase_name())
    }

    fn phase_name(&self) -> &'static str {
        if let Some(control) = &self.control {
            return control.phase_name();
        }
        if let Some(lens) = &self.lens {
            return lens.phase_name();
        }
        match self.phase {
            Phase::Begin => "Begin",
            Phase::WaitPaused => "WaitPaused",
            Phase::Paused { .. } => "Paused",
            Phase::WaitResumed => "WaitResumed",
            Phase::WaitStill => "WaitStill",
            Phase::WaitZoom => "WaitZoom",
            Phase::WaitFront => "WaitFront",
            Phase::FrontHeld { .. } => "FrontHeld",
            Phase::WaitBack => "WaitBack",
        }
    }

    /// Один опрос: смотрит наблюдение, кладёт команды.
    pub fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> ActionPoll {
        if let Some(problem) = self.recorder_state_problem(obs) {
            return ActionPoll::Fail(format!(
                "{problem} во время действия {:?} ({})",
                self.action,
                self.phase_name()
            ));
        }
        match self.action {
            BudgetAction::PauseResume => self.poll_pause(obs, cmds),
            BudgetAction::Still => self.poll_still(obs, cmds),
            BudgetAction::Zoom => self.poll_zoom(obs, cmds),
            BudgetAction::FlipFront => self.poll_flip(obs, cmds),
            BudgetAction::LensTap | BudgetAction::LensPinch => match self.lens.as_mut() {
                Some(lens) => lens.poll(obs, cmds),
                None => ActionPoll::Fail("внутренняя ошибка сценария: у смены объектива нет исполнителя".to_owned()),
            },
            BudgetAction::MeteringTap
            | BudgetAction::LockHold
            | BudgetAction::LockRelease
            | BudgetAction::EvShift
            | BudgetAction::EvReset
            | BudgetAction::ManualExposure
            | BudgetAction::AutoExposure
            | BudgetAction::WhitePhone
            | BudgetAction::WhiteAuto
            | BudgetAction::WhiteManual => match self.control.as_mut() {
                Some(control) => control.poll(obs, cmds),
                None => {
                    ActionPoll::Fail("внутренняя ошибка сценария: у действия управления нет исполнителя".to_owned())
                }
            },
        }
    }

    /// Что не так с рекордером на этом тике для контекста действия (`None` — всё в порядке).
    fn recorder_state_problem(&self, obs: &TickObs) -> Option<String> {
        match self.context {
            RecordingContext::DuringRecording => recorder_problem(obs, self.pause_is_expected()),
            RecordingContext::BeforeRecording => match obs.screen.state.video_recorder_phase {
                VideoRecorderPhase::Idle => None,
                phase => Some(format!(
                    "запись началась раньше срока (рекордер: {phase:?}, ждали простой)"
                )),
            },
        }
    }

    /// Рекордеру сейчас законно быть на паузе: действие `pause_resume` отправило паузу и ещё не подтвердило возврат.
    /// `WaitResumed` входит сюда: пока затвор не вернулся, рекордер ещё может стоять на паузе.
    pub fn pause_is_expected(&self) -> bool {
        self.action == BudgetAction::PauseResume
            && matches!(
                self.phase,
                Phase::WaitPaused | Phase::Paused { .. } | Phase::WaitResumed
            )
    }

    /// Стадия, которой у этого действия быть не может (ошибка самого сценария): провал с текстом, а не паника.
    fn impossible_phase(&self, phase: Phase, of_what: &str) -> ActionPoll {
        ActionPoll::Fail(format!(
            "внутренняя ошибка сценария: стадия {phase:?} не бывает у {of_what}"
        ))
    }

    fn poll_pause(&mut self, obs: &TickObs, cmds: &mut Cmds) -> ActionPoll {
        let proof_paused = self.pause_proof.shows_paused(obs);
        let proof_resumed = self.pause_proof.shows_resumed(obs);
        match self.phase {
            Phase::Begin => {
                cmds.actions.push(ScreenAction::VideoPauseResumeTapped { at: obs.ts });
                self.phase = Phase::WaitPaused;
            }
            Phase::WaitPaused => {
                if obs.screen.state.shutter_activity == ShutterActivity::Paused && proof_paused {
                    self.phase = Phase::Paused { since: obs.now };
                }
            }
            Phase::Paused { since } => {
                if obs.now.saturating_duration_since(since) >= PAUSE_HOLD {
                    cmds.actions.push(ScreenAction::VideoPauseResumeTapped { at: obs.ts });
                    self.phase = Phase::WaitResumed;
                }
            }
            Phase::WaitResumed => {
                if obs.screen.state.shutter_activity == ShutterActivity::Recording && proof_resumed {
                    return ActionPoll::Done("пауза и продолжение подтверждены затвором и рендером".to_owned());
                }
            }
            other => return self.impossible_phase(other, "паузы"),
        }
        ActionPoll::Running
    }

    fn poll_still(&mut self, obs: &TickObs, cmds: &mut Cmds) -> ActionPoll {
        match self.phase {
            Phase::Begin => {
                self.stills_before = obs.still_uris.len();
                cmds.actions.push(ScreenAction::VideoStillShutterTapped { at: obs.ts });
                self.phase = Phase::WaitStill;
            }
            Phase::WaitStill => {
                if let Some(uri) = obs.still_uris.get(self.stills_before) {
                    return ActionPoll::Done(format!("фото сохранено: {uri}"));
                }
            }
            other => return self.impossible_phase(other, "фото"),
        }
        ActionPoll::Running
    }

    fn poll_zoom(&mut self, obs: &TickObs, cmds: &mut Cmds) -> ActionPoll {
        let zoom = obs.screen.state.zoom;
        match self.phase {
            Phase::Begin => {
                let Some(group) = obs.engine.catalog.back.as_ref() else {
                    return ActionPoll::Fail("в каталоге зума нет задних камер".to_owned());
                };
                let Some((index, _)) = nearest_stop(group, ZOOM_TARGET_RATIO) else {
                    return ActionPoll::Fail(format!("на ленте зума нет кнопки {ZOOM_TARGET_RATIO}×"));
                };
                self.zoom_before_milli = zoom.ratio_milli;
                self.zoom_target_milli = (f64::from(group.stops[index].ratio.value()) * 1000.0).round() as u32;
                cmds.actions.push(ScreenAction::ZoomStopTapped {
                    stop: index,
                    at: obs.ts,
                });
                self.phase = Phase::WaitZoom;
            }
            Phase::WaitZoom => {
                if zoom_reached(self.zoom_before_milli, self.zoom_target_milli, zoom) {
                    return ActionPoll::Done(format!(
                        "зум {} → {}‰ достигнут",
                        self.zoom_before_milli, zoom.ratio_milli
                    ));
                }
            }
            other => return self.impossible_phase(other, "зума"),
        }
        ActionPoll::Running
    }

    fn poll_flip(&mut self, obs: &TickObs, cmds: &mut Cmds) -> ActionPoll {
        let on_front =
            obs.screen.state.zoom.facing == LensFacing::Front && obs.engine_facing == Some(LensFacing::Front);
        let on_back = obs.screen.state.zoom.facing == LensFacing::Back && obs.engine_facing == Some(LensFacing::Back);
        match self.phase {
            Phase::Begin => {
                cmds.actions.push(ScreenAction::FlipCameraRequested { at: obs.ts });
                self.phase = Phase::WaitFront;
            }
            Phase::WaitFront => {
                if on_front {
                    self.phase = Phase::FrontHeld { since: obs.now };
                }
            }
            Phase::FrontHeld { since } => {
                if obs.now.saturating_duration_since(since) >= self.front_hold {
                    cmds.actions.push(ScreenAction::FlipCameraRequested { at: obs.ts });
                    self.phase = Phase::WaitBack;
                }
            }
            Phase::WaitBack => {
                if on_back {
                    return ActionPoll::Done("фронталка и возврат на заднюю подтверждены экраном и движком".to_owned());
                }
            }
            other => return self.impossible_phase(other, "переворота"),
        }
        ActionPoll::Running
    }
}

#[cfg(test)]
#[path = "video_budget_actions_tests.rs"]
mod tests;
