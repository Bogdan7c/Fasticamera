//! Накопление диагностики видоискателя: счётчики, окна времени GPU, последний формат и размер.
//!
//! Владелец — бэкенд (`VulkanDisplayBackend`); на время присоединения surface объект передаётся
//! сессии показа и возвращается при её освобождении, поэтому счётчики и окна переживают
//! пересоздание surface. Метки времени собираются со слота только после его fence (никаких
//! ожиданий GPU); не готовые метки (`NotReady`) просто пропускаются.

use std::sync::Arc;
use std::time::Duration;

use denoise_model::{MemoryResetCause, RestartReason, ViewfinderPolicyState};
use gpu_vulkan::gpu_timing::{TimestampCollect, TimestampSpans};
use gpu_vulkan::storage_image::StorageImageFormat;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_vulkan::viewfinder::{VariantCacheStats, ViewfinderImage};

use super::headroom_stats::{HeadroomBenchStats, HeadroomLiveState};
use super::isp_failure_log::{FailureReport, RepeatedFailureGate};
use super::isp_params::{HintsSource, ParamsDecision, ParamsOutcome, ParamsUnavailable};
use super::journal::RenderJournal;
use super::pipelines::viewfinder_denoise_policy::PolicyTelemetrySnapshot;
use super::settings::ViewfinderSettings;
use super::video_probe::VideoProbeStats;
use crate::config::{ViewfinderDenoiseMode, ViewfinderDenoisePolicy};
use crate::path_timing::{DisplayGpuStage, PathTimingRecorder};
use crate::thread::RollingDurations;
use crate::ui_overlay::UiOverlayDiagnostics;
use crate::viewfinder::{
    ContinuityStats, ScopeCounters, ScopeDiagnostics, ScopeEvents, ViewfinderColorSpace, ViewfinderCounters,
    ViewfinderDenoiseDiagnostics, ViewfinderDiagnostics, ViewfinderExtent, ViewfinderGpuTimes, ViewfinderStorage,
    WhiteBalanceDiagnostics,
};

/// Точка «начало команд кадра видоискателя».
pub const POINT_FRAME_START: &str = "frame-start";
/// Точка «ISP записан и кадр возвращён камере».
pub const POINT_ISP_DONE: &str = "isp-done";
/// Точка «компоновка на экран закончена».
pub const POINT_COMPOSE_DONE: &str = "compose-done";
/// Точка «UI записан поверх компоновки» (пишется только в кадрах, где UI рисовался: отрезок до неё —
/// стоимость UI на GPU, пирамида размытия включительно).
pub const POINT_UI_DONE: &str = "ui-done";
/// Точки меток кадра в порядке записи (индексы — `FRAME_POINT_*`).
pub const FRAME_POINTS: [&str; 4] = [POINT_FRAME_START, POINT_ISP_DONE, POINT_COMPOSE_DONE, POINT_UI_DONE];
/// Индекс точки начала.
pub const FRAME_POINT_START: usize = 0;
/// Индекс точки конца ISP.
pub const FRAME_POINT_ISP_DONE: usize = 1;
/// Индекс точки конца компоновки.
pub const FRAME_POINT_COMPOSE_DONE: usize = 2;
/// Индекс точки конца UI (только кадры с UI).
pub const FRAME_POINT_UI_DONE: usize = 3;

/// Диагностика видоискателя, копящаяся за жизнь бэкенда.
#[derive(Debug)]
pub struct ViewfinderStats {
    counters: ViewfinderCounters,
    isp_dispatch: RollingDurations,
    frame_isp_span: RollingDurations,
    compose: RollingDurations,
    frame_total: RollingDurations,
    display_color_space: Option<ViewfinderColorSpace>,
    storage: Option<ViewfinderStorage>,
    output_extent: Option<ViewfinderExtent>,
    /// Стенд V4 (счётчики и окна по проходам).
    headroom: HeadroomBenchStats,
    /// Непрерывность картинки при смене объектива (сессия 13).
    continuity: ContinuityStats,
    /// Цветовые приборы (14h): счётчики и окно времени GPU. Копятся здесь, а не в цепочке показа: цепочка (и её
    /// объекты GPU) пересоздаётся, а диагностика обязана это пережить.
    scope_counters: ScopeCounters,
    scope_gpu: RollingDurations,
    /// Последний снимок кэша вариантов пайплайна ISP. Счётчики накопительные у самого ISP и НАЧИНАЮТСЯ С НУЛЯ при его
    /// пересоздании (пересоздание поверхности): здесь только последняя копия, поэтому окно отчёта сценария, внутри
    /// которого ISP пересоздавался, занижает создания (приращение насыщается до нуля).
    pipeline_variants: VariantCacheStats,
    /// Диагностика приёмника видеопробы 06a (живёт здесь, чтобы переживать `Detach` и пересоздание).
    video_probe: VideoProbeStats,
    /// Статистика и окна времени живого шумодава видоискателя (сессия 09).
    denoise: DenoiseStats,
    /// Измеритель видеопути (сессия 11a): общий с бэкендом и сессией показа. Окна замера у него свои
    /// (`PathTimingRecorder::start_window`), а накопительные окна выше команда окна не трогает.
    path_timing: Arc<PathTimingRecorder>,
    /// Ограничитель повторов журнала для отказа записи ISP видоискателя (счётчик при этом считает каждый кадр).
    isp_failure_gate: RepeatedFailureGate,
    /// Отдача записей «чёрного ящика» (по умолчанию приёмник выключен). Лежит здесь, потому что статистика
    /// переживает surface: поколение swapchain журнала растёт на всё время жизни бэкенда.
    journal: RenderJournal,
}

/// Накопленная статистика шумодава видоискателя за жизнь бэкенда.
#[derive(Debug)]
pub struct DenoiseStats {
    frames_folded: u64,
    frames_restarted: u64,
    frames_grid_carried: u64,
    frames_bypassed_no_noise: u64,
    frames_bypassed_auto_daylight: u64,
    frames_bypassed_burst: u64,
    frames_motion_unavailable: u64,
    keyframe_promotions: u64,
    translation_fallbacks: u64,
    soft_rebases: u64,
    gpu_fallback_resets: u64,
    last_reset_cause: Option<MemoryResetCause>,
    policy_state: ViewfinderPolicyState,
    vram_retained_in_bypass: bool,
    last_iso: Option<u32>,
    last_shadow_fraction: Option<f32>,
    last_policy_override: Option<ViewfinderDenoisePolicy>,
    denoise_gpu_bytes: u64,
    alignment_gpu_bytes: u64,
    gpu_time: RollingDurations,
    alignment_time: RollingDurations,
}

impl DenoiseStats {
    #[cfg(test)]
    pub(super) fn test_dummy(window_frames: usize) -> Self {
        Self::new(window_frames)
    }

    fn new(window_frames: usize) -> Self {
        Self {
            frames_folded: 0,
            frames_restarted: 0,
            frames_grid_carried: 0,
            frames_bypassed_no_noise: 0,
            frames_bypassed_auto_daylight: 0,
            frames_bypassed_burst: 0,
            frames_motion_unavailable: 0,
            keyframe_promotions: 0,
            translation_fallbacks: 0,
            soft_rebases: 0,
            gpu_fallback_resets: 0,
            last_reset_cause: None,
            policy_state: ViewfinderPolicyState::Active,
            vram_retained_in_bypass: false,
            last_iso: None,
            last_shadow_fraction: None,
            last_policy_override: None,
            denoise_gpu_bytes: 0,
            alignment_gpu_bytes: 0,
            gpu_time: RollingDurations::new(window_frames),
            alignment_time: RollingDurations::new(window_frames),
        }
    }

    pub fn note_daylight_bypass_frame(&mut self) {
        self.frames_bypassed_auto_daylight += 1;
    }

    pub fn note_burst_bypass_frame(&mut self) {
        self.frames_bypassed_burst += 1;
    }

    pub(super) fn note_policy_telemetry(&mut self, telemetry: PolicyTelemetrySnapshot) {
        self.last_policy_override = Some(telemetry.policy);
        self.policy_state = telemetry.state;
        self.vram_retained_in_bypass = telemetry.vram_retained_in_bypass;
        self.last_iso = telemetry.last_iso;
        self.last_shadow_fraction = telemetry.last_shadow_fraction;
    }

    pub fn note_folded(&mut self) {
        self.frames_folded += 1;
    }

    /// Кадр смены сетки превью: память перенесена в новую сетку (сам кадр учтён отдельно как сложенный).
    pub fn note_grid_carried(&mut self) {
        self.frames_grid_carried += 1;
    }

    pub fn note_restarted(&mut self, reason: &RestartReason) {
        self.frames_restarted += 1;
        match reason {
            RestartReason::Requested(cause) => self.last_reset_cause = Some(*cause),
            RestartReason::NoNoiseModel(_) => self.frames_bypassed_no_noise += 1,
            RestartReason::MotionUnavailable(_) | RestartReason::MotionUnreliable { .. } => {
                self.frames_motion_unavailable += 1;
            }
            _ => {}
        }
    }

    pub fn note_explicit_reset(&mut self, cause: MemoryResetCause) {
        self.last_reset_cause = Some(cause);
    }

    pub fn note_keyframe_promoted(&mut self) {
        self.keyframe_promotions += 1;
    }

    pub fn note_translation_fallback(&mut self) {
        self.translation_fallbacks += 1;
    }

    pub fn note_soft_rebase(&mut self) {
        self.soft_rebases += 1;
    }

    pub fn note_gpu_fallback_reset(&mut self) {
        self.gpu_fallback_resets += 1;
    }

    pub fn note_memory_bytes(&mut self, denoise_bytes: u64, alignment_bytes: u64) {
        self.denoise_gpu_bytes = denoise_bytes;
        self.alignment_gpu_bytes = alignment_bytes;
    }

    pub fn note_gpu_time(&mut self, collected: &TimestampCollect) {
        if let TimestampCollect::Ready(spans) = collected {
            self.gpu_time.push(Duration::from_nanos(spans.total_ns));
        }
    }

    pub fn note_alignment_time(&mut self, elapsed: Option<Duration>) {
        if let Some(duration) = elapsed {
            self.alignment_time.push(duration);
        }
    }

    fn snapshot(&mut self, settings: &ViewfinderSettings) -> ViewfinderDenoiseDiagnostics {
        let effective_mode = match self.policy_state {
            ViewfinderPolicyState::Active => settings.effective_denoise_mode(),
            ViewfinderPolicyState::DaylightBypass
            | ViewfinderPolicyState::BurstBypass
            | ViewfinderPolicyState::ManualOff => ViewfinderDenoiseMode::Off,
        };
        ViewfinderDenoiseDiagnostics {
            configured_mode: settings.denoise_mode,
            effective_mode,
            configured_alignment: settings.denoise_alignment,
            policy: self.last_policy_override.unwrap_or(settings.denoise_policy),
            strength: settings.denoise_strength,
            policy_state: self.policy_state,
            vram_retained_in_bypass: self.vram_retained_in_bypass,
            frames_bypassed_auto_daylight: self.frames_bypassed_auto_daylight,
            frames_bypassed_burst: self.frames_bypassed_burst,
            last_iso: self.last_iso,
            last_shadow_fraction: self.last_shadow_fraction,
            denoise_gpu_bytes: self.denoise_gpu_bytes,
            alignment_gpu_bytes: self.alignment_gpu_bytes,
            frames_folded: self.frames_folded,
            frames_restarted: self.frames_restarted,
            frames_grid_carried: self.frames_grid_carried,
            frames_bypassed_no_noise: self.frames_bypassed_no_noise,
            frames_motion_unavailable: self.frames_motion_unavailable,
            keyframe_promotions: self.keyframe_promotions,
            translation_fallbacks: self.translation_fallbacks,
            soft_rebases: self.soft_rebases,
            gpu_fallback_resets: self.gpu_fallback_resets,
            last_reset_cause: self.last_reset_cause,
            gpu_time: self.gpu_time.summary(),
            alignment_time: self.alignment_time.summary(),
        }
    }
}

impl ViewfinderStats {
    /// Пустая статистика с окнами по `window_frames` замеров.
    pub fn new(window_frames: usize) -> Self {
        Self {
            counters: ViewfinderCounters::default(),
            isp_dispatch: RollingDurations::new(window_frames),
            frame_isp_span: RollingDurations::new(window_frames),
            compose: RollingDurations::new(window_frames),
            frame_total: RollingDurations::new(window_frames),
            display_color_space: None,
            storage: None,
            output_extent: None,
            headroom: HeadroomBenchStats::new(window_frames),
            continuity: ContinuityStats::default(),
            scope_counters: ScopeCounters::default(),
            scope_gpu: RollingDurations::new(window_frames),
            pipeline_variants: VariantCacheStats::default(),
            video_probe: VideoProbeStats::default(),
            denoise: DenoiseStats::new(window_frames),
            path_timing: Arc::default(),
            isp_failure_gate: RepeatedFailureGate::default(),
            journal: RenderJournal::default(),
        }
    }

    /// Подключает приёмник журнала «чёрного ящика»: его получают отдача потока рендера и правила видеопробы, которые
    /// сами рождают сбои (счётчики видеопробы). Без вызова приёмник выключен и ни одна запись не собирается.
    #[must_use]
    pub fn with_journal(mut self, sink: frame_journal::JournalSink) -> Self {
        self.video_probe.set_journal(sink.clone());
        self.journal = RenderJournal::new(sink);
        self
    }

    /// Отдача записей журнала.
    pub(in crate::vulkan_backend) fn journal(&self) -> &RenderJournal {
        &self.journal
    }

    /// Отдача записей журнала с изменением её состояния (поколение swapchain, факты тика, учёт шагов).
    pub(in crate::vulkan_backend) fn journal_mut(&mut self) -> &mut RenderJournal {
        &mut self.journal
    }

    /// Подключает общий измеритель видеопути вместо собственного (пустого).
    #[must_use]
    pub fn with_path_timing(mut self, path_timing: Arc<PathTimingRecorder>) -> Self {
        self.path_timing = path_timing;
        self
    }

    /// Измеритель видеопути: его клон раздаётся владельцам шагов видео, кодера и кадра экрана.
    pub fn path_timing(&self) -> &Arc<PathTimingRecorder> {
        &self.path_timing
    }

    /// Изменяемый доступ к статистике шумодава видоискателя.
    pub(super) fn denoise_mut(&mut self) -> &mut DenoiseStats {
        &mut self.denoise
    }

    /// Статистика видеопробы только для чтения.
    pub(super) fn video_probe(&self) -> &VideoProbeStats {
        &self.video_probe
    }

    /// Изменяемый доступ к статистике видеопробы 06a.
    pub(super) fn video_probe_mut(&mut self) -> &mut VideoProbeStats {
        &mut self.video_probe
    }

    /// Запоминает снимок кэша вариантов пайплайна ISP (после записи кадра; снимок дешёвый — копия счётчиков).
    pub fn note_pipeline_variants(&mut self, stats: VariantCacheStats) {
        self.pipeline_variants = stats;
    }

    /// Учитывает приращения приборов, которые отдала цепочка показа (запись кадра или сбор слота).
    pub fn note_scope_events(&mut self, events: &ScopeEvents) {
        self.scope_counters.absorb(&events.counters);
        for nanos in &events.gpu_times_ns {
            self.scope_gpu.push(Duration::from_nanos(*nanos));
        }
    }

    /// Накопитель непрерывности для правки владельцем показа (сессия видоискателя).
    pub fn continuity_mut(&mut self) -> &mut ContinuityStats {
        &mut self.continuity
    }

    /// Статистика стенда V4 для правки владельцем показа.
    pub fn headroom_mut(&mut self) -> &mut HeadroomBenchStats {
        &mut self.headroom
    }

    /// Учитывает отказ записи ISP видоискателя: считает КАЖДЫЙ кадр (счётчик и последняя причина) и говорит, писать ли
    /// его в журнал сейчас. Устойчивый отказ не засоряет журнал 60 строками в секунду: одна запись на смену причины,
    /// дальше — не чаще раза в несколько секунд с числом пропущенных повторов.
    pub(in crate::vulkan_backend::camera) fn note_isp_record_failure(
        &mut self,
        reason: String,
        now: std::time::Instant,
    ) -> FailureReport {
        let report = self.isp_failure_gate.note_failure(&reason, now);
        // Журнал «чёрного ящика» получает КАЖДЫЙ отказ (ограничитель повторов нужен только текстовому логу).
        self.journal.event(frame_journal::record::EventRecord::IspRecordFailed);
        self.counters.isp_record_failures += 1;
        self.counters.last_isp_failure = Some(reason);
        report
    }

    /// Кадр ISP видоискателя записан: следующий отказ снова считается новым событием журнала.
    pub(in crate::vulkan_backend::camera) fn note_isp_recorded(&mut self) {
        self.isp_failure_gate.note_success();
    }

    /// Счётчики для правки владельцем показа (сессия видоискателя).
    pub fn counters_mut(&mut self) -> &mut ViewfinderCounters {
        &mut self.counters
    }

    /// Учитывает итог подготовки параметров ISP.
    pub fn note_params(&mut self, decision: &ParamsDecision) {
        let counters = &mut self.counters;
        let got_params = !matches!(decision.outcome, ParamsOutcome::Unavailable(_));
        if got_params && decision.hints == HintsSource::EarlierFrame {
            counters.params_reused_without_meta += 1;
        }
        match &decision.outcome {
            ParamsOutcome::Resolved => counters.params_resolved += 1,
            ParamsOutcome::Unchanged => counters.params_unchanged += 1,
            ParamsOutcome::ReusedAfterFailure(failure) => {
                counters.params_failed += 1;
                counters.params_reused_after_failure += 1;
                counters.last_params_failure = Some(failure.to_string());
            }
            ParamsOutcome::Unavailable(reason) => {
                counters.frames_dropped_no_params += 1;
                if let ParamsUnavailable::Failed(failure) = reason {
                    counters.params_failed += 1;
                    counters.last_params_failure = Some(failure.to_string());
                }
            }
        }
    }

    /// Пространство цепочки показа на этом кадре.
    pub fn note_display_color_space(&mut self, color_space: DisplayColorSpace) {
        self.display_color_space = Some(match color_space {
            DisplayColorSpace::Srgb => ViewfinderColorSpace::Srgb,
            DisplayColorSpace::DisplayP3 => ViewfinderColorSpace::DisplayP3,
        });
    }

    /// Формат и размер изображения видоискателя после записи кадра.
    pub fn note_isp_image(&mut self, image: &ViewfinderImage) {
        self.storage = Some(match image.format() {
            StorageImageFormat::A2B10G10R10Unorm => ViewfinderStorage::TenBitUnorm,
            StorageImageFormat::Rgba16Float => ViewfinderStorage::HalfFloat,
        });
        // Размер кадра, а не картинки: у картинки постоянной ёмкости остальное — остатки прежних кадров.
        let extent = image.content_extent();
        self.output_extent = Some(ViewfinderExtent {
            width: extent.width,
            height: extent.height,
        });
    }

    /// Время самого прохода ISP (метки `ViewfinderIsp`).
    pub fn note_isp_dispatch_time(&mut self, collected: &TimestampCollect) {
        if let TimestampCollect::Ready(spans) = collected {
            self.isp_dispatch.push(Duration::from_nanos(spans.total_ns));
        }
    }

    /// Время кадра видоискателя (свои метки кадра: см. `FRAME_POINTS`).
    pub fn note_frame_time(&mut self, collected: &TimestampCollect) {
        let TimestampCollect::Ready(spans) = collected else {
            return;
        };
        let frame_total = Duration::from_nanos(spans.total_ns);
        self.frame_total.push(frame_total);
        // Вторая сводка за ОКНО замера (первая — скользящая, команда окна её не сбрасывает).
        self.path_timing
            .record_display_gpu(DisplayGpuStage::FrameTotal, frame_total);
        if let Some(isp) = span_ending_at(spans, POINT_ISP_DONE) {
            self.frame_isp_span.push(isp);
        }
        if let Some(compose) = span_ending_at(spans, POINT_COMPOSE_DONE) {
            self.compose.push(compose);
            self.path_timing.record_display_gpu(DisplayGpuStage::Compose, compose);
        }
        if let Some(ui) = span_ending_at(spans, POINT_UI_DONE) {
            self.path_timing.record_display_gpu(DisplayGpuStage::Ui, ui);
        }
    }

    /// Снимок для статуса потока: действующие настройки + живое состояние объектов стенда V4
    /// (его знает только сессия показа; без сессии — «объектов нет»).
    pub fn snapshot(
        &mut self,
        settings: &ViewfinderSettings,
        headroom_live: HeadroomLiveState,
        white_balance: WhiteBalanceDiagnostics,
    ) -> ViewfinderDiagnostics {
        ViewfinderDiagnostics {
            painter: settings.painter,
            mosaic_path: settings.mosaic_path,
            preview_scale: settings.preview_scale,
            stages: settings.stages,
            look: std::sync::Arc::clone(&settings.look),
            tone_base: settings.tone_base,
            placement: settings.effective_placement(),
            display_color_space: self.display_color_space,
            storage: self.storage,
            output_extent: self.output_extent,
            gpu_time: ViewfinderGpuTimes {
                isp_dispatch: self.isp_dispatch.summary(),
                frame_isp_span: self.frame_isp_span.summary(),
                compose: self.compose.summary(),
                frame_total: self.frame_total.summary(),
            },
            counters: self.counters.clone(),
            headroom: self.headroom.snapshot(settings.headroom, headroom_live),
            white_balance,
            // Диагностику AE знает только сессия показа (у неё исполнитель): она дописывает поле сама.
            auto_exposure: None,
            // Расписание статистики знает только сессия показа (его владелец): она дописывает поле сама.
            statistics: None,
            // UI-проход принадлежит бэкенду, а не сессии: поле дописывает бэкенд (`UiOverlayState::snapshot`).
            ui_overlay: UiOverlayDiagnostics::default(),
            // Идёт ли удержание, знает только сессия показа: она дописывает поле `holding` сама.
            continuity: self.continuity.snapshot(false),
            // Объекты GPU приборов знает только цепочка показа, число отзывов — бэкенд: они дописывают свои поля.
            scopes: ScopeDiagnostics {
                requested: settings.scopes,
                counters: self.scope_counters.clone(),
                gpu_time: self.scope_gpu.summary(),
                ..ScopeDiagnostics::default()
            },
            gpu_work_suppression: settings.gpu_work_suppression,
            pipeline_variants: self.pipeline_variants,
            video_probe: self.video_probe.snapshot(),
            denoise: self.denoise.snapshot(settings),
        }
    }
}

/// Длительность отрезка, кончающегося точкой `point` (отрезки — между соседними записанными точками:
/// у перекомпоновки без ISP отрезок компоновки начинается от начала кадра).
pub(super) fn span_ending_at(spans: &TimestampSpans, point: &str) -> Option<Duration> {
    spans
        .spans
        .iter()
        .find(|span| span.to == point)
        .map(|span| Duration::from_nanos(span.duration_ns))
}

#[cfg(test)]
mod tests {
    use gpu_vulkan::gpu_timing::TimestampSpan;

    use super::super::isp_params::ParamsFailure;
    use super::*;
    use crate::config::ViewfinderConfig;

    fn settings() -> ViewfinderSettings {
        ViewfinderSettings::from_config(&ViewfinderConfig::default()).expect("конфиг по умолчанию корректен")
    }

    fn spans(points: &[(&'static str, &'static str, u64)]) -> TimestampCollect {
        TimestampCollect::Ready(TimestampSpans {
            spans: points
                .iter()
                .map(|(from, to, duration_ns)| TimestampSpan {
                    from,
                    to,
                    duration_ns: *duration_ns,
                })
                .collect(),
            total_ns: points.iter().map(|(_, _, duration)| duration).sum(),
        })
    }

    #[test]
    fn frame_spans_split_into_isp_compose_and_total_windows() {
        let mut stats = ViewfinderStats::new(8);
        // Новый кадр: ISP 3 мс + компоновка 1 мс.
        stats.note_frame_time(&spans(&[
            (POINT_FRAME_START, POINT_ISP_DONE, 3_000_000),
            (POINT_ISP_DONE, POINT_COMPOSE_DONE, 1_000_000),
        ]));
        // Перекомпоновка: только компоновка 2 мс.
        stats.note_frame_time(&spans(&[(POINT_FRAME_START, POINT_COMPOSE_DONE, 2_000_000)]));
        stats.note_frame_time(&TimestampCollect::NotReady);
        stats.note_isp_dispatch_time(&spans(&[("isp-start", "isp-end", 2_500_000)]));
        let snapshot = stats.snapshot(
            &settings(),
            HeadroomLiveState::default(),
            WhiteBalanceDiagnostics::idle(),
        );
        let times = snapshot.gpu_time;
        assert_eq!(
            times.frame_total.map(|window| window.samples),
            Some(2),
            "NotReady не замер"
        );
        assert_eq!(
            times.frame_total.map(|window| window.max),
            Some(Duration::from_millis(4))
        );
        assert_eq!(times.frame_isp_span.map(|window| window.samples), Some(1));
        assert_eq!(times.compose.map(|window| window.max), Some(Duration::from_millis(2)));
        assert_eq!(
            times.isp_dispatch.map(|window| window.p50),
            Some(Duration::from_micros(2_500))
        );
    }

    #[test]
    fn pipeline_variant_stats_survive_into_the_snapshot_and_the_latest_one_wins() {
        let mut stats = ViewfinderStats::new(4);
        let snapshot_of = |stats: &mut ViewfinderStats| {
            stats
                .snapshot(
                    &settings(),
                    HeadroomLiveState::default(),
                    WhiteBalanceDiagnostics::idle(),
                )
                .pipeline_variants
        };
        assert_eq!(
            snapshot_of(&mut stats),
            VariantCacheStats::default(),
            "до кадров — нули"
        );
        stats.note_pipeline_variants(VariantCacheStats {
            in_cache: 12,
            created_in_frame: 1,
            created_by_prewarm: 11,
            ..VariantCacheStats::default()
        });
        stats.note_pipeline_variants(VariantCacheStats {
            in_cache: 12,
            created_in_frame: 2,
            created_by_prewarm: 11,
            evicted: 1,
            ..VariantCacheStats::default()
        });
        let latest = snapshot_of(&mut stats);
        assert_eq!(
            (latest.created_in_frame, latest.created_by_prewarm, latest.evicted),
            (2, 11, 1)
        );
        assert_eq!(latest.in_cache, 12);
    }

    #[test]
    fn params_decisions_land_in_their_own_counters() {
        let mut stats = ViewfinderStats::new(4);
        let decide = |hints, outcome| ParamsDecision { hints, outcome };
        stats.note_params(&decide(HintsSource::ThisFrame, ParamsOutcome::Resolved));
        stats.note_params(&decide(HintsSource::ThisFrame, ParamsOutcome::Unchanged));
        stats.note_params(&decide(HintsSource::EarlierFrame, ParamsOutcome::Unchanged));
        stats.note_params(&decide(
            HintsSource::ThisFrame,
            ParamsOutcome::ReusedAfterFailure(ParamsFailure::InvalidNeutral("нечисловая белая".to_owned())),
        ));
        stats.note_params(&decide(
            HintsSource::EarlierFrame,
            ParamsOutcome::Unavailable(ParamsUnavailable::NoMetadataYet),
        ));
        let counters = stats
            .snapshot(
                &settings(),
                HeadroomLiveState::default(),
                WhiteBalanceDiagnostics::idle(),
            )
            .counters;
        assert_eq!(counters.params_resolved, 1);
        assert_eq!(counters.params_unchanged, 2);
        assert_eq!(
            counters.params_reused_without_meta, 1,
            "кадр без метаданных без параметров не считается"
        );
        assert_eq!((counters.params_failed, counters.params_reused_after_failure), (1, 1));
        assert_eq!(counters.frames_dropped_no_params, 1);
        assert_eq!(
            counters.last_params_failure,
            Some(ParamsFailure::InvalidNeutral("нечисловая белая".to_owned()).to_string())
        );
        assert_eq!(counters.cpu_copies, 0);
    }
}
