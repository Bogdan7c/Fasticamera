//! Что план `video-budget` обещает увидеть во входах сцены: какие записи-входы рождает каждое действие плана.
//!
//! Только перевод «действие плана → виды записей-входов журнала»; проверку делает `raw_scene_inputs`. Исчерпывающий
//! `match` без `_ =>`: новое действие плана не соберётся, пока для него не сказано, какие входы оно рождает.

use frame_journal::record::InputKind;

use crate::input_journal::scene_check::{
    ExpectedAction, SceneInputsExpectations, StabilizerDeliveryExpectation, StandingEvidence,
};
use crate::video_budget_config::{BudgetAction, BudgetStabilization, VideoBudgetPlan};

/// Что проверка входов ждёт от прогона (из плана).
#[derive(Debug, Clone, PartialEq)]
pub struct InputsExpectations {
    /// Действия, выполненные ВО ВРЕМЯ сцены: каждое оставляет запись-вход с причиной `command`.
    pub during_scene: Vec<BudgetAction>,
    /// Действия, выполненные ДО старта сцены: их состояние в силе повторяется в начале файла (`journal_file_start`).
    pub before_scene: Vec<BudgetAction>,
    /// Стабилизация включена: у стабилизатора на каждый принятый кадр есть `sensor_delivery`. Выключенный
    /// стабилизатор ничего не читает и отметок не пишет.
    pub stabilizer_on: bool,
}

impl InputsExpectations {
    /// Ожидания по плану прогона.
    pub fn of(plan: &VideoBudgetPlan) -> Self {
        Self {
            during_scene: plan.actions.clone(),
            before_scene: plan.actions_before_recording.clone(),
            stabilizer_on: plan.stabilization != BudgetStabilization::Off,
        }
    }
}

impl InputsExpectations {
    /// Те же ожидания в словаре проверки входов сцены.
    pub fn to_scene_expectations(&self) -> SceneInputsExpectations {
        let expected = |actions: &[BudgetAction]| -> Vec<ExpectedAction> {
            actions
                .iter()
                .map(|action| ExpectedAction {
                    label: format!("{action:?}"),
                    kinds: input_kinds_of(*action),
                    at_file_start: standing_evidence_of(*action),
                })
                .collect()
        };
        SceneInputsExpectations {
            actions_during_scene: expected(&self.during_scene),
            actions_before_scene: expected(&self.before_scene),
            stabilizer: if self.stabilizer_on {
                StabilizerDeliveryExpectation::OnEveryAcceptedFrame
            } else {
                StabilizerDeliveryExpectation::NotExpected
            },
        }
    }
}

/// Виды записей-входов, которыми действие плана отзывается в журнале (подходит любой из названных).
///
/// Повтор состояния в начале файла пишет другая запись того же рода (например, у точки замера — «точка» или «весь
/// кадр»), поэтому виды названы списком.
pub fn input_kinds_of(action: BudgetAction) -> &'static [InputKind] {
    match action {
        BudgetAction::PauseResume => &[InputKind::RecordPause, InputKind::RecordResume],
        BudgetAction::Still => &[InputKind::PhotoInRecording],
        BudgetAction::Zoom | BudgetAction::FlipFront | BudgetAction::LensTap | BudgetAction::LensPinch => {
            &[InputKind::LensIntent]
        }
        BudgetAction::MeteringTap | BudgetAction::LockHold | BudgetAction::LockRelease => {
            &[InputKind::MeteringPoint, InputKind::MeteringPointReset]
        }
        BudgetAction::EvShift | BudgetAction::EvReset => &[InputKind::ExposureBias],
        BudgetAction::ManualExposure | BudgetAction::AutoExposure => &[InputKind::ManualExposure],
        BudgetAction::WhitePhone => &[InputKind::WhiteTake, InputKind::WhiteHeld],
        BudgetAction::WhiteAuto => &[InputKind::WhiteFollow],
        BudgetAction::WhiteManual => &[InputKind::WhiteManual],
    }
}

/// Чем повтор в начале файла доказывает действие плана, выполненное до записи.
///
/// Повтор EV, ручной экспозиции и точки замера движок пишет в каждом файле, даже со значениями по умолчанию, поэтому
/// у них сверяется значение. Повтор объектива и белого появляется, только если намерение было.
pub fn standing_evidence_of(action: BudgetAction) -> StandingEvidence {
    match action {
        BudgetAction::PauseResume
        | BudgetAction::Still
        | BudgetAction::Zoom
        | BudgetAction::FlipFront
        | BudgetAction::LensTap
        | BudgetAction::LensPinch
        | BudgetAction::WhitePhone
        | BudgetAction::WhiteAuto
        | BudgetAction::WhiteManual => StandingEvidence::RecordPresent,
        BudgetAction::MeteringTap => StandingEvidence::MeteringPointPlaced,
        BudgetAction::LockHold => StandingEvidence::MeteringPointLocked,
        BudgetAction::LockRelease => StandingEvidence::MeteringUnlocked,
        BudgetAction::EvShift => StandingEvidence::NonZeroExposureBias,
        // Сброс EV возвращает ноль: от состояния по умолчанию он неотличим, сверять нечего.
        BudgetAction::EvReset => StandingEvidence::RecordPresent,
        BudgetAction::ManualExposure => StandingEvidence::ManualExposureHeld,
        BudgetAction::AutoExposure => StandingEvidence::AutomaticExposure,
    }
}
