//! Живой контроллер видеостабилизации внутри `render-loop` (`сессия video 07`).
//!
//! Управляет:
//! * ленивыми подписками на 400 Гц гироскоп и вектор гравитации (поднимаются только при активной
//!   стабилизации и полностью отключаются при `Detach`/`Off`);
//! * бесшовной очередью [`LookAheadQueue`] на `RawFrameLease` без единой копии кадра на CPU;
//! * переводом выходных [`WarpGrid`] в GPU-буферы [`VideoWarpGrid`] и публикацией активного
//!   снимка в [`ActiveWarpGridSlot`] для точной обратной проекции тап-фокуса;
//! * полным доигрыванием хвоста при остановке (`flush_tail`) и нулевой утечкой лизингов при сбросе.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use ash::vk;
use camera_contract::frame_passport::{FrameCaptureMeta, RawFramePassport};
use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::ids::{CameraId, LensFacing};
use camera_contract::lens_shading::ValidAreaOnSensor;
use camera_motion::{
    BufferPoint, CameraGeometry, CameraGeometrySpec, ClockOffset, DeviceMotionProfile, FrameTiming, FrameTimingParts,
    GyroAxes, OpticalStabilization, StreamEpoch, StreamGeometryFacts, StreamKey, TargetToReference,
};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::video::VideoWarpGrid;
use raw_frame_stream::RawFrameLease;
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravityReading, GravitySample, GravitySubscription};
use shell_contract::motion::{GyroRequest, GyroSubscription, MotionRing, MotionSource, SensorRate};
use video_contract::{HorizonBehavior, StabilizationMode, StabilizationSettings};
use video_stabilization::{
    FrameStabilizationInput, OisCompensationMode, StabilizerConfig, StabilizerConfigSpec, StabilizerOutput,
    VideoStabilizer, WarpGrid,
};

use super::look_ahead::{LookAheadQueue, ReleasableLease};
use crate::viewfinder::{ActiveWarpGridSlot, ActiveWarpSnapshot, VideoStabilizationAttachConfig};

/// Частота гироскопа (запас поверх 402 Гц датчика с окном 5 с, как в `MotionBridge`).
const GYRO_RATE_HZ: u32 = 400;
const GYRO_RETAINED: Duration = Duration::from_secs(5);
const DEFAULT_EXPOSURE_FALLBACK: Duration = Duration::from_millis(8);
const GYRO_LOOKBACK_MARGIN_NS: i64 = 120_000_000;
const GYRO_LOOKAHEAD_MARGIN_NS: i64 = 40_000_000;

/// Минимальный паспорт кадра для стабилизатора (позволяет тестировать логику без живого `RawFrameLease`).
#[derive(Debug, Clone)]
pub(in crate::vulkan_backend::camera) struct StabilizerFrameMeta {
    pub camera: CameraId,
    pub stream_generation: StreamGeneration,
    pub valid_area: PixelRect,
    pub sensor_area: ValidAreaOnSensor,
    pub sensor_orientation: camera_contract::geometry::SensorOrientation,
    pub lens_facing: LensFacing,
    pub sensor_timestamp: camera_contract::capture_result::SensorTimestamp,
    pub exposure: Option<Duration>,
    pub readout_skew: Option<Duration>,
    pub screen_crop_rect: PixelRect,
    pub target_extent: vk::Extent2D,
}

impl StabilizerFrameMeta {
    /// Собирает описание кадра из паспорта живого [`RawFrameLease`].
    pub(in crate::vulkan_backend::camera) fn from_passport(
        passport: &RawFramePassport,
        stream_generation: StreamGeneration,
        screen_crop_rect: PixelRect,
        target_extent: vk::Extent2D,
    ) -> Self {
        let (exposure, readout_skew) = match &passport.capture {
            FrameCaptureMeta::Paired(details) => (details.result.exposure_time, details.result.rolling_shutter_skew),
            FrameCaptureMeta::Missing { .. } => (None, None),
        };
        let facing = match passport.stream.camera.as_str() {
            "1" => LensFacing::Front,
            _ => LensFacing::Back,
        };
        Self {
            camera: passport.stream.camera.clone(),
            stream_generation,
            valid_area: passport.stream.valid_area,
            sensor_area: passport.stream.sensor_area,
            sensor_orientation: passport.stream.sensor_orientation,
            lens_facing: facing,
            sensor_timestamp: passport.sensor_timestamp,
            exposure,
            readout_skew,
            screen_crop_rect,
            target_extent,
        }
    }
}

/// Результат подачи нового кадра в [`StabilizerCore`].
pub(in crate::vulkan_backend::camera) enum StabilizeIngest<L> {
    /// Кадр удержан внутри `LookAheadQueue` без копирования; экран/кодер ждут заполнения окна.
    Buffering,
    /// Окно готово: к отображению/кодированию выдаётся парный лизинг + готовая GPU-сетка варпа.
    Ready { lease: L, warp_grid: Option<VideoWarpGrid> },
}

/// Хвостовой кадр, вытолкнутый из стабилизатора при `flush()` (`Detach` / остановка).
pub(in crate::vulkan_backend::camera) struct FlushedStabilizerFrame<L> {
    pub lease: L,
    pub warp_grid: Option<VideoWarpGrid>,
}

/// Сводка диагностики стабилизатора для [`crate::viewfinder::VideoProbeSinkDiagnostics`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct StabilizerDiagnosticsSnapshot {
    pub active: bool,
    pub buffered_frames: u32,
    pub flushed_frames: u64,
    pub degraded_frames: u64,
}

/// Ошибка инициализации живого стабилизатора.
#[derive(Debug, Clone, thiserror::Error)]
pub(in crate::vulkan_backend::camera) enum StabilizerInitError {
    #[error("неверная конфигурация стабилизатора: {0}")]
    InvalidConfig(String),
}

/// Обобщённое ядро очереди look-ahead и траекторного стабилизатора (используется с [`RawFrameLease`] в проде
/// и с тестовым отслеживанием лизингов в модульных тестах).
pub(in crate::vulkan_backend::camera) struct StabilizerCore<L: ReleasableLease> {
    stabilizer: VideoStabilizer,
    queue: LookAheadQueue<L>,
    gyro: Option<GyroSubscription>,
    shared_gyro_ring: Option<Arc<MotionRing>>,
    motion_source: Option<Arc<dyn MotionSource>>,
    gravity: Option<GravitySubscription>,
    motion_profile: Option<Arc<DeviceMotionProfile>>,
    stab_margin_cells: (u32, u32),
    active_warp_slot: ActiveWarpGridSlot,
    last_gyro_ns: Option<i64>,
    next_frame_id: u64,
    flushed_frames: u64,
    degraded_frames: u64,
    frame_crops: std::collections::VecDeque<(u64, PixelRect, PixelSize)>,
}

/// Боевой контроллер стабилизатора видеопотока в [`super::video_probe::VideoProbeController`].
pub(in crate::vulkan_backend::camera) type VideoStabilizerRuntime = StabilizerCore<RawFrameLease>;

impl<L: ReleasableLease> StabilizerCore<L> {
    /// Создаёт контроллер стабилизации, лениво поднимая подписки на гироскоп и гравитацию
    /// или разделяя живое кольцо `existing_gyro_ring`, уже открытое шумодавом.
    pub(in crate::vulkan_backend::camera) fn new(
        config: VideoStabilizationAttachConfig,
        stab_margin_cells: (u32, u32),
        motion_source: Option<Arc<dyn MotionSource>>,
        existing_gyro_ring: Option<Arc<MotionRing>>,
        motion_profile: Option<Arc<DeviceMotionProfile>>,
        active_warp_slot: ActiveWarpGridSlot,
    ) -> Result<Self, StabilizerInitError> {
        let look_ahead = if config.mode == StabilizationMode::Off {
            0
        } else {
            config.look_ahead_frames.clamp(1, 6)
        };
        let spec = StabilizerConfigSpec {
            settings: StabilizationSettings {
                mode: config.mode,
                ..StabilizationSettings::default()
            },
            horizon_behavior: config.horizon_behavior,
            look_ahead_frames: look_ahead,
            ois_mode: config.ois_mode,
            horizon_leveling_crop_policy: config.horizon_crop_policy,
            orientation_hint: config.orientation_hint,
            ..StabilizerConfigSpec::default()
        };
        let validated =
            StabilizerConfig::new(spec).map_err(|err| StabilizerInitError::InvalidConfig(err.to_string()))?;

        // Датчики открываются ТОЛЬКО при активной стабилизации (решение VD9: при Off = 0 Вт расхода).
        // Если MotionBridge уже держит `ClaimedSensor::Gyro`, берём его кольцо напрямую без дублирования.
        let (gyro, shared_gyro_ring, gravity) = if config.mode != StabilizationMode::Off {
            let (gyro, shared_ring) = if let Some(ring) = existing_gyro_ring {
                (None, Some(ring))
            } else if let Some(source) = motion_source.as_ref() {
                let rate_hz = NonZeroU32::new(GYRO_RATE_HZ).unwrap_or(NonZeroU32::MIN);
                let gyro_req = GyroRequest {
                    rate: SensorRate::new(rate_hz),
                    retained: GYRO_RETAINED,
                };
                (source.start_gyro(gyro_req).ok(), None)
            } else {
                (None, None)
            };
            let gravity = if config.horizon_behavior != HorizonBehavior::Disabled
                && let Some(source) = motion_source.as_ref()
            {
                source.start_gravity().ok()
            } else {
                None
            };
            (gyro, shared_ring, gravity)
        } else {
            (None, None, None)
        };

        active_warp_slot.clear();
        Ok(Self {
            stabilizer: VideoStabilizer::new(validated),
            queue: LookAheadQueue::new(look_ahead.saturating_add(2).max(2)),
            gyro,
            shared_gyro_ring,
            motion_source,
            gravity,
            motion_profile,
            stab_margin_cells,
            active_warp_slot,
            last_gyro_ns: None,
            next_frame_id: 1,
            flushed_frames: 0,
            degraded_frames: 0,
            frame_crops: std::collections::VecDeque::with_capacity(look_ahead.saturating_add(2)),
        })
    }

    /// Возвращает собственное кольцо гироскопа стабилизатора, чтобы `MotionBridge` мог читать его без
    /// повторного захвата `ClaimedSensor::Gyro`.
    pub(in crate::vulkan_backend::camera) fn own_gyro_ring(&self) -> Option<Arc<MotionRing>> {
        self.gyro.as_ref().map(|sub| Arc::clone(sub.ring()))
    }

    /// Синхронизирует источник гироскопа с живым кольцом шумодава: подхватывает его или
    /// занимает `ClaimedSensor::Gyro` самостоятельно, если шумодав отключился на лету.
    pub(in crate::vulkan_backend::camera) fn sync_gyro_ring(&mut self, live_denoise_ring: Option<Arc<MotionRing>>) {
        if self.gyro.is_some() || self.stabilizer.config().settings().mode == StabilizationMode::Off {
            return;
        }
        if let Some(ring) = live_denoise_ring {
            self.shared_gyro_ring = Some(ring);
            return;
        }
        self.shared_gyro_ring = None;
        if let Some(source) = self.motion_source.as_ref() {
            let rate_hz = NonZeroU32::new(GYRO_RATE_HZ).unwrap_or(NonZeroU32::MIN);
            let gyro_req = GyroRequest {
                rate: SensorRate::new(rate_hz),
                retained: GYRO_RETAINED,
            };
            if let Ok(sub) = source.start_gyro(gyro_req) {
                self.gyro = Some(sub);
            }
        }
    }

    /// Передаёт в стабилизатор свежие показания гироскопа вручную (для детерминированных ПК-тестов).
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn ingest_gyro_samples_for_test(
        &mut self,
        samples: &[shell_contract::motion::GyroSample],
    ) {
        self.stabilizer.ingest_gyro_samples(samples);
    }

    /// Подаёт очередной кадр в стабилизатор; возвращает либо `Buffering`, либо готовый кадр с его сеткой варпа.
    pub(in crate::vulkan_backend::camera) fn ingest_frame(
        &mut self,
        lease: L,
        meta: &StabilizerFrameMeta,
        image_alignment: Option<TargetToReference>,
    ) -> StabilizeIngest<L> {
        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.saturating_add(1);

        let Some(geometry) = resolve_camera_geometry(
            self.motion_profile.as_deref(),
            meta,
            self.stabilizer.config().ois_mode(),
        ) else {
            self.degraded_frames = self.degraded_frames.saturating_add(1);
            return StabilizeIngest::Ready { lease, warp_grid: None };
        };
        let Ok(timing) = FrameTiming::new(FrameTimingParts {
            exposure_start: meta.sensor_timestamp,
            exposure: meta.exposure.unwrap_or(DEFAULT_EXPOSURE_FALLBACK),
            readout_skew: meta.readout_skew.unwrap_or(Duration::ZERO),
            rows: meta.valid_area.size.height.max(1),
        }) else {
            self.degraded_frames = self.degraded_frames.saturating_add(1);
            return StabilizeIngest::Ready { lease, warp_grid: None };
        };

        self.pull_gyro_into_stabilizer(&timing, &geometry);
        let gravity_sample = read_latest_gravity(self.gravity.as_ref());
        let output_extent = PixelSize::new(meta.target_extent.width.max(2), meta.target_extent.height.max(2));
        // В 4K `Native1x1` шумодав обрабатывает полосу вокруг центра с полями `stab_margin_cells`
        // (например, 4096×2736 внутри 4096×3072): ограничиваем сетку варпа именно этой полосой,
        // чтобы края не уходили в жёсткий clamp на границе `CleanedCellImage`.
        let active_rect = compute_active_source_rect(meta.valid_area, output_extent, self.stab_margin_cells);
        self.stabilizer.set_active_source_rect(active_rect);

        let input = FrameStabilizationInput {
            frame_id,
            stream: StreamKey {
                camera: meta.camera.clone(),
                epoch: StreamEpoch(meta.stream_generation.0),
            },
            geometry,
            valid_area: meta.valid_area,
            output_extent,
            timing,
            image_alignment,
            user_zoom_crop: Some(meta.screen_crop_rect),
            lens_facing: Some(meta.lens_facing),
        };

        self.queue.push(frame_id, lease);
        self.push_crop_meta(frame_id, meta.screen_crop_rect, meta.sensor_area.active_array);

        let out = self.stabilizer.push_frame(input, gravity_sample);
        self.map_output_to_ingest(out)
    }

    /// Выталкивает весь оставшийся хвост очереди `look-ahead` (при остановке записи `Detach`)
    /// и возвращает парные лизинги в строгом порядке FIFO, гарантируя 0 утечек.
    pub(in crate::vulkan_backend::camera) fn flush_tail(&mut self) -> Vec<FlushedStabilizerFrame<L>> {
        let outputs = self.stabilizer.flush();
        let mut flushed = Vec::with_capacity(outputs.len());
        for out in outputs {
            if let StabilizeIngest::Ready { lease, warp_grid } = self.map_output_to_ingest(out) {
                self.flushed_frames = self.flushed_frames.saturating_add(1);
                flushed.push(FlushedStabilizerFrame { lease, warp_grid });
            }
        }
        // Если какие-то лизинги не получили выхода (например, при нештатном рассинхроне), отпускаем явно.
        let _ = self.queue.clear_and_release();
        self.frame_crops.clear();
        self.active_warp_slot.clear();
        flushed
    }

    /// Немедленно отпускает все удержанные лизинги при обрыве потока или аварийном завершении сессии.
    pub(in crate::vulkan_backend::camera) fn abort_and_release(&mut self) -> u64 {
        self.stabilizer.reset();
        self.frame_crops.clear();
        self.active_warp_slot.clear();
        self.queue.clear_and_release()
    }

    /// Снимок текущей диагностики стабилизатора.
    pub(in crate::vulkan_backend::camera) fn diagnostics(&self) -> StabilizerDiagnosticsSnapshot {
        StabilizerDiagnosticsSnapshot {
            active: self.stabilizer.config().settings().mode != StabilizationMode::Off,
            buffered_frames: u32::try_from(self.queue.len()).unwrap_or(u32::MAX),
            flushed_frames: self.flushed_frames,
            degraded_frames: self.degraded_frames,
        }
    }

    fn pull_gyro_into_stabilizer(&mut self, timing: &FrameTiming, geometry: &CameraGeometry) {
        let Some(ring) = self
            .gyro
            .as_ref()
            .map(GyroSubscription::ring)
            .or(self.shared_gyro_ring.as_ref())
        else {
            return;
        };
        let clock = geometry.clock_offset();
        let start_ns = timing
            .exposure_start()
            .as_nanos()
            .saturating_add(clock.as_nanos())
            .saturating_sub(GYRO_LOOKBACK_MARGIN_NS);
        let end_ns = timing
            .row_mid_exposure_nanos(f64::from(timing.rows().saturating_sub(1)), clock)
            .round() as i64;
        let query_to = end_ns.saturating_add(GYRO_LOOKAHEAD_MARGIN_NS);
        let query_from = self.last_gyro_ns.map_or(start_ns, |prev| prev.min(start_ns));
        if query_to >= query_from {
            self.stabilizer.ingest_gyro_ring(
                ring,
                BoottimeNanos::from_nanos(query_from),
                BoottimeNanos::from_nanos(query_to),
            );
            self.last_gyro_ns = Some(query_to);
        }
    }

    fn push_crop_meta(&mut self, frame_id: u64, crop: PixelRect, sensor_area: PixelSize) {
        if self.frame_crops.len() >= 16 {
            let _ = self.frame_crops.pop_front();
        }
        self.frame_crops.push_back((frame_id, crop, sensor_area));
    }

    fn take_crop_meta(&mut self, frame_id: u64) -> Option<(PixelRect, PixelSize)> {
        let pos = self.frame_crops.iter().position(|(id, _, _)| *id == frame_id)?;
        for _ in 0..pos {
            let _ = self.frame_crops.pop_front();
        }
        self.frame_crops.pop_front().map(|(_, crop, area)| (crop, area))
    }

    fn map_output_to_ingest(&mut self, output: StabilizerOutput) -> StabilizeIngest<L> {
        let sf = match output {
            StabilizerOutput::Buffering { .. } => return StabilizeIngest::Buffering,
            StabilizerOutput::Ready(sf) | StabilizerOutput::Passthrough(sf) => sf,
            StabilizerOutput::Degraded { frame, .. } => {
                self.degraded_frames = self.degraded_frames.saturating_add(1);
                frame
            }
        };
        let Some(lease) = self.queue.pop_by_id(sf.frame_id) else {
            return StabilizeIngest::Buffering;
        };
        let warp_grid = convert_warp_grid(&sf.warp_grid).ok();
        if let Some((crop_rect, active_array_size)) = self.take_crop_meta(sf.frame_id) {
            self.active_warp_slot.set(ActiveWarpSnapshot {
                grid: Arc::new(sf.warp_grid),
                crop_rect,
                active_array_size,
            });
        }
        StabilizeIngest::Ready { lease, warp_grid }
    }
}

fn read_latest_gravity(sub: Option<&GravitySubscription>) -> Option<GravitySample> {
    let sub = sub?;
    match sub.slot().read() {
        GravityReading::Latest { sample, .. } => Some(sample),
        GravityReading::NoSampleYet => None,
    }
}

fn resolve_camera_geometry(
    profile: Option<&DeviceMotionProfile>,
    meta: &StabilizerFrameMeta,
    ois_mode: OisCompensationMode,
) -> Option<CameraGeometry> {
    if let Some(profile) = profile {
        let facts = StreamGeometryFacts {
            sensor_orientation: meta.sensor_orientation,
            valid_area: meta.valid_area,
            sensor_area: meta.sensor_area,
        };
        if let Ok(geom) = profile.geometry_for(meta.camera.as_str(), &facts) {
            return Some(geom);
        }
    }
    let w = f64::from(meta.valid_area.size.width.max(2));
    let h = f64::from(meta.valid_area.size.height.max(2));
    let stabilization = match ois_mode {
        OisCompensationMode::PureGyro => OpticalStabilization::Absent,
        OisCompensationMode::HybridWithOis => OpticalStabilization::ActiveUnreported,
    };
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: (w * 0.85).max(100.0),
        principal_point: BufferPoint::new(
            f64::from(meta.valid_area.left) + w * 0.5,
            f64::from(meta.valid_area.top) + h * 0.5,
        ),
        gyro_axes: GyroAxes::derived(meta.sensor_orientation, meta.lens_facing),
        stabilization,
        clock_offset: ClockOffset::ZERO,
    })
    .ok()
}

/// Возвращает активную очищенную область `CleanedCellImage` для `4K Native1x1` (совпадает
/// с веткой `near_1x1_for_4k` в `isp_vulkan::viewfinder::preview_grid_video::resolve_video_warp`);
/// в `1080p/720p AreaBox` шумодав покрывает всю `valid_area`, поэтому возвращает `None`.
fn compute_active_source_rect(
    valid_area: PixelRect,
    target_extent: PixelSize,
    stab_margin_cells: (u32, u32),
) -> Option<PixelRect> {
    let src_cw = valid_area.size.width / 2;
    let src_ch = valid_area.size.height / 2;
    let tgt_long_c = target_extent.width.max(target_extent.height) / 2;
    let tgt_short_c = target_extent.width.min(target_extent.height) / 2;
    let (tgt_cw, tgt_ch) = if src_cw >= src_ch {
        (tgt_long_c, tgt_short_c)
    } else {
        (tgt_short_c, tgt_long_c)
    };
    let near_1x1_for_4k = src_cw >= tgt_cw && src_ch >= tgt_ch && src_cw * 4 <= tgt_cw * 5;
    if !near_1x1_for_4k {
        return None;
    }
    let max_mx = (src_cw - tgt_cw) / 2;
    let max_my = (src_ch - tgt_ch) / 2;
    let mx = stab_margin_cells.0.min(max_mx);
    let my = stab_margin_cells.1.min(max_my);
    let out_cw = tgt_cw + 2 * mx;
    let out_ch = tgt_ch + 2 * my;
    let off_cx = (src_cw - out_cw) / 2;
    let off_cy = (src_ch - out_ch) / 2;
    Some(PixelRect {
        left: valid_area.left + off_cx * 2,
        top: valid_area.top + off_cy * 2,
        size: PixelSize::new(out_cw * 2, out_ch * 2),
    })
}

/// Переводит нейтральный [`WarpGrid`] из `video-stabilization` в GPU-буфер [`VideoWarpGrid`].
pub(in crate::vulkan_backend::camera) fn convert_warp_grid(grid: &WarpGrid) -> Result<VideoWarpGrid, String> {
    let cols = u32::try_from(grid.cols()).map_err(|_| "переполнение cols сетки варпа".to_owned())?;
    let rows = u32::try_from(grid.rows()).map_err(|_| "переполнение rows сетки варпа".to_owned())?;
    VideoWarpGrid::new(cols, rows, grid.sensor_uv().to_vec()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "тест")]
    use std::sync::atomic::{AtomicU64, Ordering};

    use camera_contract::capture_result::SensorTimestamp;
    use camera_contract::geometry::SensorOrientation;
    use shell_contract::motion::{AngularVelocity, GyroSample};
    use video_stabilization::HorizonLevelingCropPolicy;

    use super::*;

    struct TrackedLease {
        frame_seq: u64,
        rendered: Arc<AtomicU64>,
        released_unused: Arc<AtomicU64>,
        finished: bool,
    }

    impl TrackedLease {
        fn finish_render(mut self) {
            self.finished = true;
            self.rendered.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl ReleasableLease for TrackedLease {
        fn release_unused(mut self) {
            self.finished = true;
            self.released_unused.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Drop for TrackedLease {
        fn drop(&mut self) {
            if !self.finished {
                self.released_unused.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn meta_at(ts_ns: i64) -> StabilizerFrameMeta {
        StabilizerFrameMeta {
            camera: CameraId::new("2").expect("cam2"),
            stream_generation: StreamGeneration(1),
            valid_area: PixelRect {
                left: 0,
                top: 0,
                size: PixelSize::new(4096, 3072),
            },
            sensor_area: ValidAreaOnSensor {
                active_array: PixelSize::new(4096, 3072),
                rect: PixelRect {
                    left: 0,
                    top: 0,
                    size: PixelSize::new(4096, 3072),
                },
            },
            sensor_orientation: SensorOrientation::Degrees90,
            lens_facing: LensFacing::Back,
            sensor_timestamp: SensorTimestamp::from_nanos(ts_ns),
            exposure: Some(Duration::from_millis(8)),
            readout_skew: Some(Duration::from_millis(12)),
            screen_crop_rect: PixelRect {
                left: 0,
                top: 384,
                size: PixelSize::new(4096, 2304),
            },
            target_extent: vk::Extent2D {
                width: 3840,
                height: 2160,
            },
        }
    }

    #[test]
    fn buffers_five_frames_emits_in_fifo_flushes_tail_and_leaks_zero_leases() {
        let rendered = Arc::new(AtomicU64::new(0));
        let unused = Arc::new(AtomicU64::new(0));
        let warp_slot = ActiveWarpGridSlot::default();
        let cfg = VideoStabilizationAttachConfig {
            mode: StabilizationMode::Action,
            look_ahead_frames: 5,
            horizon_behavior: HorizonBehavior::Disabled,
            ois_mode: OisCompensationMode::HybridWithOis,
            horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
            ..Default::default()
        };
        let mut runtime =
            StabilizerCore::<TrackedLease>::new(cfg, (64, 144), None, None, None, warp_slot.clone()).unwrap();

        // Питаем гироскоп на 20 кадров вперёд (60 Гц = 16.667 мс).
        let gyro: Vec<GyroSample> = (0..120)
            .map(|i| GyroSample {
                time: BoottimeNanos::from_nanos(i * 2_500_000),
                velocity: AngularVelocity {
                    x_rad_per_s: 0.05,
                    y_rad_per_s: -0.02,
                    z_rad_per_s: 0.01,
                },
            })
            .collect();
        runtime.ingest_gyro_samples_for_test(&gyro);

        // Подаём 8 кадров: первые 5 накапливаются, кадры 6..8 выдают лизинги 0..2.
        let mut emitted_seqs = Vec::new();
        for seq in 0..8_u64 {
            let lease = TrackedLease {
                frame_seq: seq,
                rendered: Arc::clone(&rendered),
                released_unused: Arc::clone(&unused),
                finished: false,
            };
            let ts_ns = ((seq as i64) + 1) * 16_666_667;
            match runtime.ingest_frame(lease, &meta_at(ts_ns), None) {
                StabilizeIngest::Buffering => assert!(seq < 5, "ожидалась выдача после look_ahead=5"),
                StabilizeIngest::Ready { lease, warp_grid } => {
                    assert!(warp_grid.is_some());
                    emitted_seqs.push(lease.frame_seq);
                    lease.finish_render();
                }
            }
        }
        assert_eq!(emitted_seqs, vec![0, 1, 2]);
        assert!(
            warp_slot.snapshot().is_some(),
            "активный снимок варпа опубликован для тап-фокуса"
        );
        assert_eq!(runtime.diagnostics().buffered_frames, 5);

        // Остановка записи (`flush_tail`) доигрывает оставшиеся 5 кадров в строгом FIFO.
        let tail = runtime.flush_tail();
        assert_eq!(tail.len(), 5);
        for (expected_seq, item) in (3..8_u64).zip(tail) {
            assert_eq!(item.lease.frame_seq, expected_seq);
            assert!(item.warp_grid.is_some());
            item.lease.finish_render();
        }
        assert_eq!(runtime.diagnostics().buffered_frames, 0);
        assert_eq!(runtime.diagnostics().flushed_frames, 5);
        assert!(
            warp_slot.snapshot().is_none(),
            "после flush активная сетка сбрасывается"
        );
        assert_eq!(rendered.load(Ordering::Relaxed), 8);
        assert_eq!(unused.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn look_ahead_3_buffers_three_frames_and_flushes_three() {
        let rendered = Arc::new(AtomicU64::new(0));
        let unused = Arc::new(AtomicU64::new(0));
        let warp_slot = ActiveWarpGridSlot::default();
        let cfg = VideoStabilizationAttachConfig {
            mode: StabilizationMode::Action,
            look_ahead_frames: 3,
            horizon_behavior: HorizonBehavior::Disabled,
            ois_mode: OisCompensationMode::HybridWithOis,
            horizon_crop_policy: HorizonLevelingCropPolicy::FixedScale,
            ..Default::default()
        };
        let mut runtime = StabilizerCore::<TrackedLease>::new(cfg, (64, 456), None, None, None, warp_slot).unwrap();
        let gyro: Vec<GyroSample> = (0..60)
            .map(|i| GyroSample {
                time: BoottimeNanos::from_nanos(i * 2_500_000),
                velocity: AngularVelocity {
                    x_rad_per_s: 0.03,
                    y_rad_per_s: -0.02,
                    z_rad_per_s: 0.01,
                },
            })
            .collect();
        runtime.ingest_gyro_samples_for_test(&gyro);

        for seq in 0..5_u64 {
            let lease = TrackedLease {
                frame_seq: seq,
                rendered: Arc::clone(&rendered),
                released_unused: Arc::clone(&unused),
                finished: false,
            };
            match runtime.ingest_frame(lease, &meta_at(((seq as i64) + 1) * 16_666_667), None) {
                StabilizeIngest::Buffering => assert!(seq < 3),
                StabilizeIngest::Ready { lease, warp_grid } => {
                    assert!(warp_grid.is_some());
                    lease.finish_render();
                }
            }
        }
        assert_eq!(runtime.diagnostics().buffered_frames, 3);
        let tail = runtime.flush_tail();
        assert_eq!(tail.len(), 3);
        for item in tail {
            assert!(item.warp_grid.is_some());
            item.lease.finish_render();
        }
        assert_eq!(rendered.load(Ordering::Relaxed), 5);
        assert_eq!(unused.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn abort_releases_all_buffered_leases_without_leaks() {
        let rendered = Arc::new(AtomicU64::new(0));
        let unused = Arc::new(AtomicU64::new(0));
        let warp_slot = ActiveWarpGridSlot::default();
        let cfg = VideoStabilizationAttachConfig {
            mode: StabilizationMode::Horizon,
            look_ahead_frames: 5,
            horizon_behavior: HorizonBehavior::Leveling,
            ois_mode: OisCompensationMode::PureGyro,
            horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
            ..Default::default()
        };
        let mut runtime =
            StabilizerCore::<TrackedLease>::new(cfg, (64, 144), None, None, None, warp_slot.clone()).unwrap();
        for seq in 0..4_u64 {
            let lease = TrackedLease {
                frame_seq: seq,
                rendered: Arc::clone(&rendered),
                released_unused: Arc::clone(&unused),
                finished: false,
            };
            assert!(matches!(
                runtime.ingest_frame(lease, &meta_at(((seq as i64) + 1) * 16_666_667), None),
                StabilizeIngest::Buffering
            ));
        }
        let released_count = runtime.abort_and_release();
        assert_eq!(released_count, 4);
        assert_eq!(unused.load(Ordering::Relaxed), 4);
        assert_eq!(rendered.load(Ordering::Relaxed), 0);
        assert!(warp_slot.snapshot().is_none());
    }

    #[test]
    fn shares_existing_denoise_gyro_ring_without_starting_second_subscription() {
        let rendered = Arc::new(AtomicU64::new(0));
        let unused = Arc::new(AtomicU64::new(0));
        let warp_slot = ActiveWarpGridSlot::default();
        let shared_ring = Arc::new(MotionRing::new(std::num::NonZeroUsize::new(256).unwrap()));
        for i in 0..120 {
            shared_ring.push(GyroSample {
                time: BoottimeNanos::from_nanos(i * 2_500_000),
                velocity: AngularVelocity {
                    x_rad_per_s: 0.02,
                    y_rad_per_s: -0.01,
                    z_rad_per_s: 0.03,
                },
            });
        }
        let cfg = VideoStabilizationAttachConfig {
            mode: StabilizationMode::Action,
            look_ahead_frames: 5,
            horizon_behavior: HorizonBehavior::Disabled,
            ois_mode: OisCompensationMode::HybridWithOis,
            horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
            ..Default::default()
        };
        let mut runtime =
            StabilizerCore::<TrackedLease>::new(cfg, (64, 144), None, Some(Arc::clone(&shared_ring)), None, warp_slot)
                .unwrap();
        assert!(
            runtime.own_gyro_ring().is_none(),
            "при разделении внешнего кольца вторая подписка не создаётся"
        );

        for seq in 0..6_u64 {
            let lease = TrackedLease {
                frame_seq: seq,
                rendered: Arc::clone(&rendered),
                released_unused: Arc::clone(&unused),
                finished: false,
            };
            let ts_ns = ((seq as i64) + 1) * 16_666_667;
            if let StabilizeIngest::Ready { lease, warp_grid } = runtime.ingest_frame(lease, &meta_at(ts_ns), None) {
                assert!(warp_grid.is_some());
                lease.finish_render();
            }
        }
        for item in runtime.flush_tail() {
            item.lease.finish_render();
        }
        assert_eq!(runtime.diagnostics().degraded_frames, 0);
        assert_eq!(runtime.diagnostics().flushed_frames, 5);
        assert_eq!(rendered.load(Ordering::Relaxed), 6);
    }
}
