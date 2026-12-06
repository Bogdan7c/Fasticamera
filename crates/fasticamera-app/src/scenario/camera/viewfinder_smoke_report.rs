//! Отчёт и вердикт сценария `viewfinder` (сессия 07): продуктовый видоискатель с ISP за минуту.
//!
//! Правила вердикта ([`evaluate_viewfinder`]) — по плану 07 («Тесты», телефон):
//! 1. запуск и поток без отказа камеры/рендера;
//! 2. частота сенсора по `SENSOR_TIMESTAMP` не ниже `min_sensor_fps`;
//! 3. ISP обрабатывает каждый кадр: «кадров через ISP в секунду» (плюс кадры брекетинга, возвращённые без
//!    ISP) = частоте сенсора, а «обработано минус скрыто на холодном старте белой» = «показано новых кадров»
//!    (оба — в пределах `frame_rate_tolerance`; «ровно один раз» с учётом скрытых и пропущенных кадров);
//! 4. время прохода ISP (`isp_dispatch`) и окно времени кадра (`frame_total`) замерены (иначе замер не
//!    работает). Сравнение p95 с целью `isp_dispatch_budget_ms` — только пометка в отчёте
//!    ([`IspDispatchTarget`]), не провал (решение 56): на Adreno время GPU растягивается частотой (DVFS)
//!    до бюджета кадра — так же «стоит» и тривиальная мозаика 05, поэтому мс GPU там не мера цены;
//! 5. ноль CPU-копий (ISP и поток RAW), ноль ошибок validation (если слой включён);
//! 6. параметры ISP разрешались, отказов нет, кадров без параметров и с неверной геометрией нет,
//!    ошибок записи ISP и компоновки нет;
//! 7. статистика кадра публиковалась не реже доли `min_statistics_publish_fraction` от ожидаемого при прореживании
//!    (обработанные кадры / `viewfinder.auto_exposure.statistics_every_n_frames`) — но только если на потоке
//!    рендера есть потребитель статистики (наш AE; с вендорским AE публикаций нет и проверка не применяется),
//!    белая взята у телефона, холодный старт кончился;
//!    вспомогательный поток 3A в сессии (иначе автоматика HAL молча мертва — решение 62);
//!    Потери кадров видоискателя считаются, а не прячутся: вытеснение (`superseded`) и переполнение
//!    джиттер-буфера (`jitter_overflow`) — в отчёте раздельно. Переполнений допустимо не больше
//!    дрейфа часов камеры против экрана ([`max_jitter_overflow_in_window`]), иначе буфер не справляется;
//! 8. задержка «сенсор → экран» замерена;
//! 9. видоискатель продуктовый (ISP, все стадии), цветовое пространство экрана известно (P3 или sRGB —
//!    пишется честно).
//!
//! «Не чёрный» и (по флагу) «нейтральная карта» судит скрипт по скриншотам стадии `viewfinder_live`.

use camera_android::companion_stream::CompanionStreamStatus;
use isp_vulkan::viewfinder::IspStageSet;
use render_loop::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
use render_loop::viewfinder::{
    ViewfinderDenoiseDiagnostics, ViewfinderDiagnostics, ViewfinderGpuTimes, ViewfinderPainter, ViewfinderStorage,
};
use serde::Serialize;
use serde_json::Value;

use super::detail::to_value;
use super::engine_watch::RunFailure;
use super::frame_statistics_report::{FrameStatisticsReport, publication_violations};
use super::look_report::LookReport;
use super::raw_stream_samples::LatencyReport;
use super::viewfinder_metrics::{GpuTimeMs, WindowDelta, color_space_name, ratio, round2};
use super::viewfinder_pacing_report::PacingWindowReport;
use super::viewfinder_session::SessionSummary;
use super::viewfinder_tuning_report::{AdpfReport, PresentTargetReport};
use super::white_balance_report::{
    WhiteBalanceReport, hidden_within_limit_violations, white_taken_from_phone_violations,
};
use crate::power_measurement::ThermalSnapshot;
use crate::scenario::render_metrics::ValidationReportPart;
use crate::viewfinder_scenario_config::ViewfinderSmokeConfig;

/// Время GPU видоискателя на конец замера (скользящие окна потока рендера).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct ViewfinderGpuTimesMs {
    pub isp_dispatch: Option<GpuTimeMs>,
    pub frame_isp_span: Option<GpuTimeMs>,
    pub compose: Option<GpuTimeMs>,
    pub frame_total: Option<GpuTimeMs>,
}

impl ViewfinderGpuTimesMs {
    pub fn of(times: &ViewfinderGpuTimes) -> Self {
        Self {
            isp_dispatch: GpuTimeMs::of_optional(times.isp_dispatch.as_ref()),
            frame_isp_span: GpuTimeMs::of_optional(times.frame_isp_span.as_ref()),
            compose: GpuTimeMs::of_optional(times.compose.as_ref()),
            frame_total: GpuTimeMs::of_optional(times.frame_total.as_ref()),
        }
    }
}

/// Что видоискатель рисует и куда.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ViewfinderLook {
    /// `isp` / `debug_mosaic`.
    pub painter: &'static str,
    /// Все стадии ISP включены (продукт).
    pub all_stages: bool,
    /// `display_p3` / `srgb` / `unknown`.
    pub display_color_space: &'static str,
    pub storage: Option<&'static str>,
    pub output_extent: Option<[u32; 2]>,
    /// Вид картинки и модель основы, как их показывал рендер в конце замера (14o): без этих полей отчёт сценария не
    /// говорит, что за картинку мы мерили. Сценарий `viewfinder` вида не ставит, поэтому вид замера здесь `product`.
    pub picture: LookReport,
}

impl ViewfinderLook {
    pub fn of(viewfinder: &ViewfinderDiagnostics) -> Self {
        Self {
            painter: match viewfinder.painter {
                ViewfinderPainter::Isp => "isp",
                ViewfinderPainter::DebugMosaic => "debug_mosaic",
            },
            all_stages: viewfinder.stages == IspStageSet::ALL,
            display_color_space: color_space_name(viewfinder.display_color_space),
            storage: viewfinder.storage.map(|storage| match storage {
                ViewfinderStorage::TenBitUnorm => "ten_bit_unorm",
                ViewfinderStorage::HalfFloat => "half_float",
            }),
            output_extent: viewfinder.output_extent.map(|extent| [extent.width, extent.height]),
            picture: LookReport::of(viewfinder, None),
        }
    }
}

/// Время прохода ISP против цели плана 07 — для отчёта, не для вердикта (решение 56).
///
/// На телефоне с DVFS (OnePlus 11, Adreno 740) время GPU — «работа при той частоте, которую выбрал
/// драйвер», а он растягивает работу до бюджета кадра. Поэтому превышение цели — повод посмотреть
/// таблицу тока (мА), а не провал. На ПК и устройствах без растяжения пометка остаётся полезной.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum IspDispatchTarget {
    /// p95 не больше цели.
    Within { target_ms: f64, p95_ms: f64 },
    /// p95 больше цели: пометка, сценарий не падает.
    AboveTarget { target_ms: f64, p95_ms: f64 },
    /// Замеров нет — это отдельное нарушение в [`evaluate_viewfinder`].
    NotMeasured { target_ms: f64 },
}

impl IspDispatchTarget {
    pub fn judge(config: &ViewfinderSmokeConfig, isp_dispatch: Option<GpuTimeMs>) -> Self {
        let target_ms = config.isp_dispatch_budget_ms;
        match isp_dispatch {
            None => Self::NotMeasured { target_ms },
            Some(time) if time.p95_ms > target_ms => Self::AboveTarget {
                target_ms,
                p95_ms: round2(time.p95_ms),
            },
            Some(time) => Self::Within {
                target_ms,
                p95_ms: round2(time.p95_ms),
            },
        }
    }
}

/// Сводка `viewfinder` для строки результата: наблюдение плюс пометка о цели прохода ISP.
pub fn viewfinder_summary(config: &ViewfinderSmokeConfig, observation: &ViewfinderSmokeObservation) -> Value {
    let mut summary = observation.summary();
    if let Value::Object(fields) = &mut summary {
        let target = IspDispatchTarget::judge(config, observation.gpu_time.isp_dispatch);
        fields.insert("isp_dispatch_target".to_owned(), to_value(&target));
    }
    summary
}

/// Компактный отчёт живого шумодава видоискателя (сессии 09, 10c) для `FASTICAMERA_DETAIL`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ViewfinderDenoiseReport {
    pub configured_mode: &'static str,
    pub effective_mode: &'static str,
    pub configured_alignment: &'static str,
    pub policy: String,
    pub strength: &'static str,
    pub policy_state: &'static str,
    pub vram_retained_in_bypass: bool,
    pub frames_bypassed_auto_daylight: u64,
    pub frames_bypassed_burst: u64,
    pub last_iso: Option<u32>,
    pub last_shadow_fraction: Option<f32>,
    pub denoise_gpu_bytes: u64,
    pub alignment_gpu_bytes: u64,
    pub frames_folded: u64,
    pub frames_restarted: u64,
    pub frames_bypassed_no_noise: u64,
    pub frames_motion_unavailable: u64,
    pub keyframe_promotions: u64,
    pub translation_fallbacks: u64,
    pub soft_rebases: u64,
    pub gpu_fallback_resets: u64,
    pub last_reset_cause: Option<String>,
    pub gpu_time: Option<GpuTimeMs>,
    pub alignment_time: Option<GpuTimeMs>,
}

impl ViewfinderDenoiseReport {
    pub fn of(diag: &ViewfinderDenoiseDiagnostics) -> Self {
        use denoise_model::ViewfinderPolicyState;
        use render_loop::config::ViewfinderDenoisePolicy;

        let mode_name = |mode: ViewfinderDenoiseMode| match mode {
            ViewfinderDenoiseMode::Off => "off",
            ViewfinderDenoiseMode::Bilateral5x5 => "bilateral_5x5",
            ViewfinderDenoiseMode::ChromaOnlyHalfRes => "chroma_only_half_res",
            ViewfinderDenoiseMode::Bilateral3x3 => "bilateral_3x3",
            ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3 => "chroma_only_half_res_3x3",
        };
        let align_name = |alignment: ViewfinderDenoiseAlignment| match alignment {
            ViewfinderDenoiseAlignment::GyroAndImage => "gyro_and_image",
            ViewfinderDenoiseAlignment::GyroOnly => "gyro_only",
        };
        let policy_name = match diag.policy {
            ViewfinderDenoisePolicy::Auto { preset } => format!("auto:{preset:?}").to_lowercase(),
            ViewfinderDenoisePolicy::Manual { .. } => "manual".to_owned(),
        };
        let state_name = match diag.policy_state {
            ViewfinderPolicyState::Active => "active",
            ViewfinderPolicyState::DaylightBypass => "daylight_bypass",
            ViewfinderPolicyState::BurstBypass => "burst_bypass",
            ViewfinderPolicyState::ManualOff => "manual_off",
        };
        Self {
            configured_mode: mode_name(diag.configured_mode),
            effective_mode: mode_name(diag.effective_mode),
            configured_alignment: align_name(diag.configured_alignment),
            policy: policy_name,
            strength: diag.strength.as_str(),
            policy_state: state_name,
            vram_retained_in_bypass: diag.vram_retained_in_bypass,
            frames_bypassed_auto_daylight: diag.frames_bypassed_auto_daylight,
            frames_bypassed_burst: diag.frames_bypassed_burst,
            last_iso: diag.last_iso,
            last_shadow_fraction: diag.last_shadow_fraction,
            denoise_gpu_bytes: diag.denoise_gpu_bytes,
            alignment_gpu_bytes: diag.alignment_gpu_bytes,
            frames_folded: diag.frames_folded,
            frames_restarted: diag.frames_restarted,
            frames_bypassed_no_noise: diag.frames_bypassed_no_noise,
            frames_motion_unavailable: diag.frames_motion_unavailable,
            keyframe_promotions: diag.keyframe_promotions,
            translation_fallbacks: diag.translation_fallbacks,
            soft_rebases: diag.soft_rebases,
            gpu_fallback_resets: diag.gpu_fallback_resets,
            last_reset_cause: diag.last_reset_cause.map(|cause| format!("{cause:?}")),
            gpu_time: GpuTimeMs::of_optional(diag.gpu_time.as_ref()),
            alignment_time: GpuTimeMs::of_optional(diag.alignment_time.as_ref()),
        }
    }
}

/// Наблюдения прогона `viewfinder`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ViewfinderSmokeObservation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<RunFailure>,
    pub session: SessionSummary,
    pub sensor_fps: Option<f64>,
    pub window: WindowDelta,
    /// Подача кадров видоискателя за замер: потери (вытеснение и переполнение буфера отдельно),
    /// повторы, доля кадров, показанных ровно один раз.
    pub pacing: PacingWindowReport,
    pub gpu_time: ViewfinderGpuTimesMs,
    pub look: Option<ViewfinderLook>,
    pub validation: Option<ValidationReportPart>,
    pub latency: LatencyReport,
    /// Выбор линии кадра, оценка стоимости кадра и время кадра на GPU (`None` — снимка рендера не было).
    pub present_target: Option<PresentTargetReport>,
    /// ADPF на конец замера (`None` — снимка рендера не было).
    pub adpf: Option<AdpfReport>,
    /// Ожидание картинки swapchain и CPU «захват → сабмит» (окна линии кадра).
    pub acquire_wait: Option<GpuTimeMs>,
    pub latch_to_submit: Option<GpuTimeMs>,
    pub thermal_start: ThermalSnapshot,
    pub thermal_end: ThermalSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_isp_failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_params_failure: Option<String>,
    /// Наш AWB на конец замера (`None` — снимка видоискателя не было).
    pub white_balance: Option<WhiteBalanceReport>,
    /// Расписание статистики кадра на конец замера; `None` — потребителей статистики на потоке рендера нет
    /// (вендорский AE): публикаций ждать не нужно.
    pub frame_statistics: Option<FrameStatisticsReport>,
    /// Телеметрия продуктового шумодава видоискателя (сессия 09, попадает в `detail_items`).
    pub denoise: Option<ViewfinderDenoiseReport>,
    /// Вспомогательный поток 3A последней сессии камеры (решение 62).
    pub companion: CompanionStreamStatus,
}

/// Расхождение двух величин относительно опорной (`None` — опорная нулевая).
fn relative_gap(value: f64, reference: f64) -> Option<f64> {
    ratio((value - reference).abs(), reference)
}

/// Как судить переполнения джиттер-буфера видоискателя.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JitterOverflowJudgement {
    /// Сверх дрейфа часов — провал (сценарии без касаний: `viewfinder`, `glass`).
    BudgetIsViolation,
    /// Только число в отчёте, без провала (решение 105).
    ReportOnly,
}

/// Вердикт: список нарушений (пустой — прошёл). Переполнения буфера сверх дрейфа часов — провал.
pub fn evaluate_viewfinder(config: &ViewfinderSmokeConfig, observation: &ViewfinderSmokeObservation) -> Vec<String> {
    evaluate_viewfinder_with(config, observation, JitterOverflowJudgement::BudgetIsViolation)
}

/// Вердикт видоискателя под плотными касаниями (сценарий `screen`, 2 касания в секунду): всё то же, кроме
/// порога переполнений джиттер-буфера — их число остаётся в отчёте (`pacing.jitter_overflow`), но не провал.
///
/// Решение 105 (12b): под касаниями итерации потока рендера иногда длиннее периода (в пойманном случае три
/// подряд по 18–24 мс: сбор слота 6,7 мс, затем ожидание при отправке кадра 13 и 16,5 мс; запись UI под жестами
/// 2–6 мс), опрос камеры опаздывает на такт, и буфер по замыслу выпускает кадр камеры, а не копит задержку:
/// 0–5 за 12 с в release, 4–19 в debug. Удешевление потока рендера — сессия 16a; до неё порог здесь мерил бы
/// известную нагрузку, а не поломку.
pub fn evaluate_viewfinder_under_touch_load(
    config: &ViewfinderSmokeConfig,
    observation: &ViewfinderSmokeObservation,
) -> Vec<String> {
    evaluate_viewfinder_with(config, observation, JitterOverflowJudgement::ReportOnly)
}

fn evaluate_viewfinder_with(
    config: &ViewfinderSmokeConfig,
    observation: &ViewfinderSmokeObservation,
    jitter_overflow: JitterOverflowJudgement,
) -> Vec<String> {
    if let Some(failure) = &observation.failure {
        return vec![failure.describe()];
    }
    let mut violations = Vec::new();
    let window = &observation.window;
    match observation.sensor_fps {
        None => violations.push("частота сенсора по SENSOR_TIMESTAMP не измерена".to_owned()),
        Some(fps) if fps < config.min_sensor_fps => violations.push(format!(
            "частота сенсора {fps:.2} к/с ниже {} к/с",
            config.min_sensor_fps
        )),
        Some(fps) => match window.accounted_frames_per_second() {
            Some(isp_fps) if relative_gap(isp_fps, fps).is_some_and(|gap| gap <= config.frame_rate_tolerance) => {}
            Some(isp_fps) => violations.push(format!(
                "ISP обработал {isp_fps:.2} кадров/с при частоте сенсора {fps:.2}: расхождение больше {:.0} %",
                config.frame_rate_tolerance * 100.0
            )),
            None => violations.push("окно замера пустое: кадров/с ISP не посчитать".to_owned()),
        },
    }
    // «Ровно один раз»: обработанные = показанные + скрытые на холодном старте белой; кадры брекетинга сюда
    // не входят (они учтены отдельно и в ISP не попадают).
    let processed = window.isp_frames_shown() as f64;
    let presented = window.camera_frames_presented as f64;
    match relative_gap(processed, presented) {
        None => violations.push("на экран не поставлено ни одного нового кадра камеры".to_owned()),
        Some(gap) if gap > config.frame_rate_tolerance => violations.push(format!(
            "через ISP {} кадров (скрыто {}), показано новых {}: ISP обязан обработать каждый показанный кадр",
            window.isp.frames_processed, window.isp.frames_hidden_cold_start, window.camera_frames_presented
        )),
        Some(_) => {}
    }
    // Отсутствие замера — провал (замер сломан). Превышение цели — только пометка в отчёте
    // (`IspDispatchTarget`, решение 56): на Adreno время GPU растягивается DVFS до бюджета кадра.
    if observation.gpu_time.isp_dispatch.is_none() {
        violations.push("нет замеров времени прохода ISP (isp_dispatch)".to_owned());
    }
    if observation.gpu_time.frame_total.is_none() {
        violations.push("нет замеров времени кадра видоискателя (frame_total)".to_owned());
    }
    let copies = window.isp.cpu_copies + window.stream_cpu_copies;
    if copies != 0 {
        violations.push(format!("CPU-копий кадров: {copies}, ожидалось 0"));
    }
    if let Some(violation) = observation
        .validation
        .as_ref()
        .and_then(ValidationReportPart::violation)
    {
        violations.push(violation);
    }
    // Компиляция варианта посреди сессии (регрессия класса 2addf39): с тёплым кэшем она стоит ≈ 1 мс и критерии
    // задержек её не увидят, поэтому смотрим на счётчик создания в кадре. Этот вердикт общий для `viewfinder` и `screen`.
    violations.extend(window.pipeline_variants.violation(0));
    violations.extend(isp_counter_violations(window));
    violations.extend(publication_violations(
        observation.frame_statistics.as_ref(),
        window,
        config.min_statistics_publish_fraction,
    ));
    violations.extend(white_balance_violations(observation.white_balance.as_ref()));
    violations.extend(companion_violation(observation.companion));
    if jitter_overflow == JitterOverflowJudgement::BudgetIsViolation {
        violations.extend(jitter_overflow_violation(config, observation));
    }
    if observation.latency.samples == 0 {
        violations.push("задержка «сенсор → экран» не замерена ни разу".to_owned());
    }
    // ADPF по умолчанию выключен; включён и не создался — провал, `unsupported` только в отчёте.
    if let Some(violation) = observation.adpf.as_ref().and_then(AdpfReport::violation) {
        violations.push(violation);
    }
    match &observation.look {
        None => violations.push("в статусе рендера нет диагностики видоискателя".to_owned()),
        Some(look) => {
            if look.painter != "isp" || !look.all_stages {
                violations.push(format!(
                    "видоискатель не продуктовый: рисовальщик {}, все стадии {}",
                    look.painter, look.all_stages
                ));
            }
            if look.display_color_space == "unknown" {
                violations.push("цветовое пространство экрана не известно (кадров ISP не было?)".to_owned());
            }
        }
    }
    violations
}

/// Сколько переполнений джиттер-буфера допустимо за окно `window_ms`: дрейф часов камеры против
/// экрана (60,03 против 60,00 Гц — кадр за 33 с, ~1,8 в минуту) плюс запас на шум фазы, то есть
/// `max_jitter_overflow_per_minute` на минуту, округлённое вверх, но не меньше одного: короткое окно
/// может законно поймать оборот фазы.
pub fn max_jitter_overflow_in_window(config: &ViewfinderSmokeConfig, window_ms: u64) -> u64 {
    let minutes = window_ms as f64 / 60_000.0;
    ((config.max_jitter_overflow_per_minute * minutes).ceil() as u64).max(1)
}

/// Переполнения джиттер-буфера сверх допустимого дрейфа — потеря кадров, а не дрейф часов.
fn jitter_overflow_violation(
    config: &ViewfinderSmokeConfig,
    observation: &ViewfinderSmokeObservation,
) -> Option<String> {
    let allowed = max_jitter_overflow_in_window(config, observation.window.window_ms);
    let overflow = observation.pacing.jitter_overflow;
    (overflow > allowed).then(|| {
        format!(
            "джиттер-буфер переполнился {overflow} раз за {} мс, допустимо {allowed} (дрейф часов камеры): \
             камера и показ расходятся сильнее дрейфа или рендер не успевает забирать кадры",
            observation.window.window_ms
        )
    })
}

/// Счётчики ISP: параметры, отказы, AWB.
fn isp_counter_violations(window: &WindowDelta) -> Vec<String> {
    let isp = &window.isp;
    let mut violations = Vec::new();
    // `params_resolved` — НЕ правило: параметры разрешаются один раз на поток, при его старте, то есть
    // до окна замера, и приращение за окно законно 0 (так сценарий ложно падал на телефоне в 07).
    // Что параметры были весь замер, доказывают обработанные кадры (ISP без параметров кадр не пишет)
    // плюс `frames_dropped_no_params = 0` ниже.
    for (name, value) in [
        ("params_failed", isp.params_failed),
        ("isp_record_failures", isp.isp_record_failures),
        ("compose_failures", isp.compose_failures),
        ("frames_dropped_no_params", isp.frames_dropped_no_params),
        ("frames_rejected_geometry", isp.frames_rejected_geometry),
    ] {
        if value != 0 {
            violations.push(format!("{name} = {value}, ожидалось 0"));
        }
    }
    violations
}

/// Вспомогательный поток 3A должен быть в сессии: без него AF/AE HAL молчат, а smoke иначе прошёл бы.
fn companion_violation(companion: CompanionStreamStatus) -> Option<String> {
    match companion {
        CompanionStreamStatus::Active { .. } => None,
        CompanionStreamStatus::NotConfigured => {
            Some("вспомогательный поток 3A: сессий не было, а видоискатель шёл (состояние не записано)".to_owned())
        }
        CompanionStreamStatus::DisabledByConfig | CompanionStreamStatus::Unavailable { .. } => Some(format!(
            "вспомогательный поток 3A мёртв ({companion:?}): автоматика HAL (AF, AE, баланс) не работает"
        )),
    }
}

/// Белая: взята у телефона, заявка закрыта, холодный старт кончился и скрыл не больше предела.
fn white_balance_violations(white_balance: Option<&WhiteBalanceReport>) -> Vec<String> {
    let Some(report) = white_balance else {
        return vec!["в статусе рендера нет диагностики белой".to_owned()];
    };
    let mut violations = Vec::new();
    violations.extend(white_taken_from_phone_violations(report));
    violations.extend(hidden_within_limit_violations(report));
    violations
}

impl ViewfinderSmokeObservation {
    /// Сводка для строки результата (без журнала событий; он — в `detail_viewfinder`).
    pub fn summary(&self) -> Value {
        serde_json::json!({
            "failure": self.failure,
            "configured": self.session.configured,
            "degraded": self.session.degraded,
            "time_to_live_ms": self.session.time_to_live_ms,
            "state_at_end": self.session.state_at_end,
            "sensor_fps": self.sensor_fps.map(round2),
            "isp_fps": self.window.isp_frames_per_second().map(round2),
            "window_ms": self.window.window_ms,
            "frames_processed": self.window.isp.frames_processed,
            "frames_presented": self.window.camera_frames_presented,
            "cpu_copies": self.window.isp.cpu_copies + self.window.stream_cpu_copies,
            "pacing": self.pacing,
            "params_resolved": self.window.isp.params_resolved,
            "params_failed": self.window.isp.params_failed,
            "statistics_published": self.window.isp.statistics_published,
            "frame_statistics": self.frame_statistics,
            "frames_hidden_cold_start": self.window.isp.frames_hidden_cold_start,
            "bracket_frames_skipped": self.window.isp.bracket_frames_skipped,
            // Кэш вариантов пайплайна: `created_in_frame` после прогрева должно быть 0 (иначе рывок от компиляции).
            "pipeline_variants": self.window.pipeline_variants,
            "white_balance": self.white_balance,
            "three_a_companion": self.companion,
            "gpu_time": self.gpu_time,
            "look": self.look,
            "validation": self.validation.as_ref().map(|validation| serde_json::json!({
                "mode": validation.mode, "errors": validation.errors,
            })),
            "latency": {
                "samples": self.latency.samples,
                "p50_ms": self.latency.p50_ms.map(round2),
                "p95_ms": self.latency.p95_ms.map(round2),
            },
            "present_target": {
                "miss_ratio": self.window.present_target.vsync_shift.miss_ratio().map(round2),
                "fallbacks": self.window.present_target.fallbacks_to_preferred,
                "selection": self.present_target,
            },
            "adpf": self.adpf,
            "thermal_end": self.thermal_end,
        })
    }

    /// Подробности: всё наблюдение по частям (каждая часть — элемент `detail_viewfinder`).
    pub fn detail_items(&self) -> Vec<Value> {
        vec![
            serde_json::json!({ "session": to_value(&self.session) }),
            serde_json::json!({ "window": to_value(&self.window) }),
            serde_json::json!({
                "latency": to_value(&self.latency),
                "acquire_wait": self.acquire_wait,
                "latch_to_submit": self.latch_to_submit,
            }),
            serde_json::json!({
                "thermal_start": self.thermal_start,
                "thermal_end": self.thermal_end,
                "last_isp_failure": self.last_isp_failure,
                "last_params_failure": self.last_params_failure,
                "validation": self.validation,
                "denoise": self.denoise,
            }),
        ]
    }
}

#[cfg(test)]
#[path = "viewfinder_smoke_report_tests.rs"]
pub(super) mod tests;
