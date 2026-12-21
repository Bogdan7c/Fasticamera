//! Отчёт сценария `video-budget` в режиме RAW-сцены (вид `raw_scene`): что за сцена снята, как кончилась, что в ней
//! потеряно и сколько это стоило.
//!
//! Отчёт собирается чистой функцией [`build_report`] из фактов шага записи, результата чтения сцены, разности живых
//! счётчиков и тепла, поэтому все числа проверяются юнит-тестом на искусственных данных. Вердикт (нарушения) считает
//! `raw_scene_verdict` по готовому отчёту. Одна строка результата на стороне ПК собирается из этого отчёта
//! (`scripts/smoke_checks_raw_scene.py`, строка `RAW_SCENE_ROW`).
//!
//! Правило честности: то, что в этом прогоне не измерено (неприменимо к сцене или недоступно сценарию), названо в
//! `skipped` и `cost.not_captured` с причиной. Нулей вместо «не измерено» в отчёте нет.

use raw_series::scene::SensorKind;
use serde::Serialize;

use super::raw_scene_cost::{CostCapture, FullResultCost, HubLockCost, uncaptured_costs};
use super::raw_scene_findings::{SceneFindings, SceneRead, SensorFacts};
use super::raw_scene_plan::SkippedItem;
use super::raw_scene_record::{SceneRunFacts, StopOrigin};
use super::raw_scene_recorder_cost::RecorderCostReport;
use super::raw_scene_watch::NewScene;
use super::video_budget_measurement::ActionRecord;
use super::video_budget_report::{HeatReport, clip_heat, clip_text};
use super::video_ui_smoke_report::VideoUiStepRecord;
use crate::input_journal::scene_check::SceneInputsFindings;
use crate::power_measurement::ThermalSnapshot;
use crate::scene_recording::SceneClosingReport;
use crate::video_budget_config::VideoBudgetPlan;

/// Название вида отчёта (по нему скрипты узнают отчёт).
pub const REPORT_KIND: &str = "raw_scene";

/// Сколько предупреждений читателя формата оставляем в отчёте (их текст попадает и в нарушения).
const MAX_READER_WARNINGS: usize = 5;

/// Что сценарий нашёл в каталоге сцен после прогона.
#[derive(Debug, Clone, PartialEq)]
pub enum SceneLookup {
    /// Новой папки нет.
    NotFound,
    /// Новых папок несколько: ни одну нельзя назвать своей.
    Ambiguous(Vec<String>),
    /// Каталог сцен прочитать не удалось.
    CatalogUnreadable(String),
    /// Одна новая папка и итог её чтения.
    Found { scene: NewScene, read: SceneRead },
}

/// Какая сцена и закрыта ли она. Скрипт удаляет сцену с телефона ТОЛЬКО при `closed == true`: идущую или
/// оборванную сцену он не трогает.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneIdentity {
    /// Имя каталога сцены; `None` — сцену назвать нельзя (папки нет или их несколько).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Полный путь каталога на накопителе телефона.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// Сцена закрыта (манифест называет причину конца) и прочитана целиком.
    pub closed: bool,
    /// Почему сцена не названа или не закрыта.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_closed_reason: Option<String>,
}

/// Сама запись: сколько держали, кто остановил, что делали.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneRecordingReport {
    /// Сколько запись шла по часам телефона, мс.
    pub recorded_ms: u64,
    /// Кто остановил сцену; `None` — запись не дошла до остановки.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<StopOrigin>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ActionRecord>,
}

/// Цена записи сцены.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneCostReport {
    /// Копирование полных ответов камеры; `None` — движка камеры не было на одном из снимков.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_result: Option<FullResultCost>,
    /// Замок хаба основного потока кадров; `None` — потока на одном из снимков не было.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_locks: Option<HubLockCost>,
    /// Замок хаба потока второй камеры; нет ключа — второй камеры в сцене не было.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_locks_secondary: Option<HubLockCost>,
    /// Цена рекордера (фазы стадий, счёт датчиков); нет ключа — итога закрытия сцены у сценария нет (см.
    /// `not_captured`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorder: Option<RecorderCostReport>,
    /// Частота показаний датчика направления (гравитация), Гц: по ней видно, поспевает ли поворот экрана.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation_rate_hz: Option<f64>,
    /// Что цены в этом прогоне не получено и почему (пусто — получено всё).
    pub not_captured: Vec<SkippedItem>,
}

/// Отчёт сценария.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RawSceneReport {
    pub kind: &'static str,
    /// План как приняла приложение.
    pub plan: VideoBudgetPlan,
    pub scene: SceneIdentity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording: Option<SceneRecordingReport>,
    /// Факты закрытой сцены; `None` — сцена не закрыта или не найдена.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub findings: Option<SceneFindings>,
    /// Что сцена говорит о входах для порта (sim-05); `None` — сцена не закрыта или читатель входов её не открыл
    /// (причина в `warnings`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<SceneInputsFindings>,
    /// Почему читатель входов не открыл закрытую сцену: для порта это дефект (в приёмке — нарушение).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs_error: Option<String>,
    pub cost: SceneCostReport,
    /// Части замера, которых в режиме сцены нет.
    pub skipped: Vec<SkippedItem>,
    pub heat: HeatReport,
    pub steps: Vec<VideoUiStepRecord>,
    #[serde(skip_serializing_if = "is_zero")]
    pub input_refusals: u64,
    /// Замечания, которые не делают прогон проваленным.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Нарушения: пусто — прогон пройден.
    pub violations: Vec<String>,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

/// Всё, что нужно для отчёта.
pub struct ReportInput {
    pub plan: VideoBudgetPlan,
    /// Пропущенные части, названные планом сцены.
    pub skipped: Vec<SkippedItem>,
    /// Факты шага записи; `None` — шаг не дошёл даже до слота.
    pub facts: Option<SceneRunFacts>,
    pub lookup: SceneLookup,
    /// Проверка входов закрытой сцены: `Err` — читатель входов сцену не открыл (причина идёт в замечания).
    pub inputs: Option<Result<SceneInputsFindings, String>>,
    pub full_result: Option<FullResultCost>,
    pub hub_locks: Option<HubLockCost>,
    /// Замок хаба второй камеры за то же окно; `None` — второй камеры в сцене не было.
    pub hub_locks_secondary: Option<HubLockCost>,
    /// Итог закрытия сцены от службы сцены; `None` — его нет (сцена не началась, закрыта не службой, не найдена).
    pub closing: Option<SceneClosingReport>,
    pub steps: Vec<VideoUiStepRecord>,
    pub heat_start: Option<ThermalSnapshot>,
    pub heat_end: Option<ThermalSnapshot>,
    pub input_refusals: u64,
    /// Причина раннего завершения (шаг провален, рендер пропал).
    pub early_error: Option<String>,
}

/// Кто назван сценой и закрыта ли она.
fn identity_of(lookup: &SceneLookup) -> (SceneIdentity, Option<SceneFindings>) {
    match lookup {
        SceneLookup::NotFound => (
            SceneIdentity {
                name: None,
                directory: None,
                closed: false,
                not_closed_reason: Some("новой папки сцены в каталоге нет".to_owned()),
            },
            None,
        ),
        SceneLookup::CatalogUnreadable(reason) => (
            SceneIdentity {
                name: None,
                directory: None,
                closed: false,
                not_closed_reason: Some(clip_text(reason)),
            },
            None,
        ),
        SceneLookup::Ambiguous(names) => (
            SceneIdentity {
                name: None,
                directory: None,
                closed: false,
                not_closed_reason: Some(format!(
                    "новых папок несколько ({}): какая снята этим прогоном — неизвестно",
                    names.join(", ")
                )),
            },
            None,
        ),
        SceneLookup::Found { scene, read } => {
            let (closed, reason, findings) = match read {
                SceneRead::Closed(findings) => (true, None, Some(bounded(findings))),
                SceneRead::NotClosed { reason } => (false, Some(clip_text(reason)), None),
            };
            (
                SceneIdentity {
                    name: Some(scene.name.clone()),
                    directory: Some(scene.directory.display().to_string()),
                    closed,
                    not_closed_reason: reason,
                },
                findings,
            )
        }
    }
}

/// Свободный текст фактов сцены ограничен: он попадает в нарушения и в строку результата (предел 32 КиБ).
fn bounded(findings: &SceneFindings) -> SceneFindings {
    let mut bounded = findings.clone();
    bounded.ending.detail = bounded.ending.detail.map(|detail| clip_text(&detail));
    let total = bounded.reader_warnings.len();
    bounded.reader_warnings.truncate(MAX_READER_WARNINGS);
    bounded.reader_warnings = bounded
        .reader_warnings
        .iter()
        .map(|warning| clip_text(warning))
        .collect();
    if total > MAX_READER_WARNINGS {
        bounded.reader_warnings.push(format!(
            "…и ещё {} предупреждений читателя",
            total - MAX_READER_WARNINGS
        ));
    }
    bounded
}

/// Частота датчика направления (гравитация) из фактов сцены.
fn orientation_rate_hz(sensors: &[SensorFacts]) -> Option<f64> {
    sensors
        .iter()
        .find(|sensor| sensor.kind == SensorKind::Gravity)
        .and_then(|sensor| sensor.rate_hz)
}

/// Собирает отчёт и считает нарушения (`raw_scene_verdict`).
pub fn build_report(input: ReportInput) -> RawSceneReport {
    let ReportInput {
        plan,
        skipped,
        facts,
        lookup,
        inputs,
        full_result,
        hub_locks,
        hub_locks_secondary,
        closing,
        steps,
        heat_start,
        heat_end,
        input_refusals,
        early_error,
    } = input;
    // Свободный текст ограничиваем ДО сборки: нарушения строятся из него же.
    let steps: Vec<VideoUiStepRecord> = steps
        .into_iter()
        .map(|step| VideoUiStepRecord {
            detail: clip_text(&step.detail),
            ..step
        })
        .collect();
    let early_error = early_error.map(|error| clip_text(&error));
    let (scene, findings) = identity_of(&lookup);
    let mut warnings: Vec<String> = Vec::new();
    let recording = facts.map(|facts| {
        warnings.extend(facts.warnings.iter().map(|warning| clip_text(warning)));
        SceneRecordingReport {
            recorded_ms: facts.recorded_ms,
            stop: facts.stop,
            actions: facts
                .actions
                .into_iter()
                .map(|action| ActionRecord {
                    detail: clip_text(&action.detail),
                    ..action
                })
                .collect(),
        }
    });
    if full_result.is_none() {
        warnings.push("счётчики копий полного ответа камеры недоступны: движка камеры не было на снимке".to_owned());
    }
    let recorder = closing.as_ref().and_then(RecorderCostReport::of);
    if closing.is_some() && recorder.is_none() {
        warnings.push("рекордер сцены потерян при закрытии: цены стадий и счёта датчиков нет".to_owned());
    }
    let cost = SceneCostReport {
        full_result,
        hub_locks,
        hub_locks_secondary,
        orientation_rate_hz: findings.as_ref().and_then(|found| orientation_rate_hz(&found.sensors)),
        not_captured: uncaptured_costs(CostCapture {
            recorder_closing: recorder.is_some(),
            scene_read: findings.is_some(),
        }),
        recorder,
    };
    let (inputs, inputs_error) = match inputs {
        Some(Ok(found)) => (Some(found), None),
        Some(Err(reason)) => (None, Some(clip_text(&reason))),
        None => (None, None),
    };
    let mut report = RawSceneReport {
        kind: REPORT_KIND,
        plan,
        scene,
        recording,
        findings,
        inputs,
        inputs_error,
        cost,
        skipped,
        heat: HeatReport {
            start: heat_start.map(clip_heat),
            end: heat_end.map(clip_heat),
        },
        steps,
        input_refusals,
        warnings,
        violations: Vec::new(),
    };
    report.violations = super::raw_scene_verdict::violations_of(&report, early_error.as_deref());
    report
}

#[cfg(test)]
#[path = "raw_scene_report_tests.rs"]
mod tests;
