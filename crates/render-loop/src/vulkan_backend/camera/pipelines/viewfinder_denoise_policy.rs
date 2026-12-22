//! Контроллер адаптивной политики живого видоискателя (`denoise` 10c, `DN111`, `DN113`, `DN118`–`DN121`).
//!
//! Вычисляет долю глубоких теней из готовой статистики `AwbStatistics` (0 доп. мс на GPU),
//! управляет двусторонним гистерезисом `ViewfinderPolicyTracker`, удержанием VRAM в bypass
//! и временной паузой превью при быстрой серии снимков (`StillBurst`).

use std::time::Instant;

use camera_contract::frame_passport::{FrameCaptureMeta, RawFramePassport};
use denoise_model::{
    ActiveDenoiseLayers, DenoiseContext, DenoisePolicyConfig, FusedSpatialMode, LayerState, PolicyFrameFacts,
    ShadowHistogramSummary, ShadowObservation, ViewfinderPolicyDecision, ViewfinderPolicyState,
    ViewfinderPolicyTracker, VramRetention,
};
use isp_model::exposure::LuminanceWeights;
use isp_model::statistics::{AwbStatistics, QUANT_SCALE};
use shell_contract::time_source::SharedTimeSource;

use crate::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode, ViewfinderDenoisePolicy};

/// Считает сводку глубоких теней по сетке плиток AE (`32×24 = 768` плиток, линейная шкала после виньетирования).
///
/// Использует ту же формулу `Y_tile`, что `scene_estimation::exposure::measurement`.
pub(in crate::vulkan_backend::camera) fn compute_shadow_histogram(
    statistics: &AwbStatistics,
    luminance: LuminanceWeights,
    shadow_threshold: f32,
) -> ShadowHistogramSummary {
    let mut usable_tiles: u32 = 0;
    let mut dark_tiles: u32 = 0;

    for tile in statistics.tiles() {
        let total_cells = tile.used_cells + tile.saturated_cells;
        if total_cells == 0 {
            continue;
        }
        usable_tiles += 1;
        let used_lum_sum = if tile.used_cells == 0 {
            0.0_f32
        } else {
            let per_cell = tile.used_cells as f32 * QUANT_SCALE;
            luminance.luminance(
                tile.sum_r as f32 / per_cell,
                tile.sum_g as f32 / (2.0 * per_cell),
                tile.sum_b as f32 / per_cell,
            ) * tile.used_cells as f32
        };
        let tile_y = (used_lum_sum + tile.saturated_cells as f32) / total_cells as f32;
        if tile_y < shadow_threshold {
            dark_tiles += 1;
        }
    }

    let deep_shadow_fraction = if usable_tiles == 0 {
        1.0
    } else {
        dark_tiles as f32 / usable_tiles as f32
    };
    ShadowHistogramSummary {
        deep_shadow_fraction,
        usable_tiles,
    }
}

/// Снимок состояния политики для диагностики видоискателя.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vulkan_backend::camera) struct PolicyTelemetrySnapshot {
    pub policy: ViewfinderDenoisePolicy,
    pub state: ViewfinderPolicyState,
    pub vram_retained_in_bypass: bool,
    pub last_iso: Option<u32>,
    pub last_shadow_fraction: Option<f32>,
}

/// Оболочка над [`ViewfinderPolicyTracker`] с одними часами порта и кэшем последней статистики теней.
///
/// Начало отсчёта и «сейчас» берутся из одного источника внутри контроллера: снаружи подать момент с чужой шкалы
/// (и тем растянуть или оборвать паузу серии) нечем.
pub(in crate::vulkan_backend::camera) struct ViewfinderDenoisePolicyController {
    tracker: ViewfinderPolicyTracker,
    time: SharedTimeSource,
    clock_origin: Instant,
    context: DenoiseContext,
    last_policy: ViewfinderDenoisePolicy,
    last_shadows: ShadowObservation,
    last_iso: Option<u32>,
    last_decision: ViewfinderPolicyDecision,
}

impl ViewfinderDenoisePolicyController {
    pub(super) fn new(
        policy_config: DenoisePolicyConfig,
        initial_policy: ViewfinderDenoisePolicy,
        time: SharedTimeSource,
    ) -> Self {
        let tracker = ViewfinderPolicyTracker::new(policy_config).unwrap_or_default();
        Self {
            tracker,
            clock_origin: time.instant(),
            time,
            context: DenoiseContext::Viewfinder,
            last_policy: initial_policy,
            last_shadows: ShadowObservation::Unavailable,
            last_iso: None,
            last_decision: ViewfinderPolicyDecision {
                state: ViewfinderPolicyState::Active,
                layers: ActiveDenoiseLayers::ALL_OFF,
                vram: VramRetention::KeepAllocated,
                reset_on_resume: false,
            },
        }
    }

    /// Наносекунды от создания контроллера по часам порта.
    fn now_ns(&self) -> u64 {
        let elapsed = self.time.instant().saturating_duration_since(self.clock_origin);
        u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
    }

    /// Обновляет сводку теней по готовой статистике AWB/AE кадра.
    pub(in crate::vulkan_backend::camera) fn note_awb_statistics(
        &mut self,
        statistics: &AwbStatistics,
        luminance: LuminanceWeights,
    ) {
        let summary = compute_shadow_histogram(statistics, luminance, self.tracker.config().shadow_tile_luminance);
        self.last_shadows = ShadowObservation::Available(summary);
    }

    /// Переводит видоискатель во временный bypass на время быстрой серии фото (`StillBurst`).
    pub(in crate::vulkan_backend::camera) fn notify_burst(&mut self) {
        let now_ns = self.now_ns();
        self.tracker.notify_burst(now_ns);
    }

    /// Сбрасывает таймеры политики и кэш теней при смене камеры или остановке потока.
    pub(in crate::vulkan_backend::camera) fn reset_on_stream_change(&mut self) {
        self.tracker.reset_timers();
        self.last_shadows = ShadowObservation::Unavailable;
        self.last_iso = None;
    }

    /// Переключает рабочий контекст политики (`Viewfinder` или `Video1080p`/`Video4k30`/`Video4k60`).
    pub(in crate::vulkan_backend::camera) fn set_context(&mut self, context: DenoiseContext) {
        self.context = context;
    }

    /// Переоценивает политику для нового кадра видоискателя (или сразу при смене настроек).
    pub(in crate::vulkan_backend::camera) fn evaluate(
        &mut self,
        policy: ViewfinderDenoisePolicy,
        effective_mode: ViewfinderDenoiseMode,
        configured_alignment: ViewfinderDenoiseAlignment,
        passport: Option<&RawFramePassport>,
    ) -> ViewfinderPolicyDecision {
        self.last_policy = policy;
        let now_ns = self.now_ns();
        if let Some(iso) = passport.and_then(extract_iso) {
            self.last_iso = Some(iso);
        }

        // Если путь мозаики `Fused`, отладочная мозаика или подавление A/B выключили шумодав —
        // всегда выходим немедленно и освобождаем VRAM.
        if effective_mode == ViewfinderDenoiseMode::Off && matches!(policy, ViewfinderDenoisePolicy::Auto { .. }) {
            let decision = self.tracker.evaluate_for_context(
                self.context,
                policy.to_model(),
                FusedSpatialMode::Off,
                alignment_layer(configured_alignment),
                PolicyFrameFacts {
                    iso: self.last_iso,
                    shadows: self.last_shadows,
                    timestamp_ns: now_ns,
                },
            );
            self.last_decision = decision;
            return decision;
        }

        let spatial = spatial_mode_of(effective_mode);
        let decision = self.tracker.evaluate_for_context(
            self.context,
            policy.to_model(),
            spatial,
            alignment_layer(configured_alignment),
            PolicyFrameFacts {
                iso: self.last_iso,
                shadows: self.last_shadows,
                timestamp_ns: now_ns,
            },
        );
        self.last_decision = decision;
        decision
    }

    /// Текущая телеметрия политики для `DenoiseStats`.
    pub(in crate::vulkan_backend::camera) fn telemetry(&self, has_live_vram: bool) -> PolicyTelemetrySnapshot {
        let shadow_fraction = match self.last_shadows {
            ShadowObservation::Available(s) if s.usable_tiles > 0 => Some(s.deep_shadow_fraction),
            _ => None,
        };
        PolicyTelemetrySnapshot {
            policy: self.last_policy,
            state: self.last_decision.state,
            vram_retained_in_bypass: !self.last_decision.layers.is_any_active()
                && self.last_decision.vram == VramRetention::KeepAllocated
                && has_live_vram,
            last_iso: self.last_iso,
            last_shadow_fraction: shadow_fraction,
        }
    }

    /// Контекст, для которого сейчас выбираются слои (для журнала).
    pub(super) fn context(&self) -> DenoiseContext {
        self.context
    }

    /// Последнее решение автомата.
    pub(super) fn last_decision(&self) -> ViewfinderPolicyDecision {
        self.last_decision
    }
}

fn extract_iso(passport: &RawFramePassport) -> Option<u32> {
    match &passport.capture {
        FrameCaptureMeta::Paired(details) => details.result.sensitivity_iso,
        FrameCaptureMeta::Missing { .. } => None,
    }
}

pub(super) const fn alignment_layer(alignment: ViewfinderDenoiseAlignment) -> LayerState {
    match alignment {
        ViewfinderDenoiseAlignment::GyroAndImage => LayerState::Enabled,
        ViewfinderDenoiseAlignment::GyroOnly => LayerState::Disabled,
    }
}

pub(super) const fn spatial_mode_of(mode: ViewfinderDenoiseMode) -> FusedSpatialMode {
    match mode {
        ViewfinderDenoiseMode::Off => FusedSpatialMode::Off,
        ViewfinderDenoiseMode::Bilateral5x5 => FusedSpatialMode::Bilateral5x5,
        ViewfinderDenoiseMode::ChromaOnlyHalfRes => FusedSpatialMode::ChromaOnlyHalfRes,
        ViewfinderDenoiseMode::Bilateral3x3 => FusedSpatialMode::Bilateral3x3,
        ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3 => FusedSpatialMode::ChromaOnlyHalfRes3x3,
    }
}

#[cfg(test)]
mod tests {
    use isp_model::statistics::{AwbTile, TileGrid};

    use super::*;

    fn tile(r: u32, g: u32, b: u32, used: u32, saturated: u32) -> AwbTile {
        AwbTile {
            sum_r: r,
            sum_g: g,
            sum_b: b,
            used_cells: used,
            saturated_cells: saturated,
        }
    }

    #[test]
    fn shadow_histogram_counts_dark_tiles_above_and_below_threshold() {
        let w = LuminanceWeights::new(0.25, 0.5, 0.25);
        // Светлая плитка: Y ≈ 0.5 (> 0.025).
        let bright_q = (0.5 * QUANT_SCALE).round() as u32;
        let bright = tile(bright_q, 2 * bright_q, bright_q, 1, 0);
        // Тёмная плитка: Y ≈ 0.01 (< 0.025).
        let dark_q = (0.01 * QUANT_SCALE).round() as u32;
        let dark = tile(dark_q, 2 * dark_q, dark_q, 1, 0);
        // Пустая плитка пропускается.
        let empty = tile(0, 0, 0, 0, 0);

        let stats = AwbStatistics::from_tiles(TileGrid { columns: 2, rows: 2 }, vec![bright, dark, dark, empty])
            .expect("сетка 2×2");
        let summary = compute_shadow_histogram(&stats, w, 0.025);
        assert_eq!(summary.usable_tiles, 3);
        assert!((summary.deep_shadow_fraction - (2.0 / 3.0)).abs() < 1e-4);
    }
}

#[cfg(test)]
mod port_time_tests {
    use std::time::Duration;

    use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
    use shell_contract::time_source::fake::ManualTimeSource;

    use super::*;

    /// Пауза шумодава на время быстрой серии длится по часам порта: на стоящих часах не кончается, сколько бы
    /// настоящего времени ни прошло, и кончается ровно в срок.
    #[test]
    fn a_burst_pause_lasts_port_time_not_wall_time() {
        let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(0));
        let config = DenoisePolicyConfig::default();
        let pause = Duration::from_millis(u64::from(config.burst_viewfinder_bypass_ms));
        let policy = ViewfinderDenoisePolicy::default();
        let mut controller = ViewfinderDenoisePolicyController::new(config, policy, time.clone());
        let state = |controller: &mut ViewfinderDenoisePolicyController| {
            controller
                .evaluate(
                    policy,
                    ViewfinderDenoiseMode::default(),
                    ViewfinderDenoiseAlignment::default(),
                    None,
                )
                .state
        };

        controller.notify_burst();
        assert_eq!(state(&mut controller), ViewfinderPolicyState::BurstBypass);
        time.advance(pause - Duration::from_nanos(1));
        assert_eq!(
            state(&mut controller),
            ViewfinderPolicyState::BurstBypass,
            "за 1 нс до срока"
        );
        time.advance(Duration::from_nanos(1));
        assert_ne!(
            state(&mut controller),
            ViewfinderPolicyState::BurstBypass,
            "ровно в срок"
        );
    }
}
