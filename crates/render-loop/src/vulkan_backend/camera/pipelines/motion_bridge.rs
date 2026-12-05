//! Мост между потоком рендера, гироскопом (`camera-motion`) и встроенным GPU-совмещением (`motion-vulkan`).
//!
//! Отвечает за три вещи:
//! 1. Ленивая подписка на гироскоп [`GyroSubscription`] (работает ТОЛЬКО при включённом шумодаве)
//!    и ленивая GPU-сессия [`InlineAlignmentSession`] (живёт ТОЛЬКО при [`ViewfinderDenoiseAlignment::GyroAndImage`];
//!    в `GyroOnly` и `Off` уходит в безопасный отложенный сброс по слотам и освобождается в 0 байт VRAM).
//! 2. Чисто CPU-подготовка предсказания гироскопа на кадр (`prepare_alignment`, без `vkWaitForFences`)
//!    с переводом матрицы в плоскость превью [`denoise_vulkan::FusedDenoiser`] (`transform_sensor_to_preview`).
//! 3. Запись встроенного GPU-совмещения (`record_inline_stage`) в тот же командный буфер между
//!    Проходом 1 и Проходом 2 `FusedDenoiser` и отслеживание динамических рестартов (`FallbackReset`) после fence.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::frame_passport::RawFramePassport;
use camera_contract::geometry::PixelSize;
use camera_motion::{
    CameraGeometry, DeviceMotionProfile, FrameStamp, MotionAnswer, MotionConfig, MotionEstimator, NoMotionReason,
    PixelDistance, StreamGeometryFacts, TargetToReference,
};
use denoise_model::{AlignmentUse, FrameAlignment, PlaneTransform};
use denoise_vulkan::{InlineAlignPatch, InlineAlignmentStage};
use gpu_vulkan::context::GpuContext;
use isp_vulkan::quality::{QualityError, StreamGeneration};
use isp_vulkan::viewfinder::PreviewGridPlan;
use motion_vulkan::{InlineAlignRequest, InlineAlignStatus, InlineAlignmentSession};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{GyroRequest, GyroSubscription, MotionRing, MotionSource, SensorRate};

#[path = "motion_bridge_mapping.rs"]
mod mapping;

pub use mapping::transform_sensor_to_preview;
use mapping::{conjugate_sensor_to_preview, frame_stamp_of, preview_mapping, recover_sensor_transform_from_gpu_fit};

use crate::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
use crate::vulkan_backend::camera::viewfinder_stats::DenoiseStats;

const LOG_TARGET: &str = "fasticamera::render::denoise";

/// Частота опроса гироскопа для шумодава видоискателя (запас над 402 Гц датчика, окно 5 с).
const GYRO_RATE_HZ: u32 = 400;
const GYRO_RETAINED: Duration = Duration::from_secs(5);
/// Поля по краям окна гироскопа (сдвиг часов + полуинтервал соседних отсчётов датчика).
const GYRO_WINDOW_MARGIN_NS: i64 = 35_000_000;
/// Возраст подтверждённой GPU-базы, после которого переходим на свежий пошаговый отсчёт гироскопа (меньше `GYRO_RETAINED`).
const MAX_CONFIRMED_BASE_AGE_NS: i64 = 1_500_000_000;

/// План встроенного GPU-совмещения, подготовленный на CPU и исполняемый внутри `record_frame`.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) enum InlineAlignPlan {
    Skip,
    AnchorOnly,
    Align {
        seed_preview: TargetToReference,
        eval_point_preview: (f64, f64),
        alignment_tolerance_px: f64,
        gyro_fallback_allowed: bool,
        preview_mapping: (f64, f64, f64, f64),
    },
}

/// Решение о движении и план встроенного GPU-совмещения, подготовленные на CPU до записи команд.
pub(in crate::vulkan_backend::camera) struct PreparedMotion {
    pub alignment: FrameAlignment,
    pub target_stamp: Option<FrameStamp>,
    /// Подтверждённый гироскопом перенос `target -> anchor` в координатах сенсора для следующего шага.
    pub sensor_to_anchor: Option<TargetToReference>,
    pub inline_plan: InlineAlignPlan,
}

#[derive(Clone)]
struct GyroBase {
    stamp: FrameStamp,
    to_anchor: TargetToReference,
}

#[derive(Clone)]
struct SlotAlignMeta {
    anchor_generation: u64,
    stamp: FrameStamp,
    mapping: (f64, f64, f64, f64),
    anchor_origin_cells: [i32; 2],
}

#[derive(Clone, PartialEq)]
struct CachedEstimator {
    camera: camera_contract::ids::CameraId,
    stream_facts: StreamGeometryFacts,
    estimator: MotionEstimator,
}

struct InlineAlignSet {
    session: InlineAlignmentSession,
    slots_in_use: Vec<bool>,
}

impl InlineAlignSet {
    fn new(session: InlineAlignmentSession, frame_slots: usize) -> Self {
        Self {
            session,
            slots_in_use: vec![false; frame_slots],
        }
    }

    fn is_in_flight(&self) -> bool {
        self.slots_in_use.iter().any(|&busy| busy)
    }
}

/// Владелец живой подписки гироскопа, `InlineAlignmentSession` и опорной базы шагового совмещения.
pub(in crate::vulkan_backend::camera) struct MotionBridge {
    context: GpuContext,
    frame_slots: usize,
    motion_profile: Option<Arc<DeviceMotionProfile>>,
    motion_source: Option<Arc<dyn MotionSource>>,
    /// Общее кольцо гироскопа видоискателя (используется снимком без повторного `start_gyro`).
    external_gyro_ring: Option<Arc<MotionRing>>,
    motion_config: MotionConfig,
    gyro_sub: Option<GyroSubscription>,
    gyro_failed: bool,
    live_align: Option<InlineAlignSet>,
    retiring_align: Vec<InlineAlignSet>,
    estimator_cache: Option<CachedEstimator>,
    anchor_stamp: Option<FrameStamp>,
    /// Последний кадр, чьё смещение к якорю подтверждено GPU-решателем (снимает дрейф гироскопа).
    confirmed_base: Option<GyroBase>,
    /// Последний успешно отправленный кадр с интегрированным гироскопом (не даёт базе устареть > 5 с).
    gyro_base: Option<GyroBase>,
    anchor_generation: u64,
    slot_meta: Vec<Option<SlotAlignMeta>>,
}

impl MotionBridge {
    pub(in crate::vulkan_backend::camera) fn new(
        context: &GpuContext,
        frame_slots: usize,
        motion_profile: Option<Arc<DeviceMotionProfile>>,
        motion_source: Option<Arc<dyn MotionSource>>,
    ) -> Self {
        Self {
            context: context.clone(),
            frame_slots,
            motion_profile,
            motion_source,
            external_gyro_ring: None,
            motion_config: MotionConfig::default(),
            gyro_sub: None,
            gyro_failed: false,
            live_align: None,
            retiring_align: Vec::new(),
            estimator_cache: None,
            anchor_stamp: None,
            confirmed_base: None,
            gyro_base: None,
            anchor_generation: 0,
            slot_meta: vec![None; frame_slots],
        }
    }

    /// Возвращает активное кольцо гироскопа (собственной подписки видоискателя или внешнее).
    pub(in crate::vulkan_backend::camera) fn gyro_ring(&self) -> Option<Arc<MotionRing>> {
        self.gyro_sub
            .as_ref()
            .map(|sub| Arc::clone(sub.ring()))
            .or_else(|| self.external_gyro_ring.clone())
    }

    /// Передаёт общее кольцо гироскопа без создания второй подписки на `MotionSource`.
    pub(in crate::vulkan_backend::camera) fn set_external_gyro_ring(&mut self, ring: Option<Arc<MotionRing>>) {
        self.external_gyro_ring = ring;
    }

    /// Синхронизирует живые ресурсы движения (гироскоп и встроенное GPU-совмещение) с режимом и политикой.
    pub(in crate::vulkan_backend::camera) fn sync_mode(
        &mut self,
        mode: ViewfinderDenoiseMode,
        policy: ViewfinderDenoiseAlignment,
    ) {
        if !mode.is_enabled() {
            // При выключении шумодава останавливаем и гироскоп, и GPU-совмещение (0 мА, 0 байт VRAM после слотов).
            self.gyro_sub = None;
            self.gyro_failed = false;
            self.retire_live();
            self.invalidate_anchor();
            return;
        }

        if self.gyro_sub.is_none()
            && !self.gyro_failed
            && let Some(source) = self.motion_source.as_ref()
            && let Some(rate) = std::num::NonZeroU32::new(GYRO_RATE_HZ).map(SensorRate::new)
        {
            match source.start_gyro(GyroRequest {
                rate,
                retained: GYRO_RETAINED,
            }) {
                Ok(sub) => self.gyro_sub = Some(sub),
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "гироскоп для шумодава не запущен");
                    self.gyro_failed = true;
                }
            }
        }

        match policy {
            ViewfinderDenoiseAlignment::GyroOnly => {
                // Безопасно убираем сессию совмещения после завершения занятых слотов (в 0 байт).
                self.retire_live();
            }
            ViewfinderDenoiseAlignment::GyroAndImage => {
                if self.live_align.is_none() {
                    match InlineAlignmentSession::new(&self.context, self.frame_slots) {
                        Ok(session) => {
                            self.live_align = Some(InlineAlignSet::new(session, self.frame_slots));
                            // Опорный штамп без пирамиды мог остаться от GyroOnly: перестроим опору с кадра.
                            self.invalidate_anchor();
                        }
                        Err(error) => {
                            tracing::warn!(target: LOG_TARGET, %error, "GPU-совмещение не создано, откат на гироскоп");
                        }
                    }
                }
            }
        }
    }

    /// Память GPU, удерживаемая `InlineAlignmentSession` (включая уходящие слоты).
    pub(super) fn alignment_memory_bytes(&self) -> u64 {
        let live = self.live_align.as_ref().map_or(0, |s| s.session.memory_bytes());
        let retiring: u64 = self.retiring_align.iter().map(|s| s.session.memory_bytes()).sum();
        live + retiring
    }

    /// Сбрасывает опорный кадр и пирамиду при смене потока/камеры/сетки превью.
    pub(in crate::vulkan_backend::camera) fn invalidate_anchor(&mut self) {
        self.anchor_stamp = None;
        self.confirmed_base = None;
        self.gyro_base = None;
        self.anchor_generation = self.anchor_generation.wrapping_add(1);
        self.slot_meta.fill(None);
        if let Some(set) = self.live_align.as_mut() {
            set.session.clear_anchor();
        }
    }

    fn retire_live(&mut self) {
        if let Some(prev) = self.live_align.take()
            && prev.is_in_flight()
        {
            self.retiring_align.push(prev);
        }
    }

    fn mark_in_flight(&mut self, slot: usize, meta: Option<SlotAlignMeta>) {
        if let Some(set) = self.live_align.as_mut()
            && let Some(busy) = set.slots_in_use.get_mut(slot)
        {
            *busy = true;
        }
        if let Some(slot_entry) = self.slot_meta.get_mut(slot) {
            *slot_entry = meta;
        }
    }

    fn is_usable_base(base: &GyroBase, target: &FrameStamp) -> bool {
        base.stamp.stream == target.stream && target.timing.exposure_start() > base.stamp.timing.exposure_start()
    }

    /// Выбирает лучшую недавнюю базу: сначала GPU-подтверждённую (пока моложе 1,5 с), иначе последний шаг гироскопа.
    fn select_gyro_base(&self, target: &FrameStamp) -> Option<&GyroBase> {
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

    /// Чисто на CPU готовит предсказание гироскопа и план встроенного GPU-совмещения (без `vkWaitForFences`).
    pub(in crate::vulkan_backend::camera) fn prepare_alignment(
        &mut self,
        passport: &RawFramePassport,
        stream_gen: StreamGeneration,
        preview_plan: Option<&PreviewGridPlan>,
        policy: ViewfinderDenoiseAlignment,
        alignment_tolerance_px: f64,
    ) -> PreparedMotion {
        let target_stamp = frame_stamp_of(passport, stream_gen);
        let inline_active = policy == ViewfinderDenoiseAlignment::GyroAndImage && self.live_align.is_some();
        let restart_plan = if inline_active {
            InlineAlignPlan::AnchorOnly
        } else {
            InlineAlignPlan::Skip
        };
        let need_anchor_pyramid =
            inline_active && self.live_align.as_ref().is_some_and(|set| !set.session.has_anchor());

        let (Some(anchor_stamp), Some(target)) = (
            self.anchor_stamp.clone().filter(|_| !need_anchor_pyramid),
            target_stamp.clone(),
        ) else {
            let reason = if self.anchor_stamp.is_none() || need_anchor_pyramid {
                NoMotionReason::DifferentStream
            } else {
                NoMotionReason::NoEvidence {
                    gyro: camera_motion::GyroUnavailable::NonFiniteInterval,
                    image: camera_motion::ImageVerdict::NotProvided,
                }
            };
            return PreparedMotion {
                alignment: FrameAlignment::Unavailable(reason),
                target_stamp,
                sensor_to_anchor: None,
                inline_plan: restart_plan,
            };
        };
        let Some(base) = self.select_gyro_base(&target).cloned() else {
            let reason = if anchor_stamp.stream != target.stream {
                NoMotionReason::DifferentStream
            } else {
                NoMotionReason::TargetNotAfterReference
            };
            return PreparedMotion {
                alignment: FrameAlignment::Unavailable(reason),
                target_stamp,
                sensor_to_anchor: None,
                inline_plan: restart_plan,
            };
        };
        let Some(estimator) = self.estimator_for(passport).cloned() else {
            return PreparedMotion {
                alignment: FrameAlignment::Unavailable(NoMotionReason::DifferentStream),
                target_stamp,
                sensor_to_anchor: None,
                inline_plan: InlineAlignPlan::Skip,
            };
        };

        let gyro_samples = self.gyro_samples_for_interval(&base.stamp, &target, estimator.geometry());
        let prepared_seed =
            match estimator.prepare_gyro_seed_from_base(&base.stamp, &base.to_anchor, &target, &gyro_samples) {
                Ok(seed) => seed,
                Err(early) => {
                    return PreparedMotion {
                        alignment: transform_sensor_to_preview(&early, passport.stream.valid_area, preview_plan),
                        target_stamp,
                        sensor_to_anchor: None,
                        inline_plan: restart_plan,
                    };
                }
            };

        let sensor_seed = prepared_seed.seed();
        let gyro_only_answer =
            estimator.resolve_with_prepared_seed(&base.stamp, &target, &gyro_samples, prepared_seed, None);
        let sensor_to_anchor = match &gyro_only_answer {
            MotionAnswer::Ready(motion) => Some(motion.transform),
            MotionAnswer::Unavailable(_) => None,
        };
        let gyro_only_alignment =
            transform_sensor_to_preview(&gyro_only_answer, passport.stream.valid_area, preview_plan);

        if !inline_active {
            return PreparedMotion {
                alignment: gyro_only_alignment,
                target_stamp,
                sensor_to_anchor,
                inline_plan: InlineAlignPlan::Skip,
            };
        }

        let mapping = preview_mapping(passport.stream.valid_area, preview_plan);
        let (sx, sy, ox, oy) = mapping;
        let seed_preview = conjugate_sensor_to_preview(&sensor_seed, sx, sy, ox, oy);
        let axis = estimator.geometry().principal_point();
        let eval_point_preview = ((axis.x - ox) / sx, (axis.y - oy) / sy);
        let gyro_fallback_allowed = matches!(
            gyro_only_alignment,
            FrameAlignment::Aligned { expected_error, .. }
                if expected_error.pixels().is_finite() && expected_error.pixels() <= alignment_tolerance_px
        );

        // Передаём `FusedDenoiser` ожидание Fold с предсказанием гироскопа; если GPU-решатель не сойдётся
        // и откат на гироскоп запрещён — он сам перезапишет `FusedFrame.extent_and_flags.z = 1` до Прохода 2.
        PreparedMotion {
            alignment: FrameAlignment::Aligned {
                transform: PlaneTransform::from_matrix(seed_preview.matrix),
                expected_error: PixelDistance(0.0),
            },
            target_stamp,
            sensor_to_anchor,
            inline_plan: InlineAlignPlan::Align {
                seed_preview,
                eval_point_preview,
                alignment_tolerance_px,
                gyro_fallback_allowed,
                preview_mapping: mapping,
            },
        }
    }

    /// Записывает пирамиду/решатель встроенного GPU-совмещения между Проходом 1 и Проходом 2 `FusedDenoiser`.
    /// Возвращает `(patch, recorded_anchor)`.
    pub(in crate::vulkan_backend::camera) fn record_inline_stage(
        &mut self,
        stage: &InlineAlignmentStage,
        plan: &InlineAlignPlan,
        target_stamp: Option<&FrameStamp>,
    ) -> Result<(InlineAlignPatch, bool), QualityError> {
        if matches!(plan, InlineAlignPlan::Skip) {
            return Ok((InlineAlignPatch::Unchanged, false));
        }
        let Some(set) = self.live_align.as_mut() else {
            return Ok((InlineAlignPatch::Unchanged, false));
        };
        let mosaic_extent = PixelSize::new(stage.active_cells.width * 2, stage.active_cells.height * 2);

        if stage.is_restart || matches!(plan, InlineAlignPlan::AnchorOnly) {
            let res = set.session.record_anchor(
                stage.command_buffer,
                stage.frame_slot,
                mosaic_extent,
                stage.packed_cell_dn,
            );
            match res {
                Ok(()) => {
                    self.mark_in_flight(stage.frame_slot, None);
                    return Ok((InlineAlignPatch::Unchanged, true));
                }
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "опорная пирамида шумодава не записана");
                    set.session.clear_anchor();
                    return Ok((InlineAlignPatch::Unchanged, false));
                }
            }
        }

        let InlineAlignPlan::Align {
            seed_preview,
            eval_point_preview,
            alignment_tolerance_px,
            gyro_fallback_allowed,
            preview_mapping,
        } = *plan
        else {
            return Ok((InlineAlignPatch::Unchanged, false));
        };
        let request = InlineAlignRequest {
            mosaic_extent,
            seed_preview,
            eval_point_preview,
            alignment_tolerance_px,
            gyro_fallback_allowed,
            anchor_origin_cells: stage.anchor_origin_cells,
            packed_cell_dn: stage.packed_cell_dn,
            fused_frame_storage: stage.fused_frame_storage,
            patch_fused_enabled: true,
        };
        match set
            .session
            .record_align_and_patch(stage.command_buffer, stage.frame_slot, &request)
        {
            Ok(patched) => {
                let meta = target_stamp.map(|stamp| SlotAlignMeta {
                    anchor_generation: self.anchor_generation,
                    stamp: stamp.clone(),
                    mapping: preview_mapping,
                    anchor_origin_cells: stage.anchor_origin_cells,
                });
                self.mark_in_flight(stage.frame_slot, meta);
                let patch = if patched {
                    InlineAlignPatch::PatchedFusedFrame
                } else {
                    InlineAlignPatch::Unchanged
                };
                Ok((patch, false))
            }
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "GPU-совмещение не записано, работает предсказание гироскопа");
                Ok((InlineAlignPatch::Unchanged, false))
            }
        }
    }

    /// Фиксирует опорный штамп при `Restarted` или сдвигает пошаговую базу гироскопа при `Folded`.
    pub(in crate::vulkan_backend::camera) fn commit_after_submit(
        &mut self,
        restarted: bool,
        recorded_anchor: bool,
        target_stamp: Option<FrameStamp>,
        sensor_to_anchor: Option<TargetToReference>,
    ) {
        if restarted {
            if recorded_anchor || self.live_align.is_none() {
                self.anchor_stamp = target_stamp.clone();
                let anchor_base = target_stamp.map(|stamp| GyroBase {
                    stamp,
                    to_anchor: TargetToReference::IDENTITY,
                });
                self.confirmed_base = anchor_base.clone();
                self.gyro_base = anchor_base;
                self.anchor_generation = self.anchor_generation.wrapping_add(1);
                self.slot_meta.fill(None);
            } else {
                self.invalidate_anchor();
            }
            return;
        }
        if let (Some(stamp), Some(to_anchor)) = (target_stamp, sensor_to_anchor) {
            self.gyro_base = Some(GyroBase { stamp, to_anchor });
        }
    }

    /// Откатывает состояние встроенного GPU-совмещения, если командный буфер слота не ушёл на GPU.
    #[allow(dead_code, reason = "общая граница сброса несостоявшегося сабмита")]
    pub(in crate::vulkan_backend::camera) fn note_frame_not_submitted(&mut self, slot: usize) {
        if let Some(entry) = self.slot_meta.get_mut(slot) {
            *entry = None;
        }
        if let Some(set) = self.live_align.as_mut() {
            set.session.note_frame_not_submitted(slot);
            if let Some(busy) = set.slots_in_use.get_mut(slot) {
                *busy = false;
            }
        }
    }

    fn apply_confirmed_gpu_fit(&mut self, meta: &SlotAlignMeta, frame_to_anchor_preview: [[f64; 3]; 3]) {
        let Some(to_anchor) =
            recover_sensor_transform_from_gpu_fit(frame_to_anchor_preview, meta.anchor_origin_cells, meta.mapping)
        else {
            return;
        };
        let is_newer = self
            .confirmed_base
            .as_ref()
            .is_none_or(|prev| meta.stamp.timing.exposure_start() > prev.stamp.timing.exposure_start());
        if is_newer {
            self.confirmed_base = Some(GyroBase {
                stamp: meta.stamp.clone(),
                to_anchor,
            });
        }
    }

    /// Собирает GPU-тайминги и диагностику решателя после завершения fence слота, освобождая уходящие наборы.
    pub(in crate::vulkan_backend::camera) fn collect_slot(&mut self, slot: usize, stats: &mut DenoiseStats) {
        self.collect_slot_inner(slot, Some(stats));
    }

    /// То же для шумодава снимка без статистики видоискателя.
    pub(in crate::vulkan_backend::camera) fn collect_slot_without_stats(&mut self, slot: usize) {
        self.collect_slot_inner(slot, None);
    }

    fn collect_slot_inner(&mut self, slot: usize, stats: Option<&mut DenoiseStats>) {
        for set in &mut self.retiring_align {
            if set.slots_in_use.get(slot).copied().unwrap_or(false) {
                set.slots_in_use[slot] = false;
                let _ = set.session.collect_slot(slot);
            }
        }
        self.retiring_align.retain(InlineAlignSet::is_in_flight);

        let meta = self.slot_meta.get_mut(slot).and_then(Option::take);
        let collect_res = {
            let Some(set) = self.live_align.as_mut() else {
                return;
            };
            if !set.slots_in_use.get(slot).copied().unwrap_or(false) {
                return;
            }
            set.slots_in_use[slot] = false;
            set.session.collect_slot(slot)
        };
        match collect_res {
            Ok(report) => {
                if let Some(stats) = stats {
                    stats.note_alignment_time(report.gpu_time);
                }
                if let (Some(diag), Some(meta)) = (report.solver, meta)
                    && meta.anchor_generation == self.anchor_generation
                {
                    match diag.status {
                        InlineAlignStatus::AppliedImageFit => self.apply_confirmed_gpu_fit(&meta, diag.frame_to_anchor),
                        InlineAlignStatus::FallbackReset => {
                            tracing::debug!(
                                target: LOG_TARGET,
                                stage_ms = ?report.stage_times_ms,
                                usable = diag.usable_tiles,
                                inliers = diag.inlier_tiles,
                                attempted = diag.attempted_tiles,
                                req = diag.required_inliers,
                                res_px = diag.residual_px,
                                err_px = diag.expected_error_px,
                                "GPU FallbackReset, перестроим опору на следующем кадре"
                            );
                            self.invalidate_anchor();
                        }
                        InlineAlignStatus::FallbackGyro => {}
                    }
                }
            }
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "ошибка сбора слота GPU-совмещения");
            }
        }
    }

    fn gyro_samples_for_interval(
        &self,
        anchor: &FrameStamp,
        target: &FrameStamp,
        geometry: &CameraGeometry,
    ) -> Vec<shell_contract::motion::GyroSample> {
        let Some(ring) = self
            .gyro_sub
            .as_ref()
            .map(GyroSubscription::ring)
            .or(self.external_gyro_ring.as_ref())
        else {
            return Vec::new();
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
        ring.samples_between(from, to)
    }

    fn estimator_for(&mut self, passport: &RawFramePassport) -> Option<&MotionEstimator> {
        let profile = self.motion_profile.as_ref()?;
        let stream = &passport.stream;
        let facts = StreamGeometryFacts {
            sensor_orientation: stream.sensor_orientation,
            valid_area: stream.valid_area,
            sensor_area: stream.sensor_area,
        };
        let cache_hit = self
            .estimator_cache
            .as_ref()
            .is_some_and(|c| c.camera == stream.camera && c.stream_facts == facts);
        if !cache_hit {
            match profile.geometry_for(stream.camera.as_str(), &facts) {
                Ok(geom) => match MotionEstimator::new(self.motion_config.clone(), geom) {
                    Ok(estimator) => {
                        self.estimator_cache = Some(CachedEstimator {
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
        self.estimator_cache.as_ref().map(|c| &c.estimator)
    }
}

/// Упаковывает policy + alignment в явный `AlignmentUse` пресета при запросе.
#[allow(dead_code)]
pub(super) fn alignment_use_policy() -> AlignmentUse {
    AlignmentUse::MotionModule
}

#[cfg(test)]
#[path = "motion_bridge_tests.rs"]
mod tests;
