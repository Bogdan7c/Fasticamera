//! План сценария `video-budget` в режиме RAW-сцены (sim-04): что нажатие `Record` снимет и что из плана к сцене
//! неприменимо.
//!
//! Сценарий тот же, план тот же (`video_budget_plan`), нажатие `Record` то же — различие одно: при включённом тумблере
//! «RAW Scene» кнопка записи режима ВИДЕО снимает сцену, а не файл. Модуль решает два вопроса и ничего не исполняет:
//! * [`choose_run_mode`] — что снимет `Record` (по ДЕЙСТВУЮЩЕМУ значению тумблера) и годится ли для этого план;
//! * [`SceneRunPlan::of`] — какие действия сцена принимает и какие части замера не измеряет. Негодный план — ошибка
//!   плана ДО запуска шагов: сценарий не нажимает `Record`, не греет телефон и не оставляет каталог сцены.
//!
//! Неприменимое и недоступное не замалчивается: каждая пропущенная часть называется в строке результата
//! ([`SkippedSection`]), чтобы ни одно число в ней не выглядело измеренным, если его не измеряли.

use std::time::Duration;

use serde::Serialize;
use settings_contract::RawSceneSwitch;

use super::video_budget_actions::ActionRules;
use super::video_budget_lens::NeighbourCamera;
use super::video_ui_smoke_steps_record::FRONT_HOLD;
use crate::scene_recording::RawSceneSection;
use crate::video_budget_config::{BudgetAction, VideoBudgetPlan};

/// Как исполняется прогон `video-budget` при данном значении тумблера «RAW Scene».
#[derive(Debug, Clone, PartialEq)]
pub enum RunMode {
    /// Обычное видео: файл, кодер, окно замера видеопути.
    Video,
    /// RAW-сцена: каталог сцены, без файла и кодера; план уже проверен и разобран.
    RawScene(SceneRunPlan),
}

/// Выбирает режим прогона по ДЕЙСТВУЮЩЕМУ значению тумблера (закреп запуска уже учтён вызывающим) и проверяет план.
/// План, который этому режиму не подходит, — ошибка ДО любых шагов: `Record` не нажимается.
///
/// `section` — действующие настройки сцены: от них зависит, чего ждать от действий.
pub fn choose_run_mode(
    switch: RawSceneSwitch,
    plan: &VideoBudgetPlan,
    section: &RawSceneSection,
) -> Result<RunMode, ScenePlanError> {
    match switch {
        RawSceneSwitch::Off if plan.dual_cam && plan.actions.contains(&BudgetAction::FlipFront) => {
            Err(ScenePlanError::DualCamFlipInVideo)
        }
        RawSceneSwitch::Off => Ok(RunMode::Video),
        RawSceneSwitch::On => SceneRunPlan::of(plan, section).map(RunMode::RawScene),
    }
}

/// Почему часть сценария не дала чисел.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipKind {
    /// У сцены такой части нет по определению (нет кодера, файла, окна видеопути).
    NotApplicableToScene,
    /// Часть у сцены есть, но в этом прогоне числа не получено (нет итога закрытия, сцена не прочитана): причина — в
    /// `detail`. Это «не измерено», а не нуль.
    NotCaptured,
}

/// Часть замера, которая в этом прогоне не измерена.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkippedSection {
    /// Окно замера видеопути рендера (сводки CPU/GPU шагов видео, бюджет GPU): сцена не идёт через кодер.
    VideoPathTimingWindow,
    /// Маска подавления работ GPU из плана: меняла бы картинку и замер, а сцене нужен обычный путь.
    GpuWorkSuppression,
    /// Раздел 3A (счётчики автоматики экспозиции, белого и фокуса за окно): снимается окном видеопути.
    ThreeAWindow,
    /// Окна счётчиков стабилизатора и шумодава: привязаны к окну видеопути.
    StabilizerAndDenoiserWindows,
    /// Замеры фаз рекордера (подготовка кадра, капля ответа, ожидание ячейки, запись на накопитель и прочая работа
    /// писателя): приходят из итога закрытия сцены.
    RecorderPhaseTimings,
    /// Счётчики рекордера и счёт датчиков за сцену: приходят из итога закрытия сцены.
    RecorderCounters,
    /// Счётчики подписок датчиков (`rejected_non_finite`): приходят из итога закрытия сцены.
    SensorSubscriptionRejects,
    /// Счётчик «приёмник кадров упёрся в предел пула» (`reader_pool_exhaustions`): из итога манифеста сцены.
    ReaderPoolExhaustions,
}

/// Строка «пропущено»: что, почему и (для недоступного) что именно нужно, чтобы число появилось.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SkippedItem {
    pub section: SkippedSection,
    pub why: SkipKind,
    pub detail: &'static str,
}

impl SkippedItem {
    /// Часть, которой у сцены нет.
    pub const fn not_applicable(section: SkippedSection, detail: &'static str) -> Self {
        Self {
            section,
            why: SkipKind::NotApplicableToScene,
            detail,
        }
    }

    /// Часть, которая есть, но в этом прогоне не получена.
    pub const fn not_captured(section: SkippedSection, detail: &'static str) -> Self {
        Self {
            section,
            why: SkipKind::NotCaptured,
            detail,
        }
    }
}

/// План не годится для режима, который выбрал тумблер «RAW Scene».
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScenePlanError {
    /// FR90: во время RAW-сцены кнопка снимка скрыта, фото в сцене не делается. План с `still` при включённой сцене —
    /// ошибка плана, а не тихая замена действия.
    #[error(
        "video_budget.actions: действие \"still\" при включённом тумблере RAW Scene (FR90: снимок во время RAW-сцены невозможен, \
         кнопка скрыта). Уберите still из плана или выключите --raw-scene"
    )]
    StillButtonHidden,
    /// FR92: во время RAW-сцены кнопки паузы нет: на паузе обработка идёт на кадрах, которые в сцену не пишутся, и
    /// память алгоритмов телефона расходится с ПК. План с `pause_resume` при включённой сцене — ошибка плана.
    #[error(
        "video_budget.actions: действие \"pause_resume\" при включённом тумблере RAW Scene (FR92: на паузе обработка идёт \
         на кадрах, которых нет в сцене; кнопки паузы в сцене нет). Уберите pause_resume из плана или выключите --raw-scene"
    )]
    PauseButtonHidden,
    /// Переворот в Dual-Cam проверяется только у сцены (FR95: вторая камера уходит, сцена идёт с одной основной). Видео
    /// этот случай сценарием не обещает.
    #[error(
        "video_budget: flip_front вместе с dual_cam = true проверяется только у RAW-сцены. Включите --raw-scene on или \
         уберите одно из двух"
    )]
    DualCamFlipInVideo,
}

/// План, как его исполняет сцена: только нужное шагу записи и перечень пропущенного.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneRunPlan {
    /// Длина записи по часам телефона.
    pub duration: Duration,
    /// Пауза между «путь взведён» и нажатием `Record`.
    pub pre_record: Duration,
    /// Действия во время записи (после проверки — только зум, переворот и смена объектива).
    pub actions: Vec<BudgetAction>,
    /// Правила исполнения действий на этом плане.
    pub action_rules: ActionRules,
    /// Что в этом прогоне не измеряется и почему: уходит в строку результата как есть.
    pub skipped: Vec<SkippedItem>,
}

impl SceneRunPlan {
    /// Проверяет план для сцены. Первая найденная причина — в `Err`.
    pub fn of(plan: &VideoBudgetPlan, section: &RawSceneSection) -> Result<Self, ScenePlanError> {
        // Действия до записи проверяются тем же словарём. Управление кадром (3A) сцене разрешено (sim-05): исполнение
        // подтверждает срез состояния движка, который сцена снимает на каждом такте (`scene_measure_capture`), а
        // «измерение» действия — сама сцена: запись-вход в журнале с ключом кадра. Раздела 3A окна видеопути у сцены
        // по-прежнему нет (`SkippedSection::ThreeAWindow`). Пауза и фото без записи план отвергает раньше (`validate`).
        for action in plan.actions.iter().chain(&plan.actions_before_recording) {
            match action {
                BudgetAction::Zoom | BudgetAction::FlipFront | BudgetAction::LensTap | BudgetAction::LensPinch => {}
                BudgetAction::MeteringTap
                | BudgetAction::LockHold
                | BudgetAction::LockRelease
                | BudgetAction::EvShift
                | BudgetAction::EvReset
                | BudgetAction::ManualExposure
                | BudgetAction::AutoExposure
                | BudgetAction::WhitePhone
                | BudgetAction::WhiteAuto
                | BudgetAction::WhiteManual => {}
                BudgetAction::PauseResume => return Err(ScenePlanError::PauseButtonHidden),
                BudgetAction::Still => return Err(ScenePlanError::StillButtonHidden),
            }
        }
        Ok(Self {
            duration: plan.duration(),
            pre_record: plan.pre_record(),
            actions: plan.actions.clone(),
            action_rules: ActionRules {
                front_hold: if plan.dual_cam {
                    second_camera_absence_hold(section)
                } else {
                    FRONT_HOLD
                },
                neighbour: neighbour_during_scene(plan, section),
            },
            skipped: skipped_by_plan(plan),
        })
    }
}

/// Сколько держать фронтальную в Dual-Cam: дольше срока, после которого рекордер считает вторую камеру ушедшей.
/// Короче — она вернулась бы раньше срока, и уход остался бы непроверенным.
fn second_camera_absence_hold(section: &RawSceneSection) -> Duration {
    section.recorder.stream_resume_timeout() + FRONT_HOLD
}

/// Какой обязана быть соседняя камера в сцене на частоте плана: правило то же, что у службы сцены.
fn neighbour_during_scene(plan: &VideoBudgetPlan, section: &RawSceneSection) -> NeighbourCamera {
    let warm_up_to = section.warm_neighbour_up_to_fps.frames_per_second();
    if u32::from(plan.fps) > warm_up_to {
        NeighbourCamera::Cold
    } else {
        NeighbourCamera::Warm
    }
}

/// Части, которых у сцены нет, плюс маска подавления, если её просил план.
fn skipped_by_plan(plan: &VideoBudgetPlan) -> Vec<SkippedItem> {
    let mut skipped = vec![
        SkippedItem::not_applicable(
            SkippedSection::VideoPathTimingWindow,
            "сцена идёт без кодера и файла: окно замера видеопути и бюджет GPU на кадр не берутся",
        ),
        SkippedItem::not_applicable(
            SkippedSection::ThreeAWindow,
            "раздел 3A снимается окном видеопути; в режиме сцены его нет",
        ),
        SkippedItem::not_applicable(
            SkippedSection::StabilizerAndDenoiserWindows,
            "счётчики стабилизатора и шумодава берутся окном видеопути; в режиме сцены окна нет",
        ),
    ];
    if !plan.gpu_work_suppression.is_empty() {
        skipped.push(SkippedItem::not_applicable(
            SkippedSection::GpuWorkSuppression,
            "маска подавления работ GPU из плана не применялась: сцену снимают при обычной работе рендера",
        ));
    }
    skipped
}

#[cfg(test)]
#[path = "raw_scene_plan_tests.rs"]
mod tests;
