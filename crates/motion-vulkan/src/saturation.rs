//! Работа стенда насыщения и сверка паритета на устройстве для GPU-совмещения (`denoise` 05b).
//!
//! Меряет настоящую цену построения пирамиды и двух ступеней уточнения плиток на Adreno 740 при
//! насыщении очереди GPU (без ожиданий и без показа на экран), а также сверяет GPU против CPU-эталона
//! `camera-motion` прямо на телефоне.

use std::time::Duration;

use camera_contract::geometry::PixelSize;
use camera_motion::image_align::{LumaPyramid, MosaicOrigin, MosaicView, align as cpu_align};
use camera_motion::{BufferPoint, ImageAlignConfig, ImageFailure, MotionConfig, TargetToReference};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::saturation::{
    DigestPart, FrameRecording, HostRawFrame, PassTimeLog, PassTimeSummary, SaturationWorkload, SlotId, WorkloadDigest,
    digest_device_buffer_prefix,
};

use crate::aligner::GpuImageAligner;
use crate::error::MotionVulkanError;
use crate::layout::{AlignmentSchedule, PyramidLayout, screen_preview_align_config};
use crate::pipelines::MotionPipelines;
use crate::pyramid::{
    BuildPyramidRecord, GpuLumaPyramid, PyramidInput, PyramidSourceKind, record_build_pyramid, validate_raw10_source,
};
use crate::uniforms::{AlignDispatchParams, TILE_RESULT_BYTES};

/// Размер кадра видоискателя OnePlus 11 (4:3, 12 MP).
pub const VIEWFINDER_FRAME_SIZE: PixelSize = PixelSize::new(4096, 3072);
/// Размер кадра видео 4K60 (16:9).
pub const VIDEO_FRAME_SIZE: PixelSize = PixelSize::new(4096, 2304);

const PASS_LABELS_ALIGN: [&str; 3] = ["pyramid", "lk_stage1", "lk_stage2"];
const PASS_LABELS_SINGLE: [&str; 2] = ["pyramid", "lk_single"];
const PASS_LABELS_PYR_ONLY: [&str; 1] = ["pyramid"];
const PASS_LOG_CAPACITY: usize = 4096;

/// Режим работы стенда насыщения для совмещения по картинке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionAlignBenchMode {
    /// Пирамида + 1-я ступень до `finest + 1` + 2-я ступень на `finest` (`CoarseThenFine`).
    CoarseThenFine,
    /// Пирамида + обе полные ступени до `finest` (`FullTwoStage`).
    FullTwoStage,
    /// Профиль живого превью экрана (`finest_level = 2`, 2 МБ пирамид + один спуск ЛК `coarsest -> finest`).
    ScreenPreviewFast,
    /// Абляция: только построение пирамиды яркости и шума плиток (без проходов Лукаса–Канаде).
    PyramidOnly,
}

/// Настройки работы стенда насыщения.
#[derive(Debug, Clone, Copy)]
pub struct MotionAlignBenchConfig {
    pub frame_size: PixelSize,
    pub mode: MotionAlignBenchMode,
    pub frame_slots: usize,
}

impl Default for MotionAlignBenchConfig {
    fn default() -> Self {
        Self {
            frame_size: VIEWFINDER_FRAME_SIZE,
            mode: MotionAlignBenchMode::CoarseThenFine,
            frame_slots: 2,
        }
    }
}

/// Учёт видеопамяти GPU работы совмещения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionGpuMemory {
    /// Опорная + слотовые целевые пирамиды в `DeviceBuffer`.
    pub pyramids_bytes: u64,
    /// Рабочие uniform/storage-буферы плиток и гистограмм.
    pub scratch_bytes: u64,
    /// Синтетические входные кадры RAW10 (`HostRawFrame`).
    pub input_bytes: u64,
}

impl MotionGpuMemory {
    /// Всего байт в работе.
    pub fn total_bytes(self) -> u64 {
        self.pyramids_bytes + self.scratch_bytes + self.input_bytes
    }
}

struct BenchSlotExtras {
    target_pyramid: DeviceBuffer,
    stage2_uniforms: HostBuffer,
    stage2_results: HostBuffer,
}

/// Работа [`SaturationWorkload`] для измерения цены совмещения по картинке при насыщении GPU.
pub struct MotionAlignSaturation {
    config: MotionAlignBenchConfig,
    align_config: ImageAlignConfig,
    aligner: GpuImageAligner,
    target_raw: HostRawFrame,
    reference_pyramid: GpuLumaPyramid,
    slot_extras: Vec<BenchSlotExtras>,
    timestamps: GpuTimestamps,
    pass_log: PassTimeLog,
    first_failure: Option<String>,
    last_completed_slot: Option<usize>,
    last_digest_slot_bytes: u64,
}

impl MotionAlignSaturation {
    /// Создаёт работу, строит 6 пайплайнов и опорную пирамиду заранее (до прогрева).
    pub fn new(context: &GpuContext, config: MotionAlignBenchConfig) -> Result<Self, MotionVulkanError> {
        if config.frame_slots == 0 {
            return Err(MotionVulkanError::InvalidInputLayout {
                what: "число слотов стенда должно быть больше нуля".to_owned(),
            });
        }
        let align_config = match config.mode {
            MotionAlignBenchMode::ScreenPreviewFast => screen_preview_align_config(config.frame_size),
            MotionAlignBenchMode::CoarseThenFine
            | MotionAlignBenchMode::FullTwoStage
            | MotionAlignBenchMode::PyramidOnly => align_config_for(config.frame_size),
        };
        let layout = PyramidLayout::new(
            config.frame_size.width,
            config.frame_size.height,
            MosaicOrigin::BUFFER_CORNER,
            &align_config,
        )
        .map_err(MotionVulkanError::Align)?;

        let reference_raw = build_synthetic_raw10(context, config.frame_size, (0.0, 0.0), 11)?;
        let target_raw = build_synthetic_raw10(context, config.frame_size, (3.37, -1.82), 22)?;

        let mut aligner = GpuImageAligner::new(context, config.frame_slots)?;
        let reference_pyramid = aligner.build_pyramid_blocking(
            PyramidInput::PackedRaw10 {
                source: reference_raw.source(),
                black_level: [64.0; 4],
            },
            &align_config,
        )?;

        let tile_count = layout.grid.tile_count();
        let mut slot_extras = Vec::with_capacity(config.frame_slots);
        for _ in 0..config.frame_slots {
            slot_extras.push(BenchSlotExtras {
                target_pyramid: DeviceBuffer::new(context, layout.buffer_bytes())?,
                stage2_uniforms: HostBuffer::new(context, 224, HostBufferUsage::UniformParameters)?,
                stage2_results: HostBuffer::new(
                    context,
                    (tile_count * TILE_RESULT_BYTES) as u64,
                    HostBufferUsage::ReadWriteStorage,
                )?,
            });
        }

        let point_labels: &[&str] = match config.mode {
            MotionAlignBenchMode::PyramidOnly => &["start", "pyramid"],
            MotionAlignBenchMode::ScreenPreviewFast => &["start", "pyramid", "lk_single"],
            MotionAlignBenchMode::CoarseThenFine | MotionAlignBenchMode::FullTwoStage => {
                &["start", "pyramid", "lk_stage1", "lk_stage2"]
            }
        };
        let pass_labels: &[&str] = match config.mode {
            MotionAlignBenchMode::PyramidOnly => &PASS_LABELS_PYR_ONLY,
            MotionAlignBenchMode::ScreenPreviewFast => &PASS_LABELS_SINGLE,
            MotionAlignBenchMode::CoarseThenFine | MotionAlignBenchMode::FullTwoStage => &PASS_LABELS_ALIGN,
        };
        let timestamps = GpuTimestamps::new(context, config.frame_slots, point_labels)?;
        let pass_log = PassTimeLog::new(pass_labels, PASS_LOG_CAPACITY);
        let last_digest_slot_bytes = layout.buffer_bytes();

        Ok(Self {
            config,
            align_config,
            aligner,
            target_raw,
            reference_pyramid,
            slot_extras,
            timestamps,
            pass_log,
            first_failure: None,
            last_completed_slot: None,
            last_digest_slot_bytes,
        })
    }

    /// Число слотов (обязано совпадать со стендом).
    pub fn slots(&self) -> usize {
        self.config.frame_slots
    }

    /// Статистика времени проходов.
    pub fn pass_times(&self) -> PassTimeSummary {
        self.pass_log.summary()
    }

    /// Первая ошибка, возникшая в кадрах прогона.
    pub fn take_failure(&mut self) -> Option<String> {
        self.first_failure.take()
    }

    /// Учёт памяти GPU.
    pub fn gpu_memory(&self) -> MotionGpuMemory {
        let target_pyrs: u64 = self.slot_extras.iter().map(|s| s.target_pyramid.size_bytes()).sum();
        let stage2_scratch: u64 = self
            .slot_extras
            .iter()
            .map(|s| s.stage2_uniforms.size_bytes() + s.stage2_results.size_bytes())
            .sum();
        let stride = (self.config.frame_size.width / 4) * 5;
        let raw_bytes = u64::from(stride) * u64::from(self.config.frame_size.height);
        MotionGpuMemory {
            pyramids_bytes: self.reference_pyramid.memory_bytes() + target_pyrs,
            scratch_bytes: self.aligner.scratch_memory_bytes() + stage2_scratch,
            input_bytes: raw_bytes,
        }
    }

    /// Сколько пайплайнов создано работой.
    pub fn pipeline_count(&self) -> usize {
        MotionPipelines::COUNT
    }

    /// Детерминированный отпечаток выхода последнего завершённого кадра (после `wait_idle`).
    pub fn output_digest(&self) -> Result<WorkloadDigest, MotionVulkanError> {
        let slot_idx = self
            .last_completed_slot
            .ok_or_else(|| MotionVulkanError::InvalidInputLayout {
                what: "ни один кадр совмещения ещё не завершился для дайджеста".to_owned(),
            })?;
        let extra = &self.slot_extras[slot_idx];
        let pyr_bytes =
            usize::try_from(self.last_digest_slot_bytes).map_err(|_| MotionVulkanError::InvalidInputLayout {
                what: "размер пирамиды не помещается в usize".to_owned(),
            })?;
        let pyr_digest = digest_device_buffer_prefix(&extra.target_pyramid, pyr_bytes)
            .map_err(|e| GpuError::InvalidState { what: e.to_string() })?;
        let mut parts = vec![DigestPart {
            label: "pyramid",
            digest: pyr_digest,
        }];
        if self.config.mode != MotionAlignBenchMode::PyramidOnly {
            let tile_count = self.reference_pyramid.layout().grid.tile_count();
            let tile_bytes = extra.stage2_results.read_bytes(0, tile_count * TILE_RESULT_BYTES)?;
            let mut hasher = gpu_vulkan::saturation::Fnv1a64::new();
            hasher.update_u32(tile_count as u32);
            hasher.update(&tile_bytes);
            parts.push(DigestPart {
                label: "tiles",
                digest: hasher.finish(),
            });
        }
        Ok(WorkloadDigest::from_parts(parts))
    }

    fn note_failure(&mut self, error: &MotionVulkanError) {
        if self.first_failure.is_none() {
            self.first_failure = Some(error.to_string());
        }
    }
}

impl SaturationWorkload for MotionAlignSaturation {
    fn record_frame(&mut self, recording: FrameRecording) -> Result<(), GpuError> {
        let slot_idx = recording.slot().index();
        let cb = recording.command_buffer();

        let res: Result<(), MotionVulkanError> = (|| {
            self.timestamps.record_reset(cb, slot_idx)?;
            self.timestamps
                .record_point(cb, slot_idx, 0, TimestampStage::TopOfPipe)?;

            let layout = self.reference_pyramid.layout().clone();
            let source = self.target_raw.source();
            let (raw_binding, _, _, stride) = validate_raw10_source(&source)?;
            let extra = &mut self.slot_extras[slot_idx];
            let (context, pipelines, slots) = self.aligner.raw_parts();
            let slot = &mut slots[slot_idx];

            record_build_pyramid(
                cb,
                BuildPyramidRecord {
                    context,
                    pipelines,
                    frame_slot: slot_idx,
                    layout: &layout,
                    raw_binding,
                    source_kind: PyramidSourceKind::Raw10,
                    src_row_stride: stride,
                    src_offset: (0, 0),
                    black_level: [64.0; 4],
                    out_buffer: &extra.target_pyramid,
                    params_buffer: &mut slot.pyr_uniforms,
                    noise_hist_buffer: &slot.pyr_noise_hist,
                },
            )?;
            self.timestamps
                .record_point(cb, slot_idx, 1, TimestampStage::ComputeShaderDone)?;

            match self.config.mode {
                MotionAlignBenchMode::PyramidOnly => {}
                MotionAlignBenchMode::ScreenPreviewFast => {
                    record_compute_pass_dependency(context, cb);
                    let coarsest = self.align_config.levels - 1;
                    let finest = self.align_config.finest_level;
                    let ref_noise = self.reference_pyramid.tile_noise_base();
                    let seed = TargetToReference::translation(3.37, -1.82);
                    slot.residual_hist.record_clear_for_compute(cb)?;
                    GpuImageAligner::record_lk_pass_for_bench(
                        pipelines,
                        &mut slot.align_uniforms,
                        &mut slot.tile_noise,
                        &extra.stage2_results,
                        &slot.residual_hist,
                        slot_idx * 2,
                        cb,
                        self.reference_pyramid.buffer(),
                        &extra.target_pyramid,
                        &layout,
                        &AlignDispatchParams {
                            layout: &layout,
                            seed: &seed,
                            config: &self.align_config,
                            start_level: coarsest,
                            end_level: finest,
                            check_texture_level: Some(finest),
                            compute_residual_noise: true,
                            use_capped_noise: false,
                        },
                        ref_noise,
                        ref_noise,
                    )?;
                    extra.stage2_results.record_compute_write_to_host_read(cb);
                    self.timestamps
                        .record_point(cb, slot_idx, 2, TimestampStage::ComputeShaderDone)?;
                }
                MotionAlignBenchMode::CoarseThenFine | MotionAlignBenchMode::FullTwoStage => {
                    record_compute_pass_dependency(context, cb);
                    let coarsest = self.align_config.levels - 1;
                    let finest = self.align_config.finest_level;
                    let stage1_end = match self.config.mode {
                        MotionAlignBenchMode::CoarseThenFine => (finest + 1).min(coarsest),
                        MotionAlignBenchMode::FullTwoStage => finest,
                        MotionAlignBenchMode::PyramidOnly | MotionAlignBenchMode::ScreenPreviewFast => unreachable!(),
                    };
                    let ref_noise = self.reference_pyramid.tile_noise_base();
                    let seed1 = TargetToReference::IDENTITY;
                    GpuImageAligner::record_lk_pass_for_bench(
                        pipelines,
                        &mut slot.align_uniforms,
                        &mut slot.tile_noise,
                        &slot.tile_results,
                        &slot.residual_hist,
                        slot_idx * 2,
                        cb,
                        self.reference_pyramid.buffer(),
                        &extra.target_pyramid,
                        &layout,
                        &AlignDispatchParams {
                            layout: &layout,
                            seed: &seed1,
                            config: &self.align_config,
                            start_level: coarsest,
                            end_level: stage1_end,
                            check_texture_level: Some(finest),
                            compute_residual_noise: false,
                            use_capped_noise: false,
                        },
                        ref_noise,
                        ref_noise,
                    )?;
                    self.timestamps
                        .record_point(cb, slot_idx, 2, TimestampStage::ComputeShaderDone)?;

                    record_compute_pass_dependency(context, cb);
                    slot.residual_hist.record_clear_for_compute(cb)?;
                    let stage2_start = match self.config.mode {
                        MotionAlignBenchMode::CoarseThenFine => finest,
                        MotionAlignBenchMode::FullTwoStage => coarsest,
                        MotionAlignBenchMode::PyramidOnly | MotionAlignBenchMode::ScreenPreviewFast => unreachable!(),
                    };
                    let seed2 = TargetToReference::translation(3.37, -1.82);
                    GpuImageAligner::record_lk_pass_for_bench(
                        pipelines,
                        &mut extra.stage2_uniforms,
                        &mut slot.tile_noise,
                        &extra.stage2_results,
                        &slot.residual_hist,
                        slot_idx * 2 + 1,
                        cb,
                        self.reference_pyramid.buffer(),
                        &extra.target_pyramid,
                        &layout,
                        &AlignDispatchParams {
                            layout: &layout,
                            seed: &seed2,
                            config: &self.align_config,
                            start_level: stage2_start,
                            end_level: finest,
                            check_texture_level: Some(finest),
                            compute_residual_noise: true,
                            use_capped_noise: false,
                        },
                        ref_noise,
                        ref_noise,
                    )?;
                    extra.stage2_results.record_compute_write_to_host_read(cb);
                    self.timestamps
                        .record_point(cb, slot_idx, 3, TimestampStage::ComputeShaderDone)?;
                }
            }
            Ok(())
        })();

        if let Err(err) = res {
            self.note_failure(&err);
            return Err(GpuError::InvalidState { what: err.to_string() });
        }
        Ok(())
    }

    fn release_slot_after_fence(&mut self, slot: SlotId) {
        let slot_idx = slot.index();
        self.last_completed_slot = Some(slot_idx);
        let (_, pipelines, _) = self.aligner.raw_parts();
        if let Err(err) = pipelines.release_slot_after_fence(slot_idx) {
            let mv_err = MotionVulkanError::Gpu(err);
            self.note_failure(&mv_err);
        }
        if let Ok(TimestampCollect::Ready(spans)) = self.timestamps.try_collect(slot_idx) {
            let durations: Vec<Duration> = spans
                .spans
                .iter()
                .map(|span| Duration::from_nanos(span.duration_ns))
                .collect();
            self.pass_log.record_frame(&durations);
        }
    }
}

/// Настройки совмещения под размер кадра (число уровней подобрано под высоту кадра).
pub fn align_config_for(frame_size: PixelSize) -> ImageAlignConfig {
    let min_side = frame_size.width.min(frame_size.height);
    let levels = if min_side >= 1024 { 6 } else { 4 };
    ImageAlignConfig {
        levels,
        ..MotionConfig::default().image
    }
}

/// Итог пошаговой сверки GPU-совмещения с эталоном `camera-motion` на устройстве.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionDeviceParityRecord {
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub aligned_frames: u32,
    pub max_corner_diff_px: f64,
    pub over_tolerance: u64,
    pub nan_count: u64,
    pub refusal_mismatches: u32,
    pub first_violation: Option<String>,
}

impl MotionDeviceParityRecord {
    /// Сверка пройдена: расхождения по углам в допуске, отказы совпали, не-чисел нет.
    pub fn passed(&self) -> bool {
        self.over_tolerance == 0 && self.nan_count == 0 && self.refusal_mismatches == 0 && self.aligned_frames >= 4
    }
}

/// Допуск расхождения углов гомографии GPU против эталона CPU на синтетике, px.
const DEVICE_PARITY_CORNER_TOL_PX: f64 = 0.08;

/// Сверяет `GpuImageAligner` (`PackedRaw10`) против CPU `camera_motion::image_align::align` прямо на устройстве
/// (включая отказ на ровной сцене без фактуры).
pub fn run_motion_device_parity(
    context: &GpuContext,
    frame_size: PixelSize,
    schedule: AlignmentSchedule,
) -> Result<MotionDeviceParityRecord, MotionVulkanError> {
    let config = match schedule {
        AlignmentSchedule::SingleStageFromSeed => screen_preview_align_config(frame_size),
        AlignmentSchedule::CoarseThenFine | AlignmentSchedule::FullTwoStage => align_config_for(frame_size),
    };
    let mut aligner = GpuImageAligner::new(context, 1)?;

    let ref_raw = build_synthetic_raw10(context, frame_size, (0.0, 0.0), 101)?;
    let ref_u16 = synthetic_mosaic_u16(frame_size, (0.0, 0.0), 101);
    let ref_gpu = aligner.build_pyramid_blocking(
        PyramidInput::PackedRaw10 {
            source: ref_raw.source(),
            black_level: [64.0; 4],
        },
        &config,
    )?;
    let ref_cpu = LumaPyramid::from_mosaic(
        MosaicView {
            samples: &ref_u16,
            width: frame_size.width,
            height: frame_size.height,
            row_stride: frame_size.width,
            black_level: [64.0; 4],
            origin: MosaicOrigin::BUFFER_CORNER,
        },
        &config,
    )
    .map_err(MotionVulkanError::Align)?;

    let shifts = [(0.0, 0.0), (2.35, -1.40), (-1.10, 3.20), (0.50, 0.50), (4.15, -2.85)];
    let mut aligned_frames = 0_u32;
    let mut max_corner_diff_px = 0.0_f64;
    let mut over_tolerance = 0_u64;
    let mut nan_count = 0_u64;
    let mut refusal_mismatches = 0_u32;
    let mut first_violation: Option<String> = None;

    let corners = [
        BufferPoint::new(0.0, 0.0),
        BufferPoint::new(f64::from(frame_size.width), 0.0),
        BufferPoint::new(0.0, f64::from(frame_size.height)),
        BufferPoint::new(f64::from(frame_size.width), f64::from(frame_size.height)),
    ];

    for (idx, &(dx, dy)) in shifts.iter().enumerate() {
        let seed_val = 200 + idx as u32;
        let tgt_raw = build_synthetic_raw10(context, frame_size, (dx, dy), seed_val)?;
        let tgt_u16 = synthetic_mosaic_u16(frame_size, (dx, dy), seed_val);
        let tgt_gpu = aligner.build_pyramid_blocking(
            PyramidInput::PackedRaw10 {
                source: tgt_raw.source(),
                black_level: [64.0; 4],
            },
            &config,
        )?;
        let tgt_cpu = LumaPyramid::from_mosaic(
            MosaicView {
                samples: &tgt_u16,
                width: frame_size.width,
                height: frame_size.height,
                row_stride: frame_size.width,
                black_level: [64.0; 4],
                origin: MosaicOrigin::BUFFER_CORNER,
            },
            &config,
        )
        .map_err(MotionVulkanError::Align)?;

        let cpu_fit =
            cpu_align(&ref_cpu, &tgt_cpu, &TargetToReference::IDENTITY, &config).map_err(MotionVulkanError::Align)?;
        let gpu_fit = aligner.align_blocking(&ref_gpu, &tgt_gpu, &TargetToReference::IDENTITY, &config, schedule)?;

        aligned_frames += 1;
        for corner in corners {
            let c_pt = cpu_fit.transform.map(corner);
            let g_pt = gpu_fit.transform.map(corner);
            let diff = (c_pt.x - g_pt.x).hypot(c_pt.y - g_pt.y);
            if !diff.is_finite() {
                nan_count += 1;
                if first_violation.is_none() {
                    first_violation = Some(format!("кадр {idx}: NaN на углу {corner:?}"));
                }
            } else {
                max_corner_diff_px = max_corner_diff_px.max(diff);
                if diff > DEVICE_PARITY_CORNER_TOL_PX {
                    over_tolerance += 1;
                    if first_violation.is_none() {
                        first_violation = Some(format!("кадр {idx}: расхождение угла {diff:.4} px"));
                    }
                }
            }
        }
    }

    // Проверка отказа на ровной сцене без фактуры.
    let flat_bytes = pack_raw10(
        frame_size.width,
        frame_size.height,
        &vec![240_u16; (frame_size.width * frame_size.height) as usize],
    );
    let stride = (frame_size.width / 4) * 5;
    let flat_raw = HostRawFrame::new(context, frame_size.width, frame_size.height, stride, &flat_bytes)?;
    let flat_pyr = aligner.build_pyramid_blocking(
        PyramidInput::PackedRaw10 {
            source: flat_raw.source(),
            black_level: [64.0; 4],
        },
        &config,
    )?;
    let flat_res = aligner.align_blocking(&flat_pyr, &flat_pyr, &TargetToReference::IDENTITY, &config, schedule);
    if !matches!(
        flat_res,
        Err(MotionVulkanError::Align(ImageFailure::TooFewInliers {
            inliers: 0,
            usable: 0,
            ..
        }))
    ) {
        refusal_mismatches += 1;
        if first_violation.is_none() {
            first_violation = Some(format!("ровная сцена не дала отказ TooFewInliers: {flat_res:?}"));
        }
    }

    Ok(MotionDeviceParityRecord {
        width: frame_size.width,
        height: frame_size.height,
        frames: shifts.len() as u32 + 1,
        aligned_frames,
        max_corner_diff_px,
        over_tolerance,
        nan_count,
        refusal_mismatches,
        first_violation,
    })
}

fn synthetic_mosaic_u16(size: PixelSize, shift: (f64, f64), noise_seed: u32) -> Vec<u16> {
    let mut out = vec![0_u16; (size.width * size.height) as usize];
    let mut rng = noise_seed.wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A;
    for y in 0..size.height {
        for x in 0..size.width {
            let sx = f64::from(x) + shift.0;
            let sy = f64::from(y) + shift.1;
            let tex = 520.0
                + 180.0 * (sx * 0.043).sin() * (sy * 0.037).cos()
                + 95.0 * (sx * 0.13 + sy * 0.09).sin()
                + 60.0 * (sx * 0.21 - sy * 0.17).cos();
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = (((rng >> 16) & 0xFF) as f64 / 255.0 - 0.5) * 8.0;
            let val = (tex + noise).round().clamp(64.0, 1023.0) as u16;
            out[(y * size.width + x) as usize] = val;
        }
    }
    out
}

fn pack_raw10(width: u32, height: u32, samples: &[u16]) -> Vec<u8> {
    let row_bytes = (width / 4) * 5;
    let mut bytes = vec![0_u8; (row_bytes * height) as usize];
    for y in 0..height as usize {
        let src_row = &samples[y * width as usize..(y + 1) * width as usize];
        let dst_row = &mut bytes[y * row_bytes as usize..(y + 1) * row_bytes as usize];
        for (group, chunk) in src_row.chunks_exact(4).enumerate() {
            let base = group * 5;
            let mut lsb = 0_u8;
            for (i, &s) in chunk.iter().enumerate() {
                let clamped = s.min(1023);
                dst_row[base + i] = (clamped >> 2) as u8;
                lsb |= ((clamped & 3) as u8) << (2 * i);
            }
            dst_row[base + 4] = lsb;
        }
    }
    bytes
}

fn build_synthetic_raw10(
    context: &GpuContext,
    size: PixelSize,
    shift: (f64, f64),
    noise_seed: u32,
) -> Result<HostRawFrame, MotionVulkanError> {
    let samples = synthetic_mosaic_u16(size, shift, noise_seed);
    let raw_bytes = pack_raw10(size.width, size.height, &samples);
    let stride = (size.width / 4) * 5;
    Ok(HostRawFrame::new(context, size.width, size.height, stride, &raw_bytes)?)
}
