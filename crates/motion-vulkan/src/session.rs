//! Живая сессия GPU-совмещения для видоискателя (`LiveAlignmentSession`, решение `DN104`).
//!
//! Держит заранее скомпилированные пайплайны, одну многоразовую очередь [`OneShotSubmitter`] и ровно две
//! переиспользуемые пирамиды в памяти GPU (опорная и текущая) — без выделения командных пулов, fence-ов
//! и буферов на установившихся кадрах (`created_in_frame == 0`).
//!
//! Обычный кадр строится и уточняется в **один** сабмит на профиле [`screen_preview_align_config`]
//! (`finest_level = 2`, 2 МБ пирамид на 12 Мп) от гироподсказки. Смена опорного кадра — обмен двух
//! пирамид за O(1) через [`LiveAlignmentSession::promote_current_to_anchor`] ПОСЛЕ успешного сабмита
//! основного кадра показа (если основной сабмит не прошёл, опорная пирамида остаётся нетронутой).

use std::time::Duration;

use ash::vk;
use camera_contract::geometry::PixelSize;
use camera_motion::image_align::tile_fit::{
    compute_residual_noise_caps, fit_needs_refinement, rebase_fit_onto_seed, summarize_tile_measurements,
};
use camera_motion::image_align::{ImageFit, MosaicOrigin};
use camera_motion::{ImageAlignConfig, ImageFailure, TargetToReference};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::one_shot_queue::{DrainOutcome, OneShotSubmitter, SubmitError};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::sync::WaitSemaphore;

use crate::aligner::GpuImageAligner;
use crate::error::MotionVulkanError;
use crate::layout::{PyramidLayout, screen_preview_align_config};
use crate::pyramid::{
    BuildPyramidRecord, GpuLumaPyramid, decode_tile_noises, record_build_pyramid, validate_mosaic_source,
};
use crate::uniforms::{AlignDispatchParams, encode_align_params, encode_tile_noise_entries};

const ONE_SHOT_TIMEOUT: Duration = Duration::from_secs(5);
const NOISE_JUMP_RATIO: f64 = 1.5;

/// Нужно ли этой сессии забирать `MosaicSource` у внешнего владельца (камеры) и отдавать назад в этом сабмите.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceQueueHandoff {
    /// Записать `record_acquire_for(Compute)` до пирамиды и `record_release_for(Compute)` после пирамиды
    /// (камера передала кадр; основной рендер-проход далее синхронизируется по очередям симметрично).
    AcquireAndReleaseCompute,
    /// Источник уже находится во владении нашей очереди без смены очереди (тестовые/синтетические кадры).
    AlreadyOwned,
}

/// Как выбирать [`ImageAlignConfig`] для живой сессии совмещения.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LiveAlignmentProfile {
    /// Оптимизированный профиль экранного превью (`finest_level = 2`, 2 МБ пирамид на 12 Мп).
    ScreenPreview,
    /// Явно заданные настройки (для отладки или точных тестов).
    Custom(ImageAlignConfig),
}

/// Многоразовая сессия GPU-совмещения «новый кадр → опорная пирамида памяти».
pub struct LiveAlignmentSession {
    aligner: GpuImageAligner,
    submitter: OneShotSubmitter,
    profile: LiveAlignmentProfile,
    active_config: Option<ImageAlignConfig>,
    anchor_pyramid: Option<GpuLumaPyramid>,
    current_pyramid: Option<GpuLumaPyramid>,
    anchor_ready: bool,
    current_ready: bool,
}

impl LiveAlignmentSession {
    /// Создаёт живую сессию: 11 пайплайнов и 1-слотовая многоразовая очередь команд.
    pub fn new(context: &GpuContext, profile: LiveAlignmentProfile) -> Result<Self, MotionVulkanError> {
        if let LiveAlignmentProfile::Custom(cfg) = &profile {
            cfg.validate()
                .map_err(|e| MotionVulkanError::Align(ImageFailure::InvalidSettings(e)))?;
        }
        let aligner = GpuImageAligner::new(context, 1)?;
        let submitter = OneShotSubmitter::new(context, 1)?;
        Ok(Self {
            aligner,
            submitter,
            profile,
            active_config: None,
            anchor_pyramid: None,
            current_pyramid: None,
            anchor_ready: false,
            current_ready: false,
        })
    }

    /// Есть ли готовая опорная пирамида для совмещения.
    pub fn has_anchor(&self) -> bool {
        self.anchor_ready && self.anchor_pyramid.is_some()
    }

    /// Переиспользуема ли текущая пирамида как новая опора без повторного построения на GPU.
    pub fn can_promote_current(&self) -> bool {
        self.current_ready && self.current_pyramid.is_some()
    }

    /// Сбрасывает логическую валидность опорной и текущей пирамид (буферы GPU остаются в пуле без переаллокации).
    pub fn clear_anchor(&mut self) {
        self.anchor_ready = false;
        self.current_ready = false;
    }

    /// Заменяет опорную пирамиду только что посчитанной текущей за O(1) без копий и без работы GPU.
    /// Вызывается ПОСЛЕ успешного сабмита основного кадра, в котором шумодав начал новую память с текущего кадра.
    pub fn promote_current_to_anchor(&mut self) -> Result<(), MotionVulkanError> {
        if !self.can_promote_current() {
            return Err(MotionVulkanError::InvalidInputLayout {
                what: "нельзя сделать текущую пирамиду опорной: текущий кадр не построен".to_owned(),
            });
        }
        std::mem::swap(&mut self.anchor_pyramid, &mut self.current_pyramid);
        self.anchor_ready = true;
        self.current_ready = false;
        Ok(())
    }

    /// Суммарная видеопамять пирамид и служебных буферов сессии, байт.
    pub fn memory_bytes(&self) -> u64 {
        let anchor_bytes = self.anchor_pyramid.as_ref().map_or(0, GpuLumaPyramid::memory_bytes);
        let current_bytes = self.current_pyramid.as_ref().map_or(0, GpuLumaPyramid::memory_bytes);
        anchor_bytes + current_bytes + self.aligner.scratch_memory_bytes()
    }

    /// Действующая конфигурация выравнивания для текущего размера кадра (если уже инициализирована).
    pub fn active_config(&self) -> Option<&ImageAlignConfig> {
        self.active_config.as_ref()
    }

    /// Строит опорную пирамиду из `source` за один сабмит (применяется на первом кадре или после сброса).
    /// Потребляет `waits` (импортированный `acquire_fence` камеры) и ждёт завершения построения.
    pub fn build_anchor(
        &mut self,
        source: &MosaicSource,
        black_level: [f32; 4],
        waits: Vec<WaitSemaphore>,
        handoff: SourceQueueHandoff,
    ) -> Result<(), MotionVulkanError> {
        let (raw_binding, source_kind, width, height, row_stride) = validate_mosaic_source(source)?;
        let config = self.resolve_config(width, height)?;
        let layout = self.ensure_pyramids(width, height, &config)?;
        let tile_count = layout.grid.tile_count();

        let Some(anchor) = self.anchor_pyramid.as_mut() else {
            return Err(MotionVulkanError::InvalidInputLayout {
                what: "внутренняя ошибка: опорная пирамида не выделена".to_owned(),
            });
        };

        let submit_res = {
            let (context, pipelines, slot) = self.aligner.ensure_slot_and_parts(0, tile_count)?;
            submit_and_wait(&mut self.submitter, waits, |cb| {
                if handoff == SourceQueueHandoff::AcquireAndReleaseCompute {
                    source.record_acquire_for(context, cb, ConsumerStage::Compute);
                }
                record_build_pyramid(
                    cb,
                    BuildPyramidRecord {
                        context,
                        pipelines,
                        frame_slot: 0,
                        layout: &layout,
                        raw_binding,
                        source_kind,
                        src_row_stride: row_stride,
                        src_offset: (0, 0),
                        black_level,
                        out_buffer: &anchor.buffer,
                        params_buffer: &mut slot.pyr_uniforms,
                        noise_hist_buffer: &slot.pyr_noise_hist,
                    },
                )?;
                if handoff == SourceQueueHandoff::AcquireAndReleaseCompute {
                    source.record_release_for(context, cb, ConsumerStage::Compute);
                }
                Ok(())
            })
        };
        let release_res = self.aligner.raw_parts().1.release_slot_after_fence(0);
        submit_res?;
        release_res?;

        let noise = {
            let (_, _, slots) = self.aligner.raw_parts();
            decode_tile_noises(&slots[0].pyr_noise_hist, tile_count)?
        };
        if let Some(anchor) = self.anchor_pyramid.as_mut() {
            anchor.tile_noise_base = noise;
        }
        self.anchor_ready = true;
        self.current_ready = false;
        self.active_config = Some(config);
        Ok(())
    }

    /// Строит текущую пирамиду из `source` и совмещает её с опорной пирамидой от гироподсказки `seed`
    /// за **один** сабмит на GPU (второй проход запускается только при скачке шума, крупной поправке или потолке по невязкам).
    pub fn align_to_anchor(
        &mut self,
        source: &MosaicSource,
        black_level: [f32; 4],
        seed: &TargetToReference,
        waits: Vec<WaitSemaphore>,
        handoff: SourceQueueHandoff,
    ) -> Result<ImageFit, MotionVulkanError> {
        let (raw_binding, source_kind, width, height, row_stride) = validate_mosaic_source(source)?;
        let config = self.resolve_config(width, height)?;
        let layout = self.ensure_pyramids(width, height, &config)?;
        if !self.has_anchor() {
            return Err(MotionVulkanError::Align(ImageFailure::PyramidSettingsMismatch));
        }

        let tile_count = layout.grid.tile_count();
        let coarsest = config.levels - 1;
        let finest = config.finest_level;
        let frame_bounds = layout.frame_bounds();

        let (Some(anchor), Some(current)) = (self.anchor_pyramid.as_mut(), self.current_pyramid.as_mut()) else {
            return Err(MotionVulkanError::Align(ImageFailure::PyramidSettingsMismatch));
        };
        if (anchor.layout.mosaic_width, anchor.layout.mosaic_height) != (width, height)
            || !anchor.layout.is_built_for(&config)
        {
            return Err(MotionVulkanError::Align(ImageFailure::PyramidSettingsMismatch));
        }

        // Фаза 1: построение текущей пирамиды + первый спуск Лукаса–Канаде в одном сабмите.
        // Начальную оценку шума цели берём от опоры, а точную гистограмму декодируем сразу после fence.
        let align_bytes = encode_align_params(&AlignDispatchParams {
            layout: &layout,
            seed,
            config: &config,
            start_level: coarsest,
            end_level: finest,
            check_texture_level: Some(finest),
            compute_residual_noise: true,
            use_capped_noise: false,
        });
        let initial_noise_bytes = encode_tile_noise_entries(&anchor.tile_noise_base, &[], &anchor.tile_noise_base, &[]);

        let submit1_res = {
            let (context, pipelines, slot) = self.aligner.ensure_slot_and_parts(0, tile_count)?;
            slot.align_uniforms.write_bytes(0, &align_bytes)?;
            slot.tile_noise.write_bytes(0, &initial_noise_bytes)?;
            submit_and_wait(&mut self.submitter, waits, |cb| {
                if handoff == SourceQueueHandoff::AcquireAndReleaseCompute {
                    source.record_acquire_for(context, cb, ConsumerStage::Compute);
                }
                record_build_pyramid(
                    cb,
                    BuildPyramidRecord {
                        context,
                        pipelines,
                        frame_slot: 0,
                        layout: &layout,
                        raw_binding,
                        source_kind,
                        src_row_stride: row_stride,
                        src_offset: (0, 0),
                        black_level,
                        out_buffer: &current.buffer,
                        params_buffer: &mut slot.pyr_uniforms,
                        noise_hist_buffer: &slot.pyr_noise_hist,
                    },
                )?;
                if handoff == SourceQueueHandoff::AcquireAndReleaseCompute {
                    source.record_release_for(context, cb, ConsumerStage::Compute);
                }
                record_compute_pass_dependency(context, cb);
                GpuImageAligner::record_lk_dispatch(
                    pipelines,
                    slot,
                    0,
                    cb,
                    &anchor.buffer,
                    &current.buffer,
                    tile_count,
                    true,
                )?;
                slot.tile_results.record_compute_write_to_host_read(cb);
                slot.residual_hist.record_compute_write_to_host_read(cb);
                Ok(())
            })
        };
        let release1_res = self.aligner.raw_parts().1.release_slot_after_fence(0);
        submit1_res?;
        release1_res?;

        let (current_noise, first_measurements) = {
            let (_, _, slots) = self.aligner.raw_parts();
            let current_noise = decode_tile_noises(&slots[0].pyr_noise_hist, tile_count)?;
            let measurements = GpuImageAligner::decode_slot_measurements(
                &slots[0],
                &anchor.tile_noise_base,
                &layout,
                &config,
                true,
                None,
                None,
            )?;
            (current_noise, measurements)
        };
        current.tile_noise_base = current_noise;
        self.current_ready = true;
        self.active_config = Some(config);

        let noise_jumped = anchor
            .tile_noise_base
            .iter()
            .zip(current.tile_noise_base.iter())
            .any(|(&a, &c)| {
                let lo = a.min(c).max(1e-6);
                let hi = a.max(c);
                (hi / lo) > NOISE_JUMP_RATIO
            });

        let first_summary = summarize_tile_measurements(layout.grid, frame_bounds, seed, &first_measurements, &config)
            .map_err(MotionVulkanError::Align);
        let caps = compute_residual_noise_caps(&first_measurements);
        let needs_refinement = match &first_summary {
            Ok(fit) => fit_needs_refinement(fit, seed) || caps.iter().any(Option::is_some) || noise_jumped,
            Err(MotionVulkanError::Align(ImageFailure::TooFewInliers { .. })) if noise_jumped => true,
            Err(_) => false,
        };
        if !needs_refinement {
            return first_summary;
        }

        // Фаза 2 (редко): уточняем от лучшей подсказки и точного шума цели (RAW уже не читается).
        let (refined_seed, use_caps): (TargetToReference, &[Option<f64>]) = match &first_summary {
            Ok(fit) => (
                fit.transform,
                if caps.iter().any(Option::is_some) { &caps } else { &[] },
            ),
            Err(_) => (*seed, &[]),
        };
        let refine_align_bytes = encode_align_params(&AlignDispatchParams {
            layout: &layout,
            seed: &refined_seed,
            config: &config,
            start_level: coarsest,
            end_level: finest,
            check_texture_level: Some(finest),
            compute_residual_noise: false,
            use_capped_noise: !use_caps.is_empty(),
        });
        let exact_noise_bytes =
            encode_tile_noise_entries(&anchor.tile_noise_base, use_caps, &current.tile_noise_base, &[]);

        let submit2_res = {
            let (_, pipelines, slot) = self.aligner.ensure_slot_and_parts(0, tile_count)?;
            slot.align_uniforms.write_bytes(0, &refine_align_bytes)?;
            slot.tile_noise.write_bytes(0, &exact_noise_bytes)?;
            submit_and_wait(&mut self.submitter, Vec::new(), |cb| {
                GpuImageAligner::record_lk_dispatch(
                    pipelines,
                    slot,
                    0,
                    cb,
                    &anchor.buffer,
                    &current.buffer,
                    tile_count,
                    false,
                )?;
                slot.tile_results.record_compute_write_to_host_read(cb);
                Ok(())
            })
        };
        let release2_res = self.aligner.raw_parts().1.release_slot_after_fence(0);
        submit2_res?;
        release2_res?;

        let second_measurements = {
            let (_, _, slots) = self.aligner.raw_parts();
            GpuImageAligner::decode_slot_measurements(
                &slots[0],
                &anchor.tile_noise_base,
                &layout,
                &config,
                false,
                (!use_caps.is_empty()).then_some(use_caps),
                None,
            )?
        };
        match summarize_tile_measurements(layout.grid, frame_bounds, &refined_seed, &second_measurements, &config) {
            Ok(second_fit) => Ok(rebase_fit_onto_seed(second_fit, &refined_seed, seed)),
            Err(err) => match first_summary {
                Ok(fit) => Ok(fit),
                Err(_) => Err(MotionVulkanError::Align(err)),
            },
        }
    }

    fn resolve_config(&self, width: u32, height: u32) -> Result<ImageAlignConfig, MotionVulkanError> {
        let cfg = match self.profile {
            LiveAlignmentProfile::ScreenPreview => screen_preview_align_config(PixelSize::new(width, height)),
            LiveAlignmentProfile::Custom(cfg) => cfg,
        };
        cfg.validate()
            .map_err(|e| MotionVulkanError::Align(ImageFailure::InvalidSettings(e)))?;
        Ok(cfg)
    }

    fn ensure_pyramids(
        &mut self,
        width: u32,
        height: u32,
        config: &ImageAlignConfig,
    ) -> Result<PyramidLayout, MotionVulkanError> {
        let layout =
            PyramidLayout::new(width, height, MosaicOrigin::BUFFER_CORNER, config).map_err(MotionVulkanError::Align)?;
        let context = self.aligner.context().clone();
        let anchor_needs_alloc = self
            .anchor_pyramid
            .as_ref()
            .is_none_or(|p| !p.layout.matches(&layout, config));
        if anchor_needs_alloc {
            self.anchor_ready = false;
            self.current_ready = false;
            self.anchor_pyramid = Some(allocate_empty_pyramid(&context, &layout)?);
            self.current_pyramid = Some(allocate_empty_pyramid(&context, &layout)?);
            return Ok(layout);
        }
        let current_needs_alloc = self
            .current_pyramid
            .as_ref()
            .is_none_or(|p| !p.layout.matches(&layout, config));
        if current_needs_alloc {
            self.current_ready = false;
            self.current_pyramid = Some(allocate_empty_pyramid(&context, &layout)?);
        }
        Ok(layout)
    }
}

fn allocate_empty_pyramid(context: &GpuContext, layout: &PyramidLayout) -> Result<GpuLumaPyramid, MotionVulkanError> {
    let buffer = DeviceBuffer::new(context, layout.buffer_bytes())?;
    let tile_count = layout.grid.tile_count();
    Ok(GpuLumaPyramid {
        layout: layout.clone(),
        buffer,
        tile_noise_base: vec![0.0; tile_count],
    })
}

fn submit_and_wait(
    submitter: &mut OneShotSubmitter,
    waits: Vec<WaitSemaphore>,
    record: impl FnOnce(vk::CommandBuffer) -> Result<(), MotionVulkanError>,
) -> Result<(), MotionVulkanError> {
    let submit = submitter.submit(waits, record);
    let _work = match submit {
        Ok(work) => work,
        Err(SubmitError::Record(err)) => return Err(err),
        Err(SubmitError::Gpu(err)) => return Err(MotionVulkanError::Gpu(err)),
        Err(SubmitError::CapacityExhausted { capacity }) => {
            return Err(MotionVulkanError::Gpu(GpuError::InvalidState {
                what: format!("исчерпана ёмкость очереди совмещения ({capacity})"),
            }));
        }
    };
    match submitter.drain(ONE_SHOT_TIMEOUT)? {
        DrainOutcome::Drained => Ok(()),
        DrainOutcome::TimedOut { still_in_flight } => Err(MotionVulkanError::Gpu(GpuError::InvalidState {
            what: format!("очередь совмещения не завершилась за 5 с (в работе {still_in_flight})"),
        })),
    }
}
