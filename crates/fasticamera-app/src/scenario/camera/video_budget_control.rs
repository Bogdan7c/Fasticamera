//! Действия управления кадром во время записи `video-budget` (план `flight-recorder`, сессия 05, FR41): тап по кадру,
//! блокировка, сдвиг EV, ручные выдержка и ISO, белое. Агент снимает приёмку на телефоне сценарием, и журнал слоёв
//! `exposure`, `white`, `focus` должен получить настоящие действия человека посреди съёмки.
//!
//! # Подача и подтверждение
//! * Подача — через `ScreenAction` в тот же инжектор экрана, что у пауз и зума (редьюсер камеры; распознаватели
//!   жестов обходятся, как и у прежних действий). Действия с карточкой (ручная экспозиция, белое) сначала открывают
//!   карточку, потом подают значение, потом закрывают её: пока карточка открыта, тап по кадру только закрывает её.
//! * Подтверждение — состояние ДВИЖКА камеры ([`ControlView`], срез `CameraStatus.three_a`), а не экрана: экран
//!   показывает намерение, а журнал пишет то, что движок реально принял (E24). Действие не объявляет себя
//!   выполненным само: оно ждёт, пока движок покажет результат; если не покажет — шаг падает по таймауту стадии.
//!
//! # Чего здесь нет и почему
//! Фонарика (`ToolId::Torch`) нет: значки фонарика и EV в записи скрыты и не принимают касаний
//! (`widget/video/top_bar.rs`, `show_idle_bar`), то есть человек включить фонарик посреди записи не может. Подавать
//! его действием мимо скрытого виджета значило бы обойти интерфейс; решение — за владельцем (см. отчёт сессии).
//! Кнопки сброса EV («↻» на карточке экспозиции) в записи тоже нет: EV двигают жестом «солнца» у рамки фокуса, а он есть,
//! только пока видна рамка после тапа, поэтому `ev_shift` и `ev_reset` сами начинают с тапа по кадру и подают
//! сдвиг, когда рамка показана. Сброса точки замера отдельным действием тоже нет: у экрана для него нет ни кнопки, ни жеста; точку заменяет новый
//! тап, а блокировку снимает тап вне точки (`lock_release`).

use std::time::Duration;

use camera_contract::control::{Control, ExposureBias, ExposureTime, Iso, ManualControl};
use camera_contract::three_a::{AeAfLock, PointOfInterest};
use camera_contract::white::WhiteOrigin;
use camera_core::three_a_status::ThreeAStatus;
use camera_core::white::WhiteRequestOutcome;
use camera_core::white::{WhiteFollowState, WhiteTakeReport, WhiteTakeState};
use camera_screen::{ScreenAction, WhiteLightIndex};
use ui_core::geometry::Point;

use super::video_budget_actions::ActionPoll;
use super::video_ui_smoke_obs::TickObs;
use super::video_ui_smoke_steps::Cmds;
use crate::camera_screen_source::{PanelKind, Presence};
use crate::video_budget_config::BudgetAction;

/// Компенсация экспозиции, которую ставит `ev_shift`, EV. Три шага по 1/3 EV: квантование редьюсера её не меняет.
pub const EV_SHIFT_TARGET: f32 = 1.0;
/// Допуск сравнения компенсации экспозиции с целью, EV (запас на квантование шкалой в 1/3 EV).
const EV_TOLERANCE: f32 = 0.2;
/// Ручная выдержка `manual_exposure`, знаменатель: `1/120 с`. Короче кадра на любой частоте до 60 к/с: в видео выдержку
/// прижимают к длительности кадра, и это значение прижимать не придётся.
const MANUAL_SHUTTER_DENOMINATOR: u32 = 120;
/// Ручной ISO `manual_exposure`.
pub const MANUAL_ISO: u32 = 400;
/// Кнопка света, которую нажимает `white_manual`: первая в списке конфига экрана.
const MANUAL_WHITE_LIGHT: WhiteLightIndex = WhiteLightIndex(0);
/// Сдвиг второго тапа `lock_release` от центра кадра, pt: тап должен лечь в другое место, чем точка блокировки.
const RELEASE_TAP_OFFSET_PT: f64 = 60.0;

/// Срез состояния движка для подтверждений действий: только то, что нужно им, без тяжёлого `CameraStatus`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlView {
    /// Точка замера и фокуса.
    pub point: PointOfInterest,
    /// Блокировка AE/AF.
    pub lock: AeAfLock,
    /// Желаемые ручные параметры (выдержка, ISO, компенсация экспозиции).
    pub controls: ManualControl,
    /// Кто поставил действующее белое.
    pub white_origin: WhiteOrigin,
    /// Что делает слежение за белым («Auto»).
    pub white_follow: WhiteFollowState,
    /// Исход последней команды «взять белое»; смена отчёта — признак новой команды.
    pub last_white_take: Option<WhiteTakeReport>,
}

impl Default for ControlView {
    /// «Движок ещё ничего не сообщил»: начальный снимок движка.
    fn default() -> Self {
        Self::of(&ThreeAStatus::initial())
    }
}

impl ControlView {
    /// Срез по статусу автоматики движка.
    pub fn of(status: &ThreeAStatus) -> Self {
        Self {
            point: status.point,
            lock: status.lock,
            controls: status.controls,
            white_origin: status.white.held.origin,
            white_follow: status.white.follow.state,
            last_white_take: status.white.last_take,
        }
    }
}

/// Стадия действия управления.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Ничего не отправлено.
    Begin,
    /// Карточка открывается: ждём панель-подменю на экране.
    WaitCard,
    /// Только EV: тап по кадру отправлен, ждём рамку фокуса с «солнцем» (EV в записи двигают жестом «солнца», а оно
    /// есть, только пока видна рамка после тапа; значка EV в записи нет).
    WaitIndicator,
    /// Значение отправлено: ждём подтверждения движком.
    WaitEngine,
    /// Карточка закрывается: ждём закрытую панель.
    WaitClosed,
}

/// Что было до действия (для подтверждения «изменилось», а не «и так было»).
#[derive(Debug, Clone, Copy, Default)]
struct Before {
    point_request: Option<u64>,
    last_white_take: Option<WhiteTakeReport>,
}

/// Исполнение одного действия управления кадром.
#[derive(Debug)]
pub struct ControlRun {
    action: BudgetAction,
    phase: Phase,
    before: Before,
    /// Что подтвердил движок; отдаётся, когда карточка (если была) закрыта.
    confirmed: Option<String>,
}

impl ControlRun {
    /// Новое исполнение; `action` обязано быть действием управления ([`BudgetAction::is_camera_control`]).
    pub fn new(action: BudgetAction) -> Self {
        Self {
            action,
            phase: Phase::Begin,
            before: Before::default(),
            confirmed: None,
        }
    }

    /// Имя стадии для причины таймаута шага.
    pub fn phase_name(&self) -> &'static str {
        match self.phase {
            Phase::Begin => "Begin",
            Phase::WaitCard => "WaitCard",
            Phase::WaitIndicator => "WaitIndicator",
            Phase::WaitEngine => "WaitEngine",
            Phase::WaitClosed => "WaitClosed",
        }
    }

    /// Карточка, которую действие должно открыть до подачи значения; `None` — подаётся сразу.
    fn card_opener(&self) -> Option<ScreenAction> {
        match self.action {
            BudgetAction::ManualExposure => Some(ScreenAction::ManualExposureButtonTapped),
            BudgetAction::WhiteAuto | BudgetAction::WhiteManual => Some(ScreenAction::WhiteButtonTapped),
            _ => None,
        }
    }

    /// Один опрос: смотрит экран и движок, кладёт команды.
    pub fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> ActionPoll {
        let Some(view) = obs.measure.as_ref().map(|measure| measure.control) else {
            return ActionPoll::Fail("нет среза состояния движка: действие управления подтвердить нечем".to_owned());
        };
        let panel = obs.screen.state.panel;
        match self.phase {
            Phase::Begin => self.begin(obs, &view, cmds),
            Phase::WaitCard => {
                if panel == PanelKind::Submenu {
                    self.submit(obs, cmds)
                } else {
                    ActionPoll::Running
                }
            }
            Phase::WaitIndicator => {
                if obs.screen.state.focus_indicator == Presence::Shown {
                    self.submit_ev(obs, cmds)
                } else {
                    ActionPoll::Running
                }
            }
            Phase::WaitEngine => self.wait_engine(&view, cmds),
            Phase::WaitClosed => match (panel, self.confirmed.take()) {
                (PanelKind::Closed, Some(detail)) => ActionPoll::Done(detail),
                (_, detail) => {
                    self.confirmed = detail;
                    ActionPoll::Running
                }
            },
        }
    }

    /// Начало: запоминает «до», открывает карточку или сразу подаёт значение.
    fn begin(&mut self, obs: &TickObs, view: &ControlView, cmds: &mut Cmds) -> ActionPoll {
        if obs.screen.state.panel != PanelKind::Closed {
            return ActionPoll::Fail(format!(
                "действие {:?} начато при открытой панели {:?}: тап по кадру её только закроет",
                self.action, obs.screen.state.panel
            ));
        }
        self.before = Before {
            point_request: match view.point {
                PointOfInterest::Point { request, .. } => Some(request.0),
                PointOfInterest::WholeFrame => None,
            },
            last_white_take: view.last_white_take,
        };
        // Результат уже налицо до команды: действие ничего бы не доказало (например, блокировку снял зум, и
        // `lock_release` «подтвердилась» бы сама). Такой план — провал с причиной, а не зелёная галочка.
        if let Confirmation::Confirmed(already) = self.confirmation(view) {
            return ActionPoll::Fail(format!(
                "действие {:?} начато, когда результат уже есть ({already}): подтверждать нечего",
                self.action
            ));
        }
        if let Some(opener) = self.card_opener() {
            cmds.actions.push(opener);
            self.phase = Phase::WaitCard;
            return ActionPoll::Running;
        }
        self.submit(obs, cmds)
    }

    /// Подача значения (карточка, если нужна, уже открыта).
    fn submit(&mut self, obs: &TickObs, cmds: &mut Cmds) -> ActionPoll {
        let frame_center = obs.ui.as_ref().and_then(|ui| ui.frame_center_pt);
        let tap_at = |offset: f64| frame_center.map(|center| Point::new(center.x + offset, center.y));
        match self.action {
            BudgetAction::MeteringTap => match tap_at(0.0) {
                Some(point) => cmds.actions.push(ScreenAction::ViewfinderTapped { point, at: obs.ts }),
                None => return no_frame(self.action),
            },
            BudgetAction::LockHold => match tap_at(0.0) {
                Some(point) => cmds
                    .actions
                    .push(ScreenAction::ViewfinderLongPressed { point, at: obs.ts }),
                None => return no_frame(self.action),
            },
            BudgetAction::LockRelease => match tap_at(RELEASE_TAP_OFFSET_PT) {
                Some(point) => cmds.actions.push(ScreenAction::ViewfinderTapped { point, at: obs.ts }),
                None => return no_frame(self.action),
            },
            // EV в записи двигают жестом «солнца» у рамки фокуса: сначала тап, потом (когда рамка видна) сдвиг.
            BudgetAction::EvShift | BudgetAction::EvReset => match tap_at(0.0) {
                Some(point) => {
                    cmds.actions.push(ScreenAction::ViewfinderTapped { point, at: obs.ts });
                    self.phase = Phase::WaitIndicator;
                    return ActionPoll::Running;
                }
                None => return no_frame(self.action),
            },
            BudgetAction::ManualExposure => match manual_values() {
                Ok((shutter, iso)) => {
                    cmds.actions.push(ScreenAction::ManualShutterDragged(shutter));
                    cmds.actions.push(ScreenAction::ManualIsoDragged(iso));
                }
                Err(reason) => return ActionPoll::Fail(reason),
            },
            BudgetAction::AutoExposure => cmds.actions.push(ScreenAction::ManualExposureButtonLongPressed),
            BudgetAction::WhitePhone => cmds.actions.push(ScreenAction::WhiteButtonLongPressed),
            BudgetAction::WhiteAuto => cmds.actions.push(ScreenAction::WhiteAutoTapped),
            BudgetAction::WhiteManual => cmds.actions.push(ScreenAction::WhiteLightSelected(MANUAL_WHITE_LIGHT)),
            BudgetAction::PauseResume
            | BudgetAction::Still
            | BudgetAction::Zoom
            | BudgetAction::FlipFront
            | BudgetAction::LensTap
            | BudgetAction::LensPinch => {
                return ActionPoll::Fail(format!(
                    "внутренняя ошибка сценария: {:?} не действие управления кадром",
                    self.action
                ));
            }
        }
        self.phase = Phase::WaitEngine;
        ActionPoll::Running
    }

    /// Сдвиг EV жестом «солнца»: `ev_shift` — на [`EV_SHIFT_TARGET`], `ev_reset` — обратно в 0 (кнопка сброса «↻» живёт на
    /// карточке экспозиции, которой в записи нет, поэтому сброс подаётся тем же жестом «солнца»).
    fn submit_ev(&mut self, obs: &TickObs, cmds: &mut Cmds) -> ActionPoll {
        let target = if self.action == BudgetAction::EvShift {
            EV_SHIFT_TARGET
        } else {
            0.0
        };
        match ExposureBias::from_ev(target) {
            Ok(requested) => cmds
                .actions
                .push(ScreenAction::ExposureDragged { requested, at: obs.ts }),
            Err(error) => return ActionPoll::Fail(format!("компенсация {target} EV не собралась: {error}")),
        }
        self.phase = Phase::WaitEngine;
        ActionPoll::Running
    }

    /// Ждёт подтверждения движком; с карточкой — после подтверждения закрывает её.
    fn wait_engine(&mut self, view: &ControlView, cmds: &mut Cmds) -> ActionPoll {
        let detail = match self.confirmation(view) {
            Confirmation::Pending => return ActionPoll::Running,
            Confirmation::Refused(reason) => return ActionPoll::Fail(reason),
            Confirmation::Confirmed(detail) => detail,
        };
        if self.card_opener().is_none() {
            return ActionPoll::Done(detail);
        }
        cmds.actions.push(ScreenAction::SubmenuBackRequested);
        self.confirmed = Some(detail);
        self.phase = Phase::WaitClosed;
        ActionPoll::Running
    }

    /// Подтверждение движком: наблюдаемый факт, отказ или «ещё не видно».
    fn confirmation(&self, view: &ControlView) -> Confirmation {
        let confirmed_if = |condition: bool, detail: String| {
            if condition {
                Confirmation::Confirmed(detail)
            } else {
                Confirmation::Pending
            }
        };
        match self.action {
            BudgetAction::MeteringTap => match view.point {
                PointOfInterest::Point { request, .. } if Some(request.0) != self.before.point_request => {
                    Confirmation::Confirmed(format!("движок принял точку замера (запрос {})", request.0))
                }
                _ => Confirmation::Pending,
            },
            BudgetAction::LockHold => confirmed_if(
                view.lock == AeAfLock::Locked,
                "движок держит блокировку AE/AF".to_owned(),
            ),
            BudgetAction::LockRelease => confirmed_if(
                view.lock == AeAfLock::Unlocked,
                "движок снял блокировку AE/AF".to_owned(),
            ),
            BudgetAction::EvShift => confirmed_if(
                bias_near(view, EV_SHIFT_TARGET),
                format!("движок держит компенсацию экспозиции {EV_SHIFT_TARGET} EV"),
            ),
            BudgetAction::EvReset => confirmed_if(
                bias_near(view, 0.0),
                "движок вернул компенсацию экспозиции в 0".to_owned(),
            ),
            BudgetAction::ManualExposure => confirmed_if(
                matches!(view.controls.shutter, Control::Manual(_)) && matches!(view.controls.iso, Control::Manual(_)),
                "движок держит ручные выдержку и ISO".to_owned(),
            ),
            BudgetAction::AutoExposure => confirmed_if(
                view.controls.shutter == Control::Auto && view.controls.iso == Control::Auto,
                "движок вернул выдержку и ISO в авто".to_owned(),
            ),
            BudgetAction::WhitePhone => self.white_phone_confirmation(view),
            BudgetAction::WhiteAuto => confirmed_if(
                matches!(view.white_follow, WhiteFollowState::Following { .. }),
                "движок следит за белым телефона".to_owned(),
            ),
            BudgetAction::WhiteManual => confirmed_if(
                view.white_origin == WhiteOrigin::Manual,
                "движок держит белое рукой".to_owned(),
            ),
            BudgetAction::PauseResume
            | BudgetAction::Still
            | BudgetAction::Zoom
            | BudgetAction::FlipFront
            | BudgetAction::LensTap
            | BudgetAction::LensPinch => {
                Confirmation::Refused(format!("{:?} не действие управления кадром", self.action))
            }
        }
    }

    /// «Белое у телефона»: подтверждает только НОВЫЙ закрытый отчёт команды. Отказ источника (темно, занят) — честный
    /// провал с причиной, а не ожидание до таймаута; белое, которое уже было от телефона, подтверждением не считается.
    fn white_phone_confirmation(&self, view: &ControlView) -> Confirmation {
        let Some(report) = view
            .last_white_take
            .filter(|report| Some(*report) != self.before.last_white_take)
        else {
            return Confirmation::Pending;
        };
        match report.state {
            WhiteTakeState::Waiting => Confirmation::Pending,
            WhiteTakeState::Finished(WhiteRequestOutcome::Applied { .. }) => {
                if matches!(view.white_origin, WhiteOrigin::Source(_)) {
                    Confirmation::Confirmed("движок взял белое у телефона".to_owned())
                } else {
                    Confirmation::Pending
                }
            }
            WhiteTakeState::Finished(outcome) => Confirmation::Refused(format!("телефон белое не назвал: {outcome:?}")),
            WhiteTakeState::NotAsked { reason } => {
                Confirmation::Refused(format!("движок команду «взять белое» не принял: {reason:?}"))
            }
        }
    }
}

/// Что движок показывает по действию.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Confirmation {
    /// Результата ещё не видно.
    Pending,
    /// Результат виден; текст — что именно наблюдали.
    Confirmed(String),
    /// Действие отвергнуто движком или источником; текст — причина.
    Refused(String),
}

/// Причина провала: у экрана нет раскладки кадра, тапать некуда.
fn no_frame(action: BudgetAction) -> ActionPoll {
    ActionPoll::Fail(format!(
        "действие {action:?}: центр кадра на экране неизвестен (нет раскладки)"
    ))
}

/// Компенсация экспозиции движка близка к `target` EV.
fn bias_near(view: &ControlView, target: f32) -> bool {
    (view.controls.exposure_bias.ev() - target).abs() <= EV_TOLERANCE
}

/// Ручные выдержка и ISO действия `manual_exposure`.
fn manual_values() -> Result<(ExposureTime, Iso), String> {
    let shutter = ExposureTime::new(Duration::from_secs(1) / MANUAL_SHUTTER_DENOMINATOR)
        .map_err(|error| format!("ручная выдержка не собралась: {error}"))?;
    let iso = Iso::new(MANUAL_ISO).map_err(|error| format!("ручной ISO не собрался: {error}"))?;
    Ok((shutter, iso))
}

#[cfg(test)]
#[path = "video_budget_control_tests.rs"]
mod tests;
