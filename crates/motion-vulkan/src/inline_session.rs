//! Встроенная GPU-сессия выравнивания внутри командного буфера `FusedDenoiser` (вариант 2.1, сессия `09`).
//!
//! Убирает оба источника торможения из живого видоискателя:
//! * **нет повторного чтения RAW10** — пирамида (L2..L4, ~130 КБ) строится напрямую из `RGBA16F` ячеек;
//! * **нет `vkWaitForFences` на CPU** — оценка шума по гистограммам, спуск Лукаса–Канаде и подгонка
//!   гомографии исполняются в том же командном буфере до Прохода 2 `FusedDenoiser` и патчат `FusedFrame`.

use std::time::Duration;

use ash::vk;
use camera_contract::geometry::PixelSize;
use camera_motion::TargetToReference;
use camera_motion::image_align::MosaicOrigin;
use gpu_vulkan::compute::{BindingWrite, DescriptorResource, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};

use crate::error::MotionVulkanError;
use crate::histogram::HISTOGRAM_BINS;
use crate::inline_pipelines::InlinePipelines;
use crate::inline_state::{
    AnchorGpuState, AnchorGpuStateBuffer, InlineAnchorMode, NoiseHistTarget, PyramidBuildTarget, ensure_pyramid_slot,
    record_cell_pyramid_and_noise,
};
use crate::inline_tiles::{InlineTileResults, SlotTileCopy};
use crate::inline_uniforms::{
    INLINE_MAX_TILES, InlineAlignDiagnostics, SOLVE_DIAG_BYTES, SOLVE_UNIFORM_BYTES, SolveUniformInput,
    decode_solve_diagnostics, encode_solve_uniforms, inline_preview_align_config,
};
use crate::layout::PyramidLayout;
use crate::pyramid::GpuLumaPyramid;
use crate::uniforms::{AlignDispatchParams, TILE_RESULT_BYTES, encode_align_params};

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
    /// Режим опоры: классический CPU origin или автономный GPU `AnchorGpuState` со скользящим ключевым кадром.
    pub anchor_mode: InlineAnchorMode,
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
    pending_prev_epoch: u32,
    pending_swapped_anchor_slot: Option<usize>,
    /// Копия результатов плиток для журнала (только по просьбе; без просьбы ничего не выделяется и не записывается).
    tile_copy: SlotTileCopy,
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
            pending_prev_epoch: 0,
            pending_swapped_anchor_slot: None,
            tile_copy: SlotTileCopy::default(),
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
/// Держит кольцо опорных пирамид (`frame_slots + 2`) и отдельную пирамиду `current_pyr` внутри каждого
/// слота `frame_slot`, поэтому конвейерные кадры в полёте никогда не перезаписывают данные друг друга.
pub struct InlineAlignmentSession {
    context: GpuContext,
    pipelines: InlinePipelines,
    anchors: Vec<Option<GpuLumaPyramid>>,
    anchor_noise: Vec<DeviceBuffer>,
    anchor_state: AnchorGpuStateBuffer,
    anchor_idx: Option<usize>,
    next_anchor_slot: usize,
    epoch: u32,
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
        // Кольцо длины `frame_slots + 2`: активный ключ + до `frame_slots` слотов в полёте + свободный слот назначения.
        let anchor_ring_len = frame_slots + 2;
        let mut anchors = Vec::with_capacity(anchor_ring_len);
        let mut anchor_noise = Vec::with_capacity(anchor_ring_len);
        for _ in 0..anchor_ring_len {
            anchors.push(None);
            anchor_noise.push(DeviceBuffer::new(context, (INLINE_MAX_TILES * 16) as u64)?);
        }
        let anchor_state = AnchorGpuStateBuffer::new(context)?;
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
            anchor_state,
            anchor_idx: None,
            next_anchor_slot: 0,
            epoch: 0,
            slots,
            timestamps,
        })
    }

    pub fn has_anchor(&self) -> bool {
        self.anchor_idx.is_some_and(|idx| self.anchors[idx].is_some())
    }

    pub fn clear_anchor(&mut self) {
        self.anchor_idx = None;
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Читает текущее GPU-состояние якоря (блокирующая диагностическая операция для тестов).
    pub fn anchor_gpu_state_blocking(&self) -> Result<AnchorGpuState, MotionVulkanError> {
        self.anchor_state.read_back_blocking().map_err(MotionVulkanError::Gpu)
    }

    pub fn memory_bytes(&self) -> u64 {
        let anchor_pyr: u64 = self.anchors.iter().flatten().map(GpuLumaPyramid::memory_bytes).sum();
        let noise: u64 = self.anchor_noise.iter().map(DeviceBuffer::size_bytes).sum();
        let slots: u64 = self.slots.iter().map(InlineSlotBuffers::memory_bytes).sum();
        anchor_pyr + noise + self.anchor_state.size_bytes() + slots
    }

    /// Память буферов копии плиток для журнала (0 — слой журнала не взводили). В [`Self::memory_bytes`] НЕ входит:
    /// диагностика памяти совмещения не должна зависеть от того, включён ли журнал (E10).
    pub fn tile_copy_memory_bytes(&self) -> u64 {
        self.slots.iter().map(|slot| slot.tile_copy.memory_bytes()).sum()
    }

    /// Записывает построение опорной пирамиды и её шумов из `packed_cell_dn` (`Restart`) с экспозицией 0.
    pub fn record_anchor(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        mosaic_extent: PixelSize,
        packed_cell_dn: DescriptorResource,
    ) -> Result<(), MotionVulkanError> {
        self.record_anchor_with_exposure(command_buffer, frame_slot, mosaic_extent, packed_cell_dn, 0.0)
    }

    /// Записывает построение опорной пирамиды, её шумов и начального `AnchorGpuState` (`Restart`).
    /// Потребитель должен защитить слот `frame_slot` его обычным fence цикла рендера.
    pub fn record_anchor_with_exposure(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        mosaic_extent: PixelSize,
        packed_cell_dn: DescriptorResource,
        cur_exposure_product: f32,
    ) -> Result<(), MotionVulkanError> {
        self.validate_slot(frame_slot)?;
        let prev_anchor = self.anchor_idx;
        let prev_next = self.next_anchor_slot;
        let prev_epoch = self.epoch;
        let next_epoch = prev_epoch.wrapping_add(1);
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
            anchor_state: &self.anchor_state,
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
            NoiseHistTarget::Anchor {
                epoch: next_epoch,
                cur_exposure_product,
            },
            tile_count,
        )?;
        // Делаем обновлённый `AnchorGpuState` видимым последующим проходам/слотам в этом же command buffer.
        record_compute_pass_dependency(&self.context, command_buffer);

        for pt in 4..=5 {
            self.timestamps
                .record_point(command_buffer, frame_slot, pt, TimestampStage::ComputeShaderDone)
                .map_err(MotionVulkanError::Gpu)?;
        }

        slot.pending_is_restart = true;
        slot.pending_has_solver = false;
        // Кадр-опора плиток не считает: копировать нечего (просьба слота, если была, тоже снимается).
        slot.tile_copy.clear();
        slot.pending_prev_anchor_idx = prev_anchor;
        slot.pending_prev_next_anchor = prev_next;
        slot.pending_prev_epoch = prev_epoch;
        slot.pending_swapped_anchor_slot = None;
        self.anchor_idx = Some(target_idx);
        self.next_anchor_slot = next_after;
        self.epoch = next_epoch;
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
        // Просьба скопировать результаты плиток одноразовая: запись совмещения забирает её, даже если опоры ещё нет.
        let copy_tile_results = self.slots[frame_slot].tile_copy.take_request();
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
            anchor_state: &self.anchor_state,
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
            anchor_mode: req.anchor_mode,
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
                BindingWrite {
                    binding: 4,
                    resource: self.anchor_state.read_write_binding(),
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
        if copy_tile_results {
            // Работа только для журнала (FR33): результаты плиток как есть, до складывания в одну гомографию. Отказ
            // копии не отказ совмещения (E10): он ждёт в слоте ([`Self::take_tile_copy_failure`]).
            slot.tile_copy.record_copy(
                command_buffer,
                &slot.tile_results,
                (layout.grid.columns, layout.grid.rows),
                frame_slot,
            );
        }
        // Гарантируем видимость обновлённого `AnchorGpuState` для последующих кадров в том же command buffer.
        if matches!(req.anchor_mode, InlineAnchorMode::GpuSlidingKeyframe { .. }) {
            record_compute_pass_dependency(&self.context, command_buffer);
        }

        self.timestamps
            .record_point(command_buffer, frame_slot, 5, TimestampStage::ComputeShaderDone)
            .map_err(MotionVulkanError::Gpu)?;

        slot.pending_is_restart = false;
        slot.pending_has_solver = true;
        slot.pending_swapped_anchor_slot = None;
        if matches!(
            req.anchor_mode,
            InlineAnchorMode::GpuSlidingKeyframe {
                promote_kf_candidate: true,
                ..
            }
        ) {
            // Zero-copy своп: пирамида и шум текущего слота становятся новым ключевым кадром в кольце,
            // а старый свободный слот кольца переходит в `slot.current_*` на следующий цикл.
            let promote_idx = self.next_anchor_slot;
            let next_after = (promote_idx + 1) % self.anchors.len();
            std::mem::swap(&mut self.anchors[promote_idx], &mut slot.current_pyr);
            std::mem::swap(&mut self.anchor_noise[promote_idx], &mut slot.current_noise);
            slot.pending_swapped_anchor_slot = Some(promote_idx);
            slot.pending_prev_anchor_idx = Some(anchor_idx);
            slot.pending_prev_next_anchor = promote_idx;
            self.anchor_idx = Some(promote_idx);
            self.next_anchor_slot = next_after;
        } else {
            slot.pending_prev_anchor_idx = None;
        }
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
        slot.pending_swapped_anchor_slot = None;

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
            self.epoch = slot.pending_prev_epoch;
        } else if let Some(promote_idx) = slot.pending_swapped_anchor_slot.take() {
            // Откатываем zero-copy своп буферов ключевого кадра.
            std::mem::swap(&mut self.anchors[promote_idx], &mut slot.current_pyr);
            std::mem::swap(&mut self.anchor_noise[promote_idx], &mut slot.current_noise);
            self.anchor_idx = slot.pending_prev_anchor_idx;
            self.next_anchor_slot = slot.pending_prev_next_anchor;
        }
        slot.pending_is_restart = false;
        slot.pending_has_solver = false;
        slot.pending_prev_anchor_idx = None;
        slot.tile_copy.clear();
    }

    /// Выделяет буферы копии результатов плиток для всех слотов (идемпотентно). Вызывать при взводе слоя журнала — вне
    /// записи кадра: тогда запись совмещения ничего не выделяет. Без вызова просьба [`Self::request_tile_results`]
    /// даёт отказ копии ([`MotionVulkanError::TileCopyNotPrepared`]), а не выделение посреди записи.
    pub fn prepare_tile_results(&mut self) -> Result<(), MotionVulkanError> {
        for slot in &mut self.slots {
            slot.tile_copy.prepare(&self.context)?;
        }
        Ok(())
    }

    /// Просит на ближайшей записи совмещения слота ([`Self::record_align_and_patch`]) дополнительно скопировать
    /// результат КАЖДОЙ плитки Лукаса–Канаде для журнала (решение FR33). Просьба одноразовая: запись без новой просьбы
    /// копии не делает и буфер копии не трогает. Забрать плитки — [`Self::take_tile_results`] после fence слота.
    pub fn request_tile_results(&mut self, frame_slot: usize) -> Result<(), MotionVulkanError> {
        self.validate_slot(frame_slot)?;
        self.slots[frame_slot].tile_copy.request();
        Ok(())
    }

    /// Записана ли в слоте копия плиток, которую ещё не забрали [`Self::take_tile_results`] (`false` для слота вне кольца).
    pub fn has_pending_tile_results(&self, frame_slot: usize) -> bool {
        self.slots
            .get(frame_slot)
            .is_some_and(|slot| slot.tile_copy.is_pending())
    }

    /// Отказ копии плиток на последней записи слота (отдаётся один раз; `None` — копия снята или не просилась). Само
    /// совмещение на этой записи выполнено как обычно: пропали только плитки журнала.
    pub fn take_tile_copy_failure(
        &mut self,
        frame_slot: usize,
    ) -> Result<Option<MotionVulkanError>, MotionVulkanError> {
        self.validate_slot(frame_slot)?;
        Ok(self.slots[frame_slot].tile_copy.take_failure())
    }

    /// Плитки последней записи слота, если копию просили и запись дошла до них (ПОСЛЕ fence слота; отдаются один раз).
    /// `None` — копии нет: не просили, на кадре не было совмещения (опора, нет якоря) или отправка откатилась.
    pub fn take_tile_results(&mut self, frame_slot: usize) -> Result<Option<InlineTileResults>, MotionVulkanError> {
        self.validate_slot(frame_slot)?;
        self.slots[frame_slot].tile_copy.take()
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
