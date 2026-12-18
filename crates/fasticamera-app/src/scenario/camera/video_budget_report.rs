//! Отчёт сценария `video-budget`: что измерено за ОДНУ запись и сколько кадров потеряно.
//!
//! Отчёт собирается чистой функцией [`build_report`] из итога шага записи ([`RecordingMeasurement`]), ролика,
//! тепла и записей шагов, поэтому все числа проверяются юнит-тестом на искусственных данных. Вердикт (нарушения)
//! считает `video_budget_verdict` по готовому отчёту.
//!
//! Правила формы: длительности в миллисекундах, округлены до сотых; нулевые и пустые поля не пишутся.
//!
//! # Что значат производные числа
//! * `loops_per_s`, `video_steps_per_s` — итерации потока рендера и шаги видео окна, делённые на время окна
//!   ПО ЧАСАМ ТЕЛЕФОНА (от подтверждения окна до нажатия стопа). Сводки рендер пересчитывает раз в ~250 мс, поэтому
//!   снимок до стопа отстаёт от «сейчас» не больше чем на это время, а в `window_ms` счёт идёт до нажатия стопа:
//!   на минутной записи погрешность не больше 0,4 %.
//! * бюджет GPU: `gpu_per_frame_p95_upper_bound_ms` — СУММА p95 шага видео и p95 кадра экрана. Сумма перцентилей
//!   не равна перцентилю суммы, она всегда не меньше его: это верхняя оценка, и подпись в имени поля это говорит.

use android_shell::encoder_experiment::{EncoderExperiment, EncoderMuxerWrite};
use android_shell::encoder_operating_rate::EncoderOperatingRate;
use render_loop::config::LateLatchMode;
use render_loop::viewfinder::SuppressibleGpuWork;
use serde::Serialize;

use super::video_budget_denoiser::DenoiserReport;
use super::video_budget_measurement::{ActionRecord, RecordingLosses, RecordingMeasurement, RepeatedFrames};
use super::video_budget_sensor_rate::recording_sensor_fps;
use super::video_budget_stabilizer::StabilizerReport;
use super::video_budget_timing_report::{TimingReport, suppressed_work};
use super::video_render_integrity::{EncoderLossView, RecordingStartView};
use super::video_ui_smoke_clips::ClipRecord;
use super::video_ui_smoke_report::VideoUiStepRecord;
use super::viewfinder_metrics::round2;
use crate::power_measurement::ThermalSnapshot;
use crate::video_budget_config::VideoBudgetPlan;

/// Название вида отчёта (по нему скрипты узнают отчёт).
pub const REPORT_KIND: &str = "video_budget";

/// Сколько символов свободного текста (причина шага, подробность действия, ошибка тепла) оставляем в отчёте.
/// Отчёт ограничен по размеру (`MAX_PARTED_JSON_BYTES`), а нарушения дублируются в `error` итога: без предела одна
/// длинная причина драйвера вытеснила бы все числа замера сообщением «не помещается».
pub const MAX_TEXT_CHARS: usize = 400;

/// Обрезает свободный текст до [`MAX_TEXT_CHARS`] символов (по границам символов, с многоточием).
pub fn clip_text(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT_CHARS {
        return text.to_owned();
    }
    let kept: String = text.chars().take(MAX_TEXT_CHARS).collect();
    format!("{kept}…")
}

/// Что действовало во время записи (по наблюдению, а не по плану).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppliedReport {
    /// Какие работы GPU были подавлены по статусу рендера перед стопом.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gpu_work_suppression: Vec<SuppressibleGpuWork>,
    /// Статус рендера подтвердил маску, которую просил план (`false` — состояние не действовало, числа нечестные).
    pub suppression_confirmed: bool,
    pub late_latch: LateLatchMode,
    /// Рабочая частота видеокодера (`KEY_OPERATING_RATE`) в процентах от частоты файла, `100` — равна частоте файла
    /// (параметр запуска `--encoder-operating-rate-percent`). Пишется всегда: прогон A/B без этого числа не сверить.
    pub encoder_operating_rate_percent: u32,
    /// Заказанный максимум B-кадров кодера (`KEY_MAX_B_FRAMES`, параметр запуска `--encoder-max-b-frames`); поля нет —
    /// ключ в формат не клали и решал драйвер. `0` в отчёте — явный запрет, не «не задано».
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder_max_b_frames: Option<u32>,
    /// Как писались пакеты в `MediaMuxer` (параметр запуска `--encoder-muxer-write`). Пишется всегда: сравнение A/B
    /// `inline` и `decoupled` без этого поля не сверить.
    pub encoder_muxer_write: EncoderMuxerWrite,
}

/// Сама запись: сколько шла, что делали.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordingReport {
    /// Сколько шла запись по часам телефона, мс.
    pub recorded_ms: u64,
    /// Сколько шло окно замера (до нажатия стопа), мс.
    pub window_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_fps: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ActionRecord>,
}

/// Потери за эту запись.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LossesReport {
    /// Разность счётчиков рендера между нажатием `Record` и сохранением файла (ненулевые).
    #[serde(flatten)]
    pub counters: RecordingLosses,
    /// Сколько кадров потеряно за запись (сумма причин, см. `RecordingLosses`).
    pub frames_lost: u64,
    /// Повторённые кадры файла: заполнители скрытых кадров, вторая запись кадра фронталки, удержанные кадры
    /// переоткрытия (одна группа; у владельцев-счётчиков эти числа не дублируются). Нет повторов — группы нет.
    #[serde(skip_serializing_if = "RepeatedFrames::is_empty")]
    pub repeated_frames: RepeatedFrames,
    /// Сбои без числа кадров (хвост стопа, часы, утёкшие кольца).
    #[serde(skip_serializing_if = "is_zero")]
    pub faults: u64,
    /// Итог старта этой записи по версии рендера.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_start: Option<RecordingStartView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_encoder_loss: Option<EncoderLossView>,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

/// Производные числа окна.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DerivedReport {
    pub recorded_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loops_per_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_steps_per_s: Option<f64>,
    /// Частота кадров сенсора ЗА ЗАПИСЬ, к/с: кадры сенсора записи (файл без повторов плюс потери) к окну записи по
    /// меткам сенсора без пауз (`video_budget_sensor_rate`). Пауза, прогрев и потери рендера её не снижают.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensor_fps: Option<f64>,
    /// Частота потока камеры по меткам сенсора за ВСЮ сессию потока (метрика движка `measured_frames_per_second`):
    /// не частота записи, оставлена для сверки со сценариями вне записи.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_fps: Option<f64>,
}

/// Бюджет GPU на кадр.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BudgetReport {
    /// Частота файла по плану, к/с.
    pub target_fps: u32,
    pub frame_period_ms: f64,
    pub fraction: f64,
    /// `frame_period_ms * fraction`.
    pub budget_ms: f64,
    /// p95 шага видео на GPU (`step_total`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_video_step_p95_ms: Option<f64>,
    /// p95 кадра экрана на GPU (`frame_total`); нет выборок — экран не рисовался (подавлен или закрыт).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_display_frame_p95_ms: Option<f64>,
    /// СУММА p95 шага видео и p95 кадра экрана (верхняя оценка: перцентиль суммы не больше суммы перцентилей).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_per_frame_p95_upper_bound_ms: Option<f64>,
    /// Верхняя оценка выше бюджета. `None` — GPU шага не замерен, судить нечем.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub over_budget: Option<bool>,
}

/// Тепло на старте и на конце.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HeatReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<ThermalSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<ThermalSnapshot>,
}

/// Отчёт сценария.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoBudgetReport {
    pub kind: &'static str,
    /// План как приняла приложение.
    pub plan: VideoBudgetPlan,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<AppliedReport>,
    /// Ролик и ожидания к нему: по ним скрипт проверяет файл.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<ClipRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording: Option<RecordingReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub losses: Option<LossesReport>,
    /// Счётчики стабилизатора за окно записи (снимки на нажатии `Record`, перед `Stop`, на сохранении файла и их
    /// разности): по ним ПК-скрипт сверяет журнал слоя `stabilization` с прежней диагностикой.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stabilizer: Option<StabilizerReport>,
    /// Счётчики шумодава, плана зума и параметров кадра за окно записи (тот же вид, что у `stabilizer`): по ним
    /// ПК-скрипт сверяет журнал слоя шумодава и записи `zoom_plan_changed`/`processing_params` с прежней диагностикой.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denoiser: Option<DenoiserReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<TimingReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub derived: Option<DerivedReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetReport>,
    pub heat: HeatReport,
    /// Видеофайлы, появившиеся за прогон (по журналу записи): по ним скрипт убирает за сценарием.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recorded_uris: Vec<String>,
    /// Фото из записи, появившиеся за прогон.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub still_uris: Vec<String>,
    pub steps: Vec<VideoUiStepRecord>,
    #[serde(skip_serializing_if = "is_zero")]
    pub input_refusals: u64,
    /// Замечания, которые не делают прогон проваленным (например, маска не подтвердилась в `measure_only`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Нарушения: пусто — прогон пройден.
    pub violations: Vec<String>,
}

/// Всё, что нужно для отчёта.
pub struct ReportInput {
    pub plan: VideoBudgetPlan,
    /// `None` — запись не дошла до сохранения файла.
    pub measurement: Option<RecordingMeasurement>,
    pub clip: Option<ClipRecord>,
    pub steps: Vec<VideoUiStepRecord>,
    pub heat_start: Option<ThermalSnapshot>,
    pub heat_end: Option<ThermalSnapshot>,
    pub recorded_uris: Vec<String>,
    pub still_uris: Vec<String>,
    pub input_refusals: u64,
    /// Рабочая частота видеокодера, назначенная при запуске (оболочка применила её при открытии сессии кодера).
    pub encoder_operating_rate: EncoderOperatingRate,
    /// Переключатели кодера, назначенные при запуске (B-кадры, способ записи пакетов в муксер).
    pub encoder_experiment: EncoderExperiment,
    /// Причина раннего завершения (шаг провален, рендер пропал).
    pub early_error: Option<String>,
}

/// Время окна в секундах; `None`, если окно не длилось (деление на ноль не выдаёт бесконечность).
fn window_seconds(window_ms: u64) -> Option<f64> {
    (window_ms > 0).then(|| window_ms as f64 / 1_000.0)
}

fn per_second(count: u64, window_ms: u64) -> Option<f64> {
    window_seconds(window_ms).map(|seconds| round2(count as f64 / seconds))
}

/// Бюджет по плану и сводкам окна.
fn budget_of(plan: &VideoBudgetPlan, clip: Option<&ClipRecord>, timing: &TimingReport) -> Option<BudgetReport> {
    let clip = clip?;
    // Частота файла: план формата, а при Dual-Cam — потолок файла.
    let target_fps = clip
        .expect
        .max_fps
        .map_or(clip.expect.fps, |ceiling| clip.expect.fps.min(ceiling));
    if target_fps == 0 {
        return None;
    }
    let frame_period_ms = 1_000.0 / f64::from(target_fps);
    let budget_ms = frame_period_ms * plan.gpu_budget_fraction;
    let video_step = timing.video_step_gpu.step_total.as_ref().map(|stats| stats.p95_ms);
    let display_frame = timing.display_frame_gpu.frame_total.as_ref().map(|stats| stats.p95_ms);
    // Шага нет — судить нечем. Кадра экрана нет — экран не рисовался (подавлен), и его вклад честно ноль.
    let upper_bound = video_step.map(|step| round2(step + display_frame.unwrap_or(0.0)));
    Some(BudgetReport {
        target_fps,
        frame_period_ms: round2(frame_period_ms),
        fraction: plan.gpu_budget_fraction,
        budget_ms: round2(budget_ms),
        gpu_video_step_p95_ms: video_step,
        gpu_display_frame_p95_ms: display_frame,
        gpu_per_frame_p95_upper_bound_ms: upper_bound,
        over_budget: upper_bound.map(|bound| bound > budget_ms),
    })
}

/// Тепло с обрезанным текстом ошибки.
pub(super) fn clip_heat(heat: ThermalSnapshot) -> ThermalSnapshot {
    ThermalSnapshot {
        error: heat.error.map(|error| clip_text(&error)),
        ..heat
    }
}

/// Собирает отчёт и считает нарушения (`video_budget_verdict`).
pub fn build_report(input: ReportInput) -> VideoBudgetReport {
    let ReportInput {
        plan,
        measurement,
        clip,
        steps,
        heat_start,
        heat_end,
        recorded_uris,
        still_uris,
        input_refusals,
        encoder_operating_rate,
        encoder_experiment,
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
    let heat_start = heat_start.map(clip_heat);
    let heat_end = heat_end.map(clip_heat);
    let timing = measurement.as_ref().map(|m| TimingReport::of(&m.timing_at_stop));
    let budget = timing
        .as_ref()
        .and_then(|timing| budget_of(&plan, clip.as_ref(), timing));
    let applied = measurement.as_ref().map(|m| AppliedReport {
        gpu_work_suppression: suppressed_work(m.gpu_work_suppression_at_stop),
        suppression_confirmed: m.suppression_confirmed,
        late_latch: m.late_latch,
        encoder_operating_rate_percent: encoder_operating_rate.percent(),
        encoder_max_b_frames: encoder_experiment.max_b_frames.requested_limit(),
        encoder_muxer_write: encoder_experiment.muxer_write,
    });
    let recording = measurement.as_ref().map(|m| RecordingReport {
        recorded_ms: m.recorded_ms,
        window_ms: m.window_ms,
        stream_fps: m.stream_fps,
        actions: m
            .actions
            .iter()
            .map(|action| ActionRecord {
                detail: clip_text(&action.detail),
                ..action.clone()
            })
            .collect(),
    });
    let losses = measurement.as_ref().map(|m| {
        let counters = RecordingLosses::between(&m.integrity_before, &m.integrity_after);
        LossesReport {
            frames_lost: counters.frames_lost(),
            repeated_frames: RepeatedFrames::of(&counters),
            faults: counters.faults(),
            recording_start: m.integrity_after.recording_start,
            last_encoder_loss: m.integrity_after.last_encoder_loss.clone(),
            counters,
        }
    });
    let stabilizer = measurement.as_ref().map(|m| StabilizerReport::of(&m.stabilizer));
    let denoiser = measurement.as_ref().map(|m| DenoiserReport::of(&m.denoiser));
    let derived = measurement.as_ref().map(|m| DerivedReport {
        recorded_s: round2(m.recorded_ms as f64 / 1_000.0),
        loops_per_s: per_second(m.timing_at_stop.window.iterations, m.window_ms),
        video_steps_per_s: per_second(m.timing_at_stop.video_step_cpu.steps_submitted, m.window_ms),
        sensor_fps: recording_sensor_fps(&m.integrity_before, &m.integrity_after).map(round2),
        session_fps: m.session_fps.map(round2),
    });
    let warnings = measurement
        .map(|m| m.warnings.iter().map(|warning| clip_text(warning)).collect())
        .unwrap_or_default();
    let mut report = VideoBudgetReport {
        kind: REPORT_KIND,
        plan,
        applied,
        clip,
        recording,
        losses,
        stabilizer,
        denoiser,
        timing,
        derived,
        budget,
        heat: HeatReport {
            start: heat_start,
            end: heat_end,
        },
        recorded_uris,
        still_uris,
        steps,
        input_refusals,
        warnings,
        violations: Vec::new(),
    };
    report.violations = super::video_budget_verdict::violations_of(&report, early_error.as_deref());
    report
}

#[cfg(test)]
#[path = "video_budget_report_tests.rs"]
mod tests;
