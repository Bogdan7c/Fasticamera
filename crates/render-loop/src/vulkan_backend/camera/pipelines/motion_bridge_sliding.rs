//! Правила скользящего ключевого кадра и вспомогательные функции статистики для [`super::MotionBridge`].

use camera_contract::frame_passport::{FrameCaptureMeta, RawFramePassport};
use camera_contract::geometry::PixelRect;
use camera_motion::{
    BufferPoint, CameraGeometry, DeviceMotionProfile, FrameStamp, MotionConfig, MotionEstimator, StreamGeometryFacts,
    TargetToReference,
};
use isp_vulkan::viewfinder::PreviewGridPlan;
use motion_vulkan::{InlineAlignDiagnostics, InlineAlignModel, InlineAlignStatus, InlineAlignmentSession};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{GyroSample, MotionRing};

use super::{GyroBase, MAX_CONFIRMED_BASE_AGE_NS};
use crate::vulkan_backend::camera::journal::sensor_delivery::GyroDeliveryFacts;
use crate::vulkan_backend::camera::viewfinder_stats::DenoiseStats;

const LOG_TARGET: &str = "fasticamera::render::denoise";

/// Порог сдвига центра кадра на превью (px), после которого текущий кадр становится новым ключевым кадром.
pub(super) const KEYFRAME_PROMOTE_PREVIEW_SHIFT_PX: f64 = 48.0;
/// Порог сдвига центра кадра в координатах сенсора (px): гарантирует смену ключевого кадра задолго до
/// предела совмещения 256 px даже на 12MP/50MP потоках.
pub(super) const KEYFRAME_PROMOTE_SENSOR_SHIFT_PX: f64 = 120.0;
/// Периодический предел кадров до обновления ключевого кадра (устраняет постепенный фотометрический дрейф).
pub(super) const KEYFRAME_PROMOTE_FRAMES: u32 = 45;
/// Порог углового дрейфа в окне превью для мягкой перевязки `SoftRebase` на GPU (`extent_and_flags.z = 2`).
pub(super) const GPU_REBASE_CORNER_DRIFT_PX: f32 = 64.0;
/// Поля по краям окна гироскопа (сдвиг часов + полуинтервал соседних отсчётов датчика).
const GYRO_WINDOW_MARGIN_NS: i64 = 35_000_000;

/// Произведение `exposure_sec * iso` кадра (`0.0`, если метаданные экспозиции недоступны).
pub(super) fn exposure_product_of(passport: &RawFramePassport) -> f32 {
    let FrameCaptureMeta::Paired(details) = &passport.capture else {
        return 0.0;
    };
    match (details.result.exposure_time, details.result.sensitivity_iso) {
        (Some(exp), Some(iso)) if !exp.is_zero() && iso > 0 => (exp.as_secs_f64() * f64::from(iso)) as f32,
        _ => 0.0,
    }
}

/// Проверяет, пора ли выдвинуть текущий кадр в новый ключевой кадр скользящей пирамиды совмещения.
pub(super) fn should_promote_keyframe(
    sensor_seed: &TargetToReference,
    preview_seed: &TargetToReference,
    valid_area: PixelRect,
    preview_plan: Option<&PreviewGridPlan>,
    frames_since_kf: u32,
) -> bool {
    if frames_since_kf >= KEYFRAME_PROMOTE_FRAMES {
        return true;
    }

    let sensor_cx = f64::from(valid_area.left) + 0.5 * f64::from(valid_area.size.width);
    let sensor_cy = f64::from(valid_area.top) + 0.5 * f64::from(valid_area.size.height);
    let mapped_sensor = sensor_seed.map(BufferPoint::new(sensor_cx, sensor_cy));
    let sensor_shift = (mapped_sensor.x - sensor_cx).hypot(mapped_sensor.y - sensor_cy);
    if sensor_shift >= KEYFRAME_PROMOTE_SENSOR_SHIFT_PX {
        return true;
    }

    let (pw, ph) = match preview_plan {
        Some(plan) => (
            f64::from(plan.output_cells.width) * 2.0,
            f64::from(plan.output_cells.height) * 2.0,
        ),
        None => (f64::from(valid_area.size.width), f64::from(valid_area.size.height)),
    };
    let prev_cx = 0.5 * pw;
    let prev_cy = 0.5 * ph;
    let mapped_prev = preview_seed.map(BufferPoint::new(prev_cx, prev_cy));
    let preview_shift = (mapped_prev.x - prev_cx).hypot(mapped_prev.y - prev_cy);
    preview_shift >= KEYFRAME_PROMOTE_PREVIEW_SHIFT_PX
}

/// Окно гироскопа кадра: отсчёты для решателя и факты доставки для журнала (из ОДНОГО чтения кольца).
pub(super) struct GyroIntervalRead {
    pub samples: Vec<GyroSample>,
    /// До какой метки прочитано и цело ли окно (запись-вход `sensor_delivery`, E143).
    pub delivery: GyroDeliveryFacts,
}

/// Выбирает сэмплы гироскопа на интервал от `anchor` до окончания чтения кадра `target`.
pub(super) fn read_gyro_samples_for_interval(
    ring: Option<&MotionRing>,
    anchor: &FrameStamp,
    target: &FrameStamp,
    geometry: &CameraGeometry,
) -> GyroIntervalRead {
    let Some(ring) = ring else {
        // Кольца нет: решатель получает пустое окно, и журнал называет его пустым.
        return GyroIntervalRead {
            samples: Vec::new(),
            delivery: GyroDeliveryFacts::NOTHING_READ,
        };
    };
    let clock_ns = geometry.clock_offset().as_nanos();
    let anchor_start = anchor.timing.exposure_start().as_nanos().saturating_add(clock_ns);
    let target_end = target
        .timing
        .exposure_start()
        .as_nanos()
        .saturating_add(target.timing.exposure().as_nanos() as i64)
        .saturating_add(target.timing.readout_skew().as_nanos() as i64)
        .saturating_add(clock_ns);
    let from = BoottimeNanos::from_nanos(anchor_start.saturating_sub(GYRO_WINDOW_MARGIN_NS));
    let to = BoottimeNanos::from_nanos(target_end.saturating_add(GYRO_WINDOW_MARGIN_NS));
    // ОДНО чтение: те же отсчёты идут решателю и в журнал, признак урезания взят под тем же замком кольца.
    let window = ring.read_window(from, to);
    GyroIntervalRead {
        delivery: GyroDeliveryFacts::of_window(&window),
        samples: window.samples,
    }
}

/// Записывает счётчики динамического совмещения и мягкой перевязки в диагностику видоискателя.
pub(super) fn record_solver_stats(stats: &mut DenoiseStats, diag: &InlineAlignDiagnostics) {
    if diag.did_promote_kf {
        stats.note_keyframe_promoted();
    }
    if diag.did_soft_rebase {
        stats.note_soft_rebase();
    }
    if diag.status == InlineAlignStatus::AppliedImageFit && diag.model == InlineAlignModel::Translation {
        stats.note_translation_fallback();
    }
    if diag.status == InlineAlignStatus::FallbackReset {
        stats.note_gpu_fallback_reset();
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct CachedEstimator {
    pub camera: camera_contract::ids::CameraId,
    pub stream_facts: StreamGeometryFacts,
    pub estimator: MotionEstimator,
}

pub(super) struct InlineAlignSet {
    pub session: InlineAlignmentSession,
    pub slots_in_use: Vec<bool>,
}

impl InlineAlignSet {
    pub(super) fn new(session: InlineAlignmentSession, frame_slots: usize) -> Self {
        Self {
            session,
            slots_in_use: vec![false; frame_slots],
        }
    }

    pub(super) fn is_in_flight(&self) -> bool {
        self.slots_in_use.iter().any(|&busy| busy)
    }
}

/// Собирает завершённые уходящие наборы `InlineAlignmentSession` после fence слота.
pub(super) fn collect_retiring_sets(retiring: &mut Vec<InlineAlignSet>, slot: usize) {
    for set in retiring.iter_mut() {
        if set.slots_in_use.get(slot).copied().unwrap_or(false) {
            set.slots_in_use[slot] = false;
            let _ = set.session.collect_slot(slot);
        }
    }
    retiring.retain(InlineAlignSet::is_in_flight);
}

/// Возвращает кэшированную или свежесобранную модель движения для потока камеры.
pub(super) fn resolve_cached_estimator<'a>(
    cache: &'a mut Option<CachedEstimator>,
    profile: Option<&DeviceMotionProfile>,
    motion_config: &MotionConfig,
    passport: &RawFramePassport,
) -> Option<&'a MotionEstimator> {
    let profile = profile?;
    let stream = &passport.stream;
    let facts = StreamGeometryFacts {
        sensor_orientation: stream.sensor_orientation,
        valid_area: stream.valid_area,
        sensor_area: stream.sensor_area,
    };
    let cache_hit = cache
        .as_ref()
        .is_some_and(|c| c.camera == stream.camera && c.stream_facts == facts);
    if !cache_hit {
        match profile.geometry_for(stream.camera.as_str(), &facts) {
            Ok(geom) => match MotionEstimator::new(motion_config.clone(), geom) {
                Ok(estimator) => {
                    *cache = Some(CachedEstimator {
                        camera: stream.camera.clone(),
                        stream_facts: facts,
                        estimator,
                    });
                }
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "оценка движения не создана");
                    return None;
                }
            },
            Err(error) => {
                tracing::debug!(target: LOG_TARGET, %error, camera = %stream.camera, "камеры нет в профиле движения");
                return None;
            }
        }
    }
    cache.as_ref().map(|c| &c.estimator)
}

impl super::MotionBridge {
    fn is_usable_base(base: &GyroBase, target: &FrameStamp) -> bool {
        base.stamp.stream == target.stream && target.timing.exposure_start() > base.stamp.timing.exposure_start()
    }

    /// Выбирает лучшую недавнюю базу: сначала GPU-подтверждённую (пока моложе 1,5 с), иначе последний шаг гироскопа.
    pub(super) fn select_gyro_base(&self, target: &FrameStamp) -> Option<&GyroBase> {
        if let Some(confirmed) = self.confirmed_base.as_ref()
            && Self::is_usable_base(confirmed, target)
        {
            let age_ns = target
                .timing
                .exposure_start()
                .as_nanos()
                .saturating_sub(confirmed.stamp.timing.exposure_start().as_nanos());
            if age_ns <= MAX_CONFIRMED_BASE_AGE_NS {
                return Some(confirmed);
            }
        }
        self.gyro_base
            .as_ref()
            .filter(|base| Self::is_usable_base(base, target))
    }

    /// Приостанавливает совмещение на время bypass (дневного или `StillBurst`), сохраняя живые буферы
    /// `InlineAlignmentSession` и подписку гироскопа, чтобы возврат на границе не вызывал переаллокаций.
    pub(in crate::vulkan_backend::camera) fn pause_preserving_vram(&mut self) {
        self.invalidate_anchor_for_bypass();
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::PixelSize;

    use super::*;

    fn test_area() -> PixelRect {
        PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 3072),
        }
    }

    #[test]
    fn keyframe_promotion_triggers_on_sensor_shift_preview_shift_and_frame_budget() {
        let area = test_area();
        let identity = TargetToReference::IDENTITY;
        assert!(!should_promote_keyframe(&identity, &identity, area, None, 0));
        assert!(!should_promote_keyframe(
            &TargetToReference::translation(47.0, 0.0),
            &TargetToReference::translation(47.0, 0.0),
            area,
            None,
            KEYFRAME_PROMOTE_FRAMES - 1,
        ));

        // 1. Порог числа кадров (`>= 45`).
        assert!(should_promote_keyframe(
            &identity,
            &identity,
            area,
            None,
            KEYFRAME_PROMOTE_FRAMES,
        ));
        // 2. Порог сдвига на превью (`>= 48 px`), даже если сдвиг сенсора меньше 120 px.
        assert!(should_promote_keyframe(
            &TargetToReference::translation(20.0, 0.0),
            &TargetToReference::translation(49.0, 0.0),
            area,
            None,
            1,
        ));
        // 3. Порог сдвига сенсора (`>= 120 px`), даже при мелком превью (< 48 px).
        assert!(should_promote_keyframe(
            &TargetToReference::translation(121.0, 0.0),
            &TargetToReference::translation(10.0, 0.0),
            area,
            None,
            1,
        ));
    }
}
