//! Встроенная GPU-сессия выравнивания внутри командного буфера `FusedDenoiser` (вариант 2.1, сессия `09`).
//!
//! Убирает оба источника торможения из живого видоискателя:
//! * **нет повторного чтения RAW10** — пирамида (L2..L4, ~130 КБ) строится напрямую из `RGBA16F` ячеек;
//! * **нет `vkWaitForFences` на CPU** — оценка шума по гистограммам, спуск Лукаса–Канаде и подгонка
//!   гомографии исполняются в том же командном буфере до Прохода 2 `FusedDenoiser` и патчат `FusedFrame`.

use std::time::Duration;

use ash::vk;
use camera_contract::geometry::PixelSize;
use camera_motion::image_align::MosaicOrigin;
use camera_motion::image_align::tile_fit::BASE_NOISE_FLOOR;
use camera_motion::{ImageAlignConfig, TargetToReference};
use gpu_vulkan::compute::{BindingWrite, DescriptorResource, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};

use crate::error::MotionVulkanError;
use crate::histogram::HISTOGRAM_BINS;
use crate::inline_pipelines::InlinePipelines;
use crate::inline_uniforms::{
    INLINE_MAX_TILES, InlineAlignDiagnostics, SOLVE_DIAG_BYTES, SOLVE_UNIFORM_BYTES, SolveUniformInput,
    decode_solve_diagnostics, encode_solve_uniforms, inline_preview_align_config,
};
use crate::layout::PyramidLayout;
use crate::pyramid::{GpuLumaPyramid, downsample_groups};
use crate::uniforms::{
    AlignDispatchParams, TILE_RESULT_BYTES, encode_align_params, encode_downsample_push, encode_pyramid_params,
};

const INLINE_TIMESTAMP_POINTS: [&str; 6] = [
    "inline-align-start",
    "inline-pyr-base",
    "inline-pyr-down",
    "inline-noise-hist",
    "inline-lk",
    "inline-solve",
];

/// Длительности отдельных проходов встроенного GPU-совмещения на кадр, мс.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InlineAlignStageTimesMs {
    pub pyr_base_ms: f32,
    pub pyr_down_ms: f32,
    pub noise_hist_ms: f32,
    pub lk_ms: f32,
    pub solve_ms: f32,
}

impl InlineAlignStageTimesMs {
    /// Суммарное время всех проходов встроенного выравнивания, мс.
    pub fn total_ms(&self) -> f32 {
        self.pyr_base_ms + self.pyr_down_ms + self.noise_hist_ms + self.lk_ms + self.solve_ms
    }

    /// Переводит длительности подотрезков в `[Duration; 5]` (база пирамиды, даунсэмпл, шум, LK, решатель).
    pub fn to_durations(&self) -> [Duration; 5] {
        let to_dur = |ms: f32| Duration::from_secs_f64(f64::from(ms.max(0.0)) * 1e-3);
        [
            to_dur(self.pyr_base_ms),
            to_dur(self.pyr_down_ms),
            to_dur(self.noise_hist_ms),
            to_dur(self.lk_ms),
            to_dur(self.solve_ms),
        ]
    }
}

/// Запрос записи встроенного выравнивания для одного кадра.
#[derive(Debug, Clone, Copy)]
pub struct InlineAlignRequest {
    pub mosaic_extent: PixelSize,
    /// Предсказание гироскопа в координатах мозаики превью (`0..cw*2, 0..ch*2`).
    pub seed_preview: TargetToReference,
    /// Точка оценки ковариационной ошибки в координатах превью.
    pub eval_point_preview: (f64, f64),
    pub alignment_tolerance_px: f64,
    pub gyro_fallback_allowed: bool,
    pub anchor_origin_cells: [i32; 2],
    pub packed_cell_dn: DescriptorResource,
    pub fused_frame_storage: DescriptorResource,
    /// Если `false` (например, изолированный тест решателя), `fused_frame_storage` не перезаписывается.
    pub patch_fused_enabled: bool,
}

/// Итог сбора слота после завершения fence кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InlineAlignSlotReport {
    /// Время чисто на GPU (пирамида + шум + LK + решатель), если очередь поддерживает метки времени.
    pub gpu_time: Option<Duration>,
    /// Длительности подотрезков встроенного выравнивания, мс (если очередь поддерживает метки).
    pub stage_times_ms: Option<InlineAlignStageTimesMs>,
    /// Диагностика решателя (`None`, если кадр был опорой/перезапуском без подгонки).
    pub solver: Option<InlineAlignDiagnostics>,
}

struct InlineSlotBuffers {
    current_pyr: Option<GpuLumaPyramid>,
    current_noise: DeviceBuffer,
    pyr_uniforms: HostBuffer,
    pyr_noise_hist: DeviceBuffer,
    align_uniforms: HostBuffer,
    tile_noise: DeviceBuffer,
    tile_results: DeviceBuffer,
    residual_hist: DeviceBuffer,
    solve_uniforms: HostBuffer,
    solve_diag: HostBuffer,
    pending_is_restart: bool,
    pending_has_solver: bool,
    pending_prev_anchor_idx: Option<usize>,
    pending_prev_next_anchor: usize,
}

impl InlineSlotBuffers {
    fn new(context: &GpuContext) -> Result<Self, MotionVulkanError> {
        let cap = INLINE_MAX_TILES;
        Ok(Self {
            current_pyr: None,
            current_noise: DeviceBuffer::new(context, (cap * 16) as u64)?,
            pyr_uniforms: HostBuffer::new(context, 80, HostBufferUsage::UniformParameters)?,
            pyr_noise_hist: DeviceBuffer::new(context, (cap * HISTOGRAM_BINS * 4) as u64)?,
            align_uniforms: HostBuffer::new(context, 224, HostBufferUsage::UniformParameters)?,
            tile_noise: DeviceBuffer::new(context, (cap * 16) as u64)?,
            tile_results: DeviceBuffer::new(context, (cap * TILE_RESULT_BYTES) as u64)?,
            // Один u32 достаточно при `compute_residual_noise = 0`, т.к. шейдер в него не пишет.
            residual_hist: DeviceBuffer::new(context, 4)?,
            solve_uniforms: HostBuffer::new(context, SOLVE_UNIFORM_BYTES, HostBufferUsage::UniformParameters)?,
            solve_diag: HostBuffer::new(context, SOLVE_DIAG_BYTES, HostBufferUsage::ReadWriteStorage)?,
            pending_is_restart: false,
            pending_has_solver: false,
            pending_prev_anchor_idx: None,
            pending_prev_next_anchor: 0,
        })
    }

    fn memory_bytes(&self) -> u64 {
        let pyr = self.current_pyr.as_ref().map_or(0, GpuLumaPyramid::memory_bytes);
        pyr + self.current_noise.size_bytes()
            + self.pyr_uniforms.size_bytes()
            + self.pyr_noise_hist.size_bytes()
            + self.align_uniforms.size_bytes()
            + self.tile_noise.size_bytes()
            + self.tile_results.size_bytes()
            + self.residual_hist.size_bytes()
            + self.solve_uniforms.size_bytes()
            + self.solve_diag.size_bytes()
    }
}

/// Полностью GPU-конвейерная сессия совмещения кадров в одном командном буфере с `FusedDenoiser`.
///
/// Держит кольцо опорных пирамид (`frame_slots + 1`) и отдельную пирамиду `current_pyr` внутри каждого
/// слота `frame_slot`, поэтому конвейерные кадры в полёте никогда не перезаписывают данные друг друга.
pub struct InlineAlignmentSession {
    context: GpuContext,
    pipelines: InlinePipelines,
    anchors: Vec<Option<GpuLumaPyramid>>,
    anchor_noise: Vec<DeviceBuffer>,
    anchor_idx: Option<usize>,
    next_anchor_slot: usize,
    slots: Vec<InlineSlotBuffers>,
    timestamps: GpuTimestamps,
}

impl InlineAlignmentSession {
    pub fn new(context: &GpuContext, frame_slots: usize) -> Result<Self, MotionVulkanError> {
        if frame_slots == 0 {
            return Err(MotionVulkanError::InvalidInputLayout {
                what: "число слотов встроенного выравнивания должно быть > 0".to_owned(),
            });
        }
        let pipelines = InlinePipelines::new(context, frame_slots)?;
        let anchor_ring_len = frame_slots + 1;
        let mut anchors = Vec::with_capacity(anchor_ring_len);
        let mut anchor_noise = Vec::with_capacity(anchor_ring_len);
        for _ in 0..anchor_ring_len {
            anchors.push(None);
            anchor_noise.push(DeviceBuffer::new(context, (INLINE_MAX_TILES * 16) as u64)?);
        }
        let mut slots = Vec::with_capacity(frame_slots);
        for _ in 0..frame_slots {
            slots.push(InlineSlotBuffers::new(context)?);
        }
        let timestamps = GpuTimestamps::new(context, frame_slots, &INLINE_TIMESTAMP_POINTS)?;
        Ok(Self {
            context: context.clone(),
            pipelines,
            anchors,
            anchor_noise,
            anchor_idx: None,
            next_anchor_slot: 0,
            slots,
            timestamps,
        })
    }

    pub fn has_anchor(&self) -> bool {
        self.anchor_idx.is_some_and(|idx| self.anchors[idx].is_some())
    }

    pub fn clear_anchor(&mut self) {
        self.anchor_idx = None;
    }

    pub fn memory_bytes(&self) -> u64 {
        let anchor_pyr: u64 = self.anchors.iter().flatten().map(GpuLumaPyramid::memory_bytes).sum();
        let noise: u64 = self.anchor_noise.iter().map(DeviceBuffer::size_bytes).sum();
        let slots: u64 = self.slots.iter().map(InlineSlotBuffers::memory_bytes).sum();
        anchor_pyr + noise + slots
    }

    /// Записывает построение опорной пирамиды и её шумов из `packed_cell_dn` (`Restart`).
    /// Потребитель должен защитить слот `frame_slot` его обычным fence цикла рендера.
    pub fn record_anchor(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        mosaic_extent: PixelSize,
        packed_cell_dn: DescriptorResource,
    ) -> Result<(), MotionVulkanError> {
        self.validate_slot(frame_slot)?;
        let prev_anchor = self.anchor_idx;
        let prev_next = self.next_anchor_slot;
        let target_idx = prev_next;
        let next_after = (prev_next + 1) % self.anchors.len();

        let config = inline_preview_align_config(mosaic_extent);
        let layout = PyramidLayout::new(
            mosaic_extent.width,
            mosaic_extent.height,
            MosaicOrigin::BUFFER_CORNER,
            &config,
        )
        .map_err(MotionVulkanError::Align)?;
        ensure_pyramid_slot(&self.context, &mut self.anchors[target_idx], &layout, &config)?;

        let tile_count = layout.grid.tile_count();
        self.timestamps
            .record_reset(command_buffer, frame_slot)
            .map_err(MotionVulkanError::Gpu)?;
        self.timestamps
            .record_point(command_buffer, frame_slot, 0, TimestampStage::AllCommandsDone)
            .map_err(MotionVulkanError::Gpu)?;

        let pyr_buf = &self.anchors[target_idx]
            .as_ref()
            .ok_or_else(|| MotionVulkanError::InvalidInputLayout {
                what: "пирамида опоры не выделена".to_owned(),
            })?
            .buffer;
        let anchor_noise_out = &self.anchor_noise[target_idx];
        let dummy_noise_in = &self.anchor_noise[next_after];
        let slot = &mut self.slots[frame_slot];
        let build_target = PyramidBuildTarget {
            pyr_uniforms: &mut slot.pyr_uniforms,
            pyr_noise_hist: &slot.pyr_noise_hist,
            tile_noise: &slot.tile_noise,
            dst_pyr: pyr_buf,
            anchor_noise_in: dummy_noise_in,
            anchor_noise_out,
        };
        record_cell_pyramid_and_noise(
            &self.context,
            &mut self.pipelines,
            &mut self.timestamps,
            command_buffer,
            frame_slot,
            &layout,
            packed_cell_dn,
            build_target,
            NoiseHistTarget::Anchor,
            tile_count,
        )?;

        for pt in 4..=5 {
            self.timestamps
                .record_point(command_buffer, frame_slot, pt, TimestampStage::ComputeShaderDone)
                .map_err(MotionVulkanError::Gpu)?;
        }

        slot.pending_is_restart = true;
        slot.pending_has_solver = false;
        slot.pending_prev_anchor_idx = prev_anchor;
        slot.pending_prev_next_anchor = prev_next;
        self.anchor_idx = Some(target_idx);
        self.next_anchor_slot = next_after;
        Ok(())
    }

    /// Записывает пирамиду текущего кадра, MAD-шум, Лукаса–Канаде и GPU-решатель гомографии,
    /// патчащий `fused_frame_storage` (на кадрах `Fold`). Возвращает `false`, если опоры ещё нет.
    pub fn record_align_and_patch(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        req: &InlineAlignRequest,
    ) -> Result<bool, MotionVulkanError> {
        self.validate_slot(frame_slot)?;
        let Some(anchor_idx) = self.anchor_idx else {
            return Ok(false);
        };
        let config = inline_preview_align_config(req.mosaic_extent);
        let layout = PyramidLayout::new(
            req.mosaic_extent.width,
            req.mosaic_extent.height,
            MosaicOrigin::BUFFER_CORNER,
            &config,
        )
        .map_err(MotionVulkanError::Align)?;
        let anchor_pyr_buf = match self.anchors[anchor_idx].as_ref() {
            Some(p) if p.layout.matches(&layout, &config) => &p.buffer,
            _ => return Ok(false),
        };
        let anchor_noise_buf = &self.anchor_noise[anchor_idx];
        let slot = &mut self.slots[frame_slot];
        ensure_pyramid_slot(&self.context, &mut slot.current_pyr, &layout, &config)?;

        let tile_count = layout.grid.tile_count();
        self.timestamps
            .record_reset(command_buffer, frame_slot)
            .map_err(MotionVulkanError::Gpu)?;
        self.timestamps
            .record_point(command_buffer, frame_slot, 0, TimestampStage::AllCommandsDone)
            .map_err(MotionVulkanError::Gpu)?;

        let current_pyr_buf = &slot
            .current_pyr
            .as_ref()
            .ok_or_else(|| MotionVulkanError::InvalidInputLayout {
                what: "пирамида кадра в слоте не выделена".to_owned(),
            })?
            .buffer;
        let build_target = PyramidBuildTarget {
            pyr_uniforms: &mut slot.pyr_uniforms,
            pyr_noise_hist: &slot.pyr_noise_hist,
            tile_noise: &slot.tile_noise,
            dst_pyr: current_pyr_buf,
            anchor_noise_in: anchor_noise_buf,
            anchor_noise_out: &slot.current_noise,
        };
        record_cell_pyramid_and_noise(
            &self.context,
            &mut self.pipelines,
            &mut self.timestamps,
            command_buffer,
            frame_slot,
            &layout,
            req.packed_cell_dn,
            build_target,
            NoiseHistTarget::SlotPair,
            tile_count,
        )?;
        record_compute_pass_dependency(&self.context, command_buffer);

        let align_bytes = encode_align_params(&AlignDispatchParams {
            layout: &layout,
            seed: &req.seed_preview,
            config: &config,
            start_level: config.levels - 1,
            end_level: config.finest_level,
            check_texture_level: Some(config.finest_level),
            compute_residual_noise: false,
            use_capped_noise: false,
        });
        slot.align_uniforms.write_bytes(0, &align_bytes)?;
        self.pipelines.tile_align_lk.bind(
            frame_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: anchor_pyr_buf.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: current_pyr_buf.read_only_binding(),
                },
                BindingWrite {
                    binding: 2,
                    resource: slot.align_uniforms.binding(),
                },
                BindingWrite {
                    binding: 3,
                    resource: slot.tile_noise.read_only_binding(),
                },
                BindingWrite {
                    binding: 4,
                    resource: slot.tile_results.read_write_binding(),
                },
                BindingWrite {
                    binding: 5,
                    resource: slot.residual_hist.read_write_binding(),
                },
            ],
        )?;
        self.pipelines.tile_align_lk.record_dispatch(
            command_buffer,
            frame_slot,
            &[],
            WorkgroupCount {
                x: tile_count as u32,
                y: 1,
                z: 1,
            },
        )?;
        self.timestamps
            .record_point(command_buffer, frame_slot, 4, TimestampStage::ComputeShaderDone)
            .map_err(MotionVulkanError::Gpu)?;
        record_compute_pass_dependency(&self.context, command_buffer);

        let solve_bytes = encode_solve_uniforms(&SolveUniformInput {
            layout: &layout,
            config: &config,
            seed: &req.seed_preview,
            eval_point_preview: req.eval_point_preview,
            alignment_tolerance_px: req.alignment_tolerance_px,
            gyro_fallback_allowed: req.gyro_fallback_allowed,
            anchor_origin_cells: req.anchor_origin_cells,
            patch_fused_enabled: req.patch_fused_enabled,
        });
        slot.solve_uniforms.write_bytes(0, &solve_bytes)?;
        self.pipelines.tile_solve_homography.bind(
            frame_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: slot.tile_results.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: slot.solve_uniforms.binding(),
                },
                BindingWrite {
                    binding: 2,
                    resource: req.fused_frame_storage,
                },
                BindingWrite {
                    binding: 3,
                    resource: slot.solve_diag.binding(),
                },
            ],
        )?;
        self.pipelines.tile_solve_homography.record_dispatch(
            command_buffer,
            frame_slot,
            &[],
            WorkgroupCount { x: 1, y: 1, z: 1 },
        )?;
        slot.solve_diag.record_compute_write_to_host_read(command_buffer);

        self.timestamps
            .record_point(command_buffer, frame_slot, 5, TimestampStage::ComputeShaderDone)
            .map_err(MotionVulkanError::Gpu)?;

        slot.pending_is_restart = false;
        slot.pending_has_solver = true;
        slot.pending_prev_anchor_idx = None;
        Ok(true)
    }

    /// Освобождает дескрипторы и читает тайминги + диагностику решателя ПОСЛЕ fence слота.
    pub fn collect_slot(&mut self, frame_slot: usize) -> Result<InlineAlignSlotReport, MotionVulkanError> {
        self.validate_slot(frame_slot)?;
        self.pipelines.release_slot_after_fence(frame_slot)?;

        let slot = &mut self.slots[frame_slot];
        let had_solver = slot.pending_has_solver;
        slot.pending_has_solver = false;
        slot.pending_is_restart = false;
        slot.pending_prev_anchor_idx = None;

        let (gpu_time, stage_times_ms) = match self.timestamps.try_collect(frame_slot)? {
            TimestampCollect::Ready(spans) => {
                let stages = (spans.spans.len() >= 5).then(|| InlineAlignStageTimesMs {
                    pyr_base_ms: spans.spans[0].duration_ns as f32 * 1e-6,
                    pyr_down_ms: spans.spans[1].duration_ns as f32 * 1e-6,
                    noise_hist_ms: spans.spans[2].duration_ns as f32 * 1e-6,
                    lk_ms: spans.spans[3].duration_ns as f32 * 1e-6,
                    solve_ms: spans.spans[4].duration_ns as f32 * 1e-6,
                });
                (Some(Duration::from_nanos(spans.total_ns)), stages)
            }
            TimestampCollect::NotReady | TimestampCollect::NothingRecorded | TimestampCollect::Unsupported => {
                (None, None)
            }
        };
        let solver = if had_solver {
            let bytes = slot.solve_diag.read_bytes(0, SOLVE_DIAG_BYTES as usize)?;
            Some(decode_solve_diagnostics(&bytes)?)
        } else {
            None
        };
        Ok(InlineAlignSlotReport {
            gpu_time,
            stage_times_ms,
            solver,
        })
    }

    /// Командный буфер не ушёл на GPU: откатывает состояние пинг-понга и освобождает дескрипторы слота.
    pub fn note_frame_not_submitted(&mut self, frame_slot: usize) {
        if frame_slot >= self.slots.len() {
            return;
        }
        let _ = self.pipelines.release_slot_after_fence(frame_slot);
        let slot = &mut self.slots[frame_slot];
        if slot.pending_is_restart {
            self.anchor_idx = slot.pending_prev_anchor_idx;
            self.next_anchor_slot = slot.pending_prev_next_anchor;
        }
        slot.pending_is_restart = false;
        slot.pending_has_solver = false;
        slot.pending_prev_anchor_idx = None;
    }

    fn validate_slot(&self, frame_slot: usize) -> Result<(), MotionVulkanError> {
        if frame_slot >= self.slots.len() {
            return Err(MotionVulkanError::InvalidInputLayout {
                what: format!("слот {frame_slot} вне диапазона {}", self.slots.len()),
            });
        }
        Ok(())
    }
}

struct PyramidBuildTarget<'a> {
    pyr_uniforms: &'a mut HostBuffer,
    pyr_noise_hist: &'a DeviceBuffer,
    tile_noise: &'a DeviceBuffer,
    dst_pyr: &'a DeviceBuffer,
    anchor_noise_in: &'a DeviceBuffer,
    anchor_noise_out: &'a DeviceBuffer,
}

fn ensure_pyramid_slot(
    context: &GpuContext,
    slot_pyr: &mut Option<GpuLumaPyramid>,
    layout: &PyramidLayout,
    config: &ImageAlignConfig,
) -> Result<(), MotionVulkanError> {
    let needs_alloc = slot_pyr.as_ref().is_none_or(|p| !p.layout.matches(layout, config));
    if needs_alloc {
        let buffer = DeviceBuffer::new(context, layout.buffer_bytes())?;
        let tile_count = layout.grid.tile_count();
        *slot_pyr = Some(GpuLumaPyramid {
            layout: layout.clone(),
            buffer,
            tile_noise_base: vec![0.0; tile_count],
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "общая запись пирамиды L2..Lk + шума из гистограммы"
)]
fn record_cell_pyramid_and_noise(
    context: &GpuContext,
    pipelines: &mut InlinePipelines,
    timestamps: &mut GpuTimestamps,
    command_buffer: vk::CommandBuffer,
    frame_slot: usize,
    layout: &PyramidLayout,
    packed_cell_dn: DescriptorResource,
    target: PyramidBuildTarget<'_>,
    target_mode: NoiseHistTarget,
    tile_count: usize,
) -> Result<(), MotionVulkanError> {
    let params_bytes = encode_pyramid_params(layout, 0, 0, 0, [0.0; 4]);
    target.pyr_uniforms.write_bytes(0, &params_bytes)?;
    let hist_bytes = (tile_count * HISTOGRAM_BINS * 4) as u64;
    target
        .pyr_noise_hist
        .record_clear_for_compute(command_buffer, hist_bytes)?;

    pipelines.base_cell_dn_l2.bind(
        frame_slot,
        &[
            BindingWrite {
                binding: 0,
                resource: packed_cell_dn,
            },
            BindingWrite {
                binding: 1,
                resource: target.dst_pyr.read_write_binding(),
            },
            BindingWrite {
                binding: 2,
                resource: target.pyr_uniforms.binding(),
            },
            BindingWrite {
                binding: 3,
                resource: target.pyr_noise_hist.read_write_binding(),
            },
        ],
    )?;
    let l0 = &layout.levels[0];
    let base_groups = WorkgroupCount::covering(
        l0.width.div_ceil(2).max(1),
        l0.height.div_ceil(2).max(1),
        pipelines.local_16x16,
    );
    pipelines
        .base_cell_dn_l2
        .record_dispatch(command_buffer, frame_slot, &[], base_groups)?;
    timestamps
        .record_point(command_buffer, frame_slot, 1, TimestampStage::ComputeShaderDone)
        .map_err(MotionVulkanError::Gpu)?;
    record_compute_pass_dependency(context, command_buffer);

    // Даунсэмпл L2 -> L3 -> L4 и декодирование MAD-шума идут над непересекающимися буферами.
    let level_count = layout.levels.len();
    let mut src_level = 2_usize;
    if src_level + 1 < level_count {
        pipelines.downsample.bind(
            frame_slot,
            &[BindingWrite {
                binding: 0,
                resource: target.dst_pyr.read_write_binding(),
            }],
        )?;
        while src_level + 1 < level_count {
            let steps = (level_count - 1 - src_level).min(4);
            let push = encode_downsample_push(layout, src_level, steps);
            let dst1 = &layout.levels[src_level + 1];
            let groups = downsample_groups(dst1.width, dst1.height, pipelines.local_16x16);
            pipelines
                .downsample
                .record_dispatch(command_buffer, frame_slot, &push, groups)?;
            src_level += steps;
            if src_level + 1 < level_count {
                record_compute_pass_dependency(context, command_buffer);
            }
        }
    }
    timestamps
        .record_point(command_buffer, frame_slot, 2, TimestampStage::ComputeShaderDone)
        .map_err(MotionVulkanError::Gpu)?;

    pipelines.tile_noise_from_hist.bind(
        frame_slot,
        &[
            BindingWrite {
                binding: 0,
                resource: target.pyr_noise_hist.read_only_binding(),
            },
            BindingWrite {
                binding: 1,
                resource: target.anchor_noise_in.read_only_binding(),
            },
            BindingWrite {
                binding: 2,
                resource: target.anchor_noise_out.read_write_binding(),
            },
            BindingWrite {
                binding: 3,
                resource: target.tile_noise.read_write_binding(),
            },
        ],
    )?;
    let push = encode_noise_hist_push(target_mode, BASE_NOISE_FLOOR as f32);
    pipelines.tile_noise_from_hist.record_dispatch(
        command_buffer,
        frame_slot,
        &push,
        WorkgroupCount {
            x: tile_count as u32,
            y: 1,
            z: 1,
        },
    )?;
    timestamps
        .record_point(command_buffer, frame_slot, 3, TimestampStage::ComputeShaderDone)
        .map_err(MotionVulkanError::Gpu)?;
    Ok(())
}

#[derive(Clone, Copy)]
enum NoiseHistTarget {
    Anchor,
    SlotPair,
}

fn encode_noise_hist_push(target: NoiseHistTarget, base_noise_floor: f32) -> [u8; 16] {
    let mode: u32 = match target {
        NoiseHistTarget::Anchor => 0,
        NoiseHistTarget::SlotPair => 1,
    };
    let mut out = [0_u8; 16];
    out[0..4].copy_from_slice(&mode.to_le_bytes());
    out[4..8].copy_from_slice(&base_noise_floor.to_le_bytes());
    out
}
