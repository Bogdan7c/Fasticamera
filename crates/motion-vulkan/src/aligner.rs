//! GPU-исполнитель совмещения кадров по картинке: строит пирамиды и гоняет Лукаса–Канаде по плиткам,
//! а общую устойчивую подгонку забирает у `camera-motion` без дублирования логики.

use ash::vk;
use camera_motion::image_align::ImageFit;
use camera_motion::image_align::tile_fit::{
    TileMeasurementInput, TileMeasurementOutcome, compute_residual_noise_caps, fit_needs_refinement,
    rebase_fit_onto_seed, summarize_tile_measurements,
};
use camera_motion::{ImageAlignConfig, ImageFailure, TargetToReference};
use gpu_vulkan::compute::{BindingWrite, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::kit_test_support::run_one_shot_blocking;

use crate::error::MotionVulkanError;
use crate::histogram::{HISTOGRAM_BINS, residual_noise_base_from_histogram};
use crate::layout::{AlignmentSchedule, PyramidLayout};
use crate::pipelines::MotionPipelines;
use crate::pyramid::{
    BuildPyramidRecord, GpuLumaPyramid, PyramidInput, PyramidSourceKind, decode_tile_noises, input_dimensions,
    record_build_pyramid, upload_u16_mosaic, validate_mosaic_source,
};
use crate::uniforms::{
    AlignDispatchParams, TILE_RESULT_BYTES, decode_tile_result, encode_align_params, encode_tile_noise_entries,
};

const DEFAULT_MAX_TILES: usize = 64;

/// Буферы одного слота кадров (чтобы стенд насыщения и асинхронные очереди не сталкивались на дескрипторах).
pub(crate) struct AlignSlotBuffers {
    pub pyr_uniforms: HostBuffer,
    pub pyr_noise_hist: HostBuffer,
    pub align_uniforms: HostBuffer,
    pub tile_noise: HostBuffer,
    pub tile_results: HostBuffer,
    pub residual_hist: HostBuffer,
    pub tile_capacity: usize,
}

impl AlignSlotBuffers {
    fn new(context: &GpuContext, tile_capacity: usize) -> Result<Self, MotionVulkanError> {
        let cap = tile_capacity.max(1);
        Ok(Self {
            pyr_uniforms: HostBuffer::new(context, 80, HostBufferUsage::UniformParameters)?,
            pyr_noise_hist: HostBuffer::new(
                context,
                (cap * HISTOGRAM_BINS * 4) as u64,
                HostBufferUsage::ReadWriteStorage,
            )?,
            align_uniforms: HostBuffer::new(context, 224, HostBufferUsage::UniformParameters)?,
            tile_noise: HostBuffer::new(context, (cap * 16) as u64, HostBufferUsage::ReadOnlyStorage)?,
            tile_results: HostBuffer::new(
                context,
                (cap * TILE_RESULT_BYTES) as u64,
                HostBufferUsage::ReadWriteStorage,
            )?,
            residual_hist: HostBuffer::new(
                context,
                (cap * HISTOGRAM_BINS * 4) as u64,
                HostBufferUsage::ReadWriteStorage,
            )?,
            tile_capacity: cap,
        })
    }

    fn ensure_capacity(&mut self, context: &GpuContext, needed_tiles: usize) -> Result<(), MotionVulkanError> {
        if needed_tiles <= self.tile_capacity {
            return Ok(());
        }
        *self = Self::new(context, needed_tiles)?;
        Ok(())
    }

    fn memory_bytes(&self) -> u64 {
        self.pyr_uniforms.size_bytes()
            + self.pyr_noise_hist.size_bytes()
            + self.align_uniforms.size_bytes()
            + self.tile_noise.size_bytes()
            + self.tile_results.size_bytes()
            + self.residual_hist.size_bytes()
    }
}

/// Владелец compute-пайплайнов и рабочих буферов совмещения кадров на GPU.
pub struct GpuImageAligner {
    context: GpuContext,
    pipelines: MotionPipelines,
    slots: Vec<AlignSlotBuffers>,
}

impl GpuImageAligner {
    /// Создаёт исполнитель на контексте `context` с `frame_slots` слотами дескрипторов.
    /// Все 6 SPIR-V пайплайнов компилируются здесь (до любого кадра).
    pub fn new(context: &GpuContext, frame_slots: usize) -> Result<Self, MotionVulkanError> {
        if frame_slots == 0 {
            return Err(MotionVulkanError::InvalidInputLayout {
                what: "число слотов должно быть больше нуля".to_owned(),
            });
        }
        let pipelines = MotionPipelines::new(context, frame_slots)?;
        let mut slots = Vec::with_capacity(frame_slots);
        for _ in 0..frame_slots {
            slots.push(AlignSlotBuffers::new(context, DEFAULT_MAX_TILES)?);
        }
        Ok(Self {
            context: context.clone(),
            pipelines,
            slots,
        })
    }

    /// Память служебных буферов всех слотов (пирамиды считаются отдельно).
    pub fn scratch_memory_bytes(&self) -> u64 {
        self.slots.iter().map(AlignSlotBuffers::memory_bytes).sum()
    }

    /// Блокирующее построение пирамиды яркости на GPU (для тестов паритета и разовых замеров).
    pub fn build_pyramid_blocking(
        &mut self,
        input: PyramidInput<'_>,
        config: &ImageAlignConfig,
    ) -> Result<GpuLumaPyramid, MotionVulkanError> {
        let (width, height, origin) = input_dimensions(&input)?;
        let layout = PyramidLayout::new(width, height, origin, config).map_err(MotionVulkanError::Align)?;
        let tile_count = layout.grid.tile_count();
        self.slots[0].ensure_capacity(&self.context, tile_count)?;

        let out_buffer = DeviceBuffer::new(&self.context, layout.buffer_bytes())?;
        let mut u16_holder: Option<HostBuffer> = None;
        let (raw_binding, source_kind, row_stride, src_offset, black_level) = match input {
            PyramidInput::PackedRaw10 { source, black_level } | PyramidInput::SampledR16 { source, black_level } => {
                let (binding, kind, _, _, stride) = validate_mosaic_source(&source)?;
                (binding, kind, stride, (0, 0), black_level)
            }
            PyramidInput::UnpackedU16(view) => {
                let (host, stride, ox, oy) = upload_u16_mosaic(&self.context, &view)?;
                let binding = host.binding();
                u16_holder = Some(host);
                (
                    binding,
                    PyramidSourceKind::UnpackedU16,
                    stride,
                    (ox, oy),
                    view.black_level,
                )
            }
        };

        let context = self.context.clone();
        let pipelines = &mut self.pipelines;
        let slot = &mut self.slots[0];
        run_one_shot_blocking(&context, |command_buffer| {
            record_build_pyramid(
                command_buffer,
                BuildPyramidRecord {
                    context: &context,
                    pipelines,
                    frame_slot: 0,
                    layout: &layout,
                    raw_binding,
                    source_kind,
                    src_row_stride: row_stride,
                    src_offset,
                    black_level,
                    out_buffer: &out_buffer,
                    params_buffer: &mut slot.pyr_uniforms,
                    noise_hist_buffer: &slot.pyr_noise_hist,
                },
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
        })?;
        self.pipelines.release_slot_after_fence(0)?;
        drop(u16_holder);

        let tile_noise_base = decode_tile_noises(&self.slots[0].pyr_noise_hist, tile_count)?;
        Ok(GpuLumaPyramid {
            layout,
            buffer: out_buffer,
            tile_noise_base,
        })
    }

    /// Блокирующее совмещение двух пирамид на GPU по расписанию `schedule` (результат эквивалентен `camera-motion`).
    pub fn align_blocking(
        &mut self,
        reference: &GpuLumaPyramid,
        target: &GpuLumaPyramid,
        seed: &TargetToReference,
        config: &ImageAlignConfig,
        schedule: AlignmentSchedule,
    ) -> Result<ImageFit, MotionVulkanError> {
        config
            .validate()
            .map_err(|e| MotionVulkanError::Align(ImageFailure::InvalidSettings(e)))?;
        if (reference.layout.mosaic_width, reference.layout.mosaic_height)
            != (target.layout.mosaic_width, target.layout.mosaic_height)
        {
            return Err(MotionVulkanError::Align(ImageFailure::SizeMismatch));
        }
        if !reference.layout.is_built_for(config) || !target.layout.is_built_for(config) {
            return Err(MotionVulkanError::Align(ImageFailure::PyramidSettingsMismatch));
        }

        let tile_count = target.layout.grid.tile_count();
        self.slots[0].ensure_capacity(&self.context, tile_count)?;

        let coarsest = config.levels - 1;
        let finest = config.finest_level;
        let frame_bounds = target.layout.frame_bounds();

        if schedule == AlignmentSchedule::CoarseThenFine && coarsest > finest {
            let first_stage = self.run_lk_stage_blocking(
                reference,
                target,
                seed,
                config,
                StageRun {
                    start_level: coarsest,
                    end_level: finest + 1,
                    check_texture_level: Some(finest),
                    compute_residual_noise: false,
                    capped_noise: None,
                    cached_target_info: None,
                },
            );
            let first_fit = match first_stage.and_then(|m| {
                summarize_tile_measurements(target.layout.grid, frame_bounds, seed, &m, config)
                    .map_err(MotionVulkanError::Align)
            }) {
                Ok(fit) => fit,
                Err(MotionVulkanError::Align(ImageFailure::TooFewInliers { .. })) => {
                    return self.align_full_two_stage_blocking(reference, target, seed, config);
                }
                Err(err) => return Err(err),
            };

            let second_measurements = self.run_lk_stage_blocking(
                reference,
                target,
                &first_fit.transform,
                config,
                StageRun {
                    start_level: finest,
                    end_level: finest,
                    check_texture_level: Some(finest),
                    compute_residual_noise: true,
                    capped_noise: None,
                    cached_target_info: None,
                },
            )?;
            let caps = compute_residual_noise_caps(&second_measurements);
            let final_measurements = if caps.iter().any(Option::is_some) {
                self.run_lk_stage_blocking(
                    reference,
                    target,
                    &first_fit.transform,
                    config,
                    StageRun {
                        start_level: finest,
                        end_level: finest,
                        check_texture_level: Some(finest),
                        compute_residual_noise: false,
                        capped_noise: Some(&caps),
                        cached_target_info: None,
                    },
                )?
            } else {
                second_measurements
            };
            let second_fit = summarize_tile_measurements(
                target.layout.grid,
                frame_bounds,
                &first_fit.transform,
                &final_measurements,
                config,
            )
            .map_err(MotionVulkanError::Align)?;
            Ok(rebase_fit_onto_seed(second_fit, &first_fit.transform, seed))
        } else {
            self.align_full_two_stage_blocking(reference, target, seed, config)
        }
    }

    fn align_full_two_stage_blocking(
        &mut self,
        reference: &GpuLumaPyramid,
        target: &GpuLumaPyramid,
        seed: &TargetToReference,
        config: &ImageAlignConfig,
    ) -> Result<ImageFit, MotionVulkanError> {
        let coarsest = config.levels - 1;
        let finest = config.finest_level;
        let frame_bounds = target.layout.frame_bounds();

        let first_measurements = self.run_lk_stage_blocking(
            reference,
            target,
            seed,
            config,
            StageRun {
                start_level: coarsest,
                end_level: finest,
                check_texture_level: Some(finest),
                compute_residual_noise: true,
                capped_noise: None,
                cached_target_info: None,
            },
        )?;
        let first_fit =
            summarize_tile_measurements(target.layout.grid, frame_bounds, seed, &first_measurements, config)
                .map_err(MotionVulkanError::Align)?;
        let caps = compute_residual_noise_caps(&first_measurements);
        if !fit_needs_refinement(&first_fit, seed) && caps.iter().all(Option::is_none) {
            return Ok(first_fit);
        }

        let second_measurements = self.run_lk_stage_blocking(
            reference,
            target,
            &first_fit.transform,
            config,
            StageRun {
                start_level: coarsest,
                end_level: finest,
                check_texture_level: Some(finest),
                compute_residual_noise: false,
                capped_noise: Some(&caps),
                cached_target_info: None,
            },
        )?;
        match summarize_tile_measurements(
            target.layout.grid,
            frame_bounds,
            &first_fit.transform,
            &second_measurements,
            config,
        ) {
            Ok(second_fit) => Ok(rebase_fit_onto_seed(second_fit, &first_fit.transform, seed)),
            Err(_) => Ok(first_fit),
        }
    }

    fn run_lk_stage_blocking(
        &mut self,
        reference: &GpuLumaPyramid,
        target: &GpuLumaPyramid,
        seed: &TargetToReference,
        config: &ImageAlignConfig,
        stage: StageRun<'_>,
    ) -> Result<Vec<TileMeasurementInput>, MotionVulkanError> {
        let tile_count = target.layout.grid.tile_count();
        let align_bytes = encode_align_params(&AlignDispatchParams {
            layout: &target.layout,
            seed,
            config,
            start_level: stage.start_level,
            end_level: stage.end_level,
            check_texture_level: stage.check_texture_level,
            compute_residual_noise: stage.compute_residual_noise,
            use_capped_noise: stage.capped_noise.is_some(),
        });
        let noise_bytes = encode_tile_noise_entries(
            &reference.tile_noise_base,
            stage.capped_noise.unwrap_or(&[]),
            &target.tile_noise_base,
            stage.cached_target_info.unwrap_or(&[]),
        );

        let slot = &mut self.slots[0];
        slot.align_uniforms.write_bytes(0, &align_bytes)?;
        slot.tile_noise.write_bytes(0, &noise_bytes)?;

        let pipelines = &mut self.pipelines;
        let compute_res_noise = stage.compute_residual_noise;
        run_one_shot_blocking(&self.context, |command_buffer| {
            Self::record_lk_dispatch(
                pipelines,
                slot,
                0,
                command_buffer,
                &reference.buffer,
                &target.buffer,
                tile_count,
                compute_res_noise,
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            slot.tile_results.record_compute_write_to_host_read(command_buffer);
            if compute_res_noise {
                slot.residual_hist.record_compute_write_to_host_read(command_buffer);
            }
            Ok(())
        })?;
        self.pipelines.release_slot_after_fence(0)?;

        Self::decode_slot_measurements(
            slot,
            reference.tile_noise_base(),
            &target.layout,
            config,
            stage.compute_residual_noise,
            stage.capped_noise,
            stage.cached_target_info,
        )
    }

    /// Проверяет вместимость буферов слота под `tile_count` плиток и отдаёт сырые части.
    pub(crate) fn ensure_slot_and_parts(
        &mut self,
        slot_idx: usize,
        tile_count: usize,
    ) -> Result<(&GpuContext, &mut MotionPipelines, &mut AlignSlotBuffers), MotionVulkanError> {
        self.slots[slot_idx].ensure_capacity(&self.context, tile_count)?;
        Ok((&self.context, &mut self.pipelines, &mut self.slots[slot_idx]))
    }

    /// Записывает привязки и dispatch `tile_align_lk` в командный буфер с буферами слота.
    #[allow(
        clippy::too_many_arguments,
        reason = "внутренний помощник записи ЛК для aligner и session"
    )]
    pub(crate) fn record_lk_dispatch(
        pipelines: &mut MotionPipelines,
        slot: &AlignSlotBuffers,
        descriptor_slot: usize,
        command_buffer: vk::CommandBuffer,
        reference_buf: &DeviceBuffer,
        target_buf: &DeviceBuffer,
        tile_count: usize,
        compute_res_noise: bool,
    ) -> Result<(), MotionVulkanError> {
        if compute_res_noise {
            slot.residual_hist.record_clear_for_compute(command_buffer)?;
        }
        pipelines.tile_align_lk.bind(
            descriptor_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: reference_buf.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: target_buf.read_only_binding(),
                },
                BindingWrite {
                    binding: 2,
                    resource: slot.align_uniforms.binding(),
                },
                BindingWrite {
                    binding: 3,
                    resource: slot.tile_noise.binding(),
                },
                BindingWrite {
                    binding: 4,
                    resource: slot.tile_results.binding(),
                },
                BindingWrite {
                    binding: 5,
                    resource: slot.residual_hist.binding(),
                },
            ],
        )?;
        let groups = WorkgroupCount {
            x: tile_count as u32,
            y: 1,
            z: 1,
        };
        pipelines
            .tile_align_lk
            .record_dispatch(command_buffer, descriptor_slot, &[], groups)?;
        Ok(())
    }

    /// Декодирует результаты плиток и остаточные шумы слота после завершения fence.
    pub(crate) fn decode_slot_measurements(
        slot: &AlignSlotBuffers,
        ref_noise: &[f64],
        layout: &PyramidLayout,
        config: &ImageAlignConfig,
        compute_residual_noise: bool,
        capped_noise: Option<&[Option<f64>]>,
        cached_target_info: Option<&[f64]>,
    ) -> Result<Vec<TileMeasurementInput>, MotionVulkanError> {
        let tile_count = layout.grid.tile_count();
        let result_bytes = slot.tile_results.read_bytes(0, tile_count * TILE_RESULT_BYTES)?;
        let hist_bytes = if compute_residual_noise {
            Some(slot.residual_hist.read_bytes(0, tile_count * HISTOGRAM_BINS * 4)?)
        } else {
            None
        };

        let finest_level = &layout.levels[config.finest_level as usize];
        let mut measurements = Vec::with_capacity(tile_count);
        for (index, cell) in layout.grid.cells().enumerate() {
            let tile = camera_motion::image_align::tile_fit::TileBounds::of_extent_cell(
                finest_level.width,
                finest_level.height,
                layout.grid,
                cell,
            );
            let center = tile.center_in_buffer_for(layout.origin, f64::from(finest_level.buffer_px_per_pixel));
            let cached_info = cached_target_info.and_then(|v| v.get(index).copied());
            let outcome = decode_tile_result(&result_bytes, index, cached_info);
            let single_noise = ref_noise[index];
            let used_noise = capped_noise
                .and_then(|caps| caps.get(index).copied().flatten())
                .map_or(single_noise, |cap| cap.min(single_noise));

            let residual_noise_base = if let Some(ref h_bytes) = hist_bytes {
                if matches!(outcome, TileMeasurementOutcome::Measured { .. }) {
                    let mut bins = [0_u32; HISTOGRAM_BINS];
                    let base = index * HISTOGRAM_BINS * 4;
                    for (i, bin) in bins.iter_mut().enumerate() {
                        let off = base + i * 4;
                        *bin = u32::from_le_bytes([h_bytes[off], h_bytes[off + 1], h_bytes[off + 2], h_bytes[off + 3]]);
                    }
                    residual_noise_base_from_histogram(&bins, config.finest_level)
                } else {
                    None
                }
            } else {
                None
            };

            measurements.push(TileMeasurementInput {
                cell,
                center,
                outcome,
                used_noise_base: used_noise,
                residual_noise_base,
            });
        }
        Ok(measurements)
    }

    /// Контекст GPU (для внутренней сессии живого выравнивания).
    pub(crate) fn context(&self) -> &GpuContext {
        &self.context
    }

    /// Доступ к контексту, пайплайнам и слотам для стенда насыщения (без дублирования создания ресурсов).
    pub(crate) fn raw_parts(&mut self) -> (&GpuContext, &mut MotionPipelines, &mut [AlignSlotBuffers]) {
        (&self.context, &mut self.pipelines, &mut self.slots)
    }

    /// Одиночная запись прохода `tile_align_lk` в командный буфер (для стенда насыщения).
    #[allow(clippy::too_many_arguments, reason = "внутренний помощник записи одного прохода")]
    pub(crate) fn record_lk_pass_for_bench(
        pipelines: &mut MotionPipelines,
        uniforms: &mut HostBuffer,
        tile_noise: &mut HostBuffer,
        tile_results: &HostBuffer,
        residual_hist: &HostBuffer,
        descriptor_slot: usize,
        command_buffer: vk::CommandBuffer,
        reference_buf: &DeviceBuffer,
        target_buf: &DeviceBuffer,
        layout: &PyramidLayout,
        stage_params: &AlignDispatchParams<'_>,
        ref_noise: &[f64],
        tgt_noise: &[f64],
    ) -> Result<(), MotionVulkanError> {
        let tile_count = layout.grid.tile_count();
        let align_bytes = encode_align_params(stage_params);
        let noise_bytes = encode_tile_noise_entries(ref_noise, &[], tgt_noise, &[]);
        uniforms.write_bytes(0, &align_bytes)?;
        tile_noise.write_bytes(0, &noise_bytes)?;
        if stage_params.compute_residual_noise {
            residual_hist.record_clear_for_compute(command_buffer)?;
        }
        pipelines.tile_align_lk.bind(
            descriptor_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: reference_buf.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: target_buf.read_only_binding(),
                },
                BindingWrite {
                    binding: 2,
                    resource: uniforms.binding(),
                },
                BindingWrite {
                    binding: 3,
                    resource: tile_noise.binding(),
                },
                BindingWrite {
                    binding: 4,
                    resource: tile_results.binding(),
                },
                BindingWrite {
                    binding: 5,
                    resource: residual_hist.binding(),
                },
            ],
        )?;
        let groups = WorkgroupCount {
            x: tile_count as u32,
            y: 1,
            z: 1,
        };
        pipelines
            .tile_align_lk
            .record_dispatch(command_buffer, descriptor_slot, &[], groups)?;
        Ok(())
    }
}

struct StageRun<'a> {
    start_level: u32,
    end_level: u32,
    check_texture_level: Option<u32>,
    compute_residual_noise: bool,
    capped_noise: Option<&'a [Option<f64>]>,
    cached_target_info: Option<&'a [f64]>,
}
