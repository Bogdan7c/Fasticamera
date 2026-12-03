//! Исполнитель опорной памяти на GPU (`MemoryForm::Anchored`, сессия 05c):
//! * [`AnchoredResources`] — полуразрешённые `RGBA16F` + `R8_UINT` картинки (память ping-pong + упаковка);
//! * [`AnchoredPipelines`] — `pack`, `restart`, `update` (16×16 shared 3×3), `output` (TMU `CR5`);
//! * [`AnchoredBackend`] — связывает трекер окна якоря (`AnchorFrameTracker`), uniform-блоки слотов и
//!   запись команд кадра с явными переходами раскладок.

pub(crate) mod pipelines;
mod resources;
pub(crate) mod uniforms;

use ash::vk;
use camera_contract::geometry::PixelSize;
use denoise_model::anchored::{AlignmentReference, AnchorFrameTracker, AnchorStep};
use denoise_model::{BayerLayout, FrameDecision, PlaneGeometry, PlaneOrigin, TemporalParams, TemporalVariant};
use gpu_vulkan::byte_image::ByteStorageImage;
use gpu_vulkan::compute::{BindingWrite, DescriptorResource};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_vulkan::quality::{MosaicStageFrame, QualityError};

use self::pipelines::{AnchoredPipelines, output_binding, pack_binding, update_binding};
use self::resources::AnchoredResources;
use self::uniforms::{ANCHORED_FRAME_UNIFORM_BYTES, AnchoredUniformSource, anchored_frame_uniform_bytes};
use crate::ablation::TemporalAblation;
use crate::denoiser::{TemporalCreateError, TemporalMemoryBytes};

pub use self::resources::AnchoredHistoryView;

/// Снимок состояния опорного исполнителя до записи кадра (для отката при отмене сабмита, бэклог № 27).
pub(crate) struct AnchoredRollbackSnapshot {
    tracker: AnchorFrameTracker,
    latest: Option<usize>,
    last_was_restart: bool,
    last_step: Option<AnchorStep>,
    pair_prev_uses: [StorageImagePreviousUse; 2],
    current_prev_use: StorageImagePreviousUse,
    frame_counts_prev_use: StorageImagePreviousUse,
}

/// GPU-исполнитель опорной памяти (`MemoryForm::Anchored`).
pub(crate) struct AnchoredBackend {
    resources: AnchoredResources,
    pipelines: AnchoredPipelines,
    frame_uniforms: Vec<HostBuffer>,
    tracker: AnchorFrameTracker,
    latest: Option<usize>,
    last_was_restart: bool,
    last_step: Option<AnchorStep>,
    ablation: TemporalAblation,
}

impl AnchoredBackend {
    pub(crate) fn new(
        context: &GpuContext,
        extent: vk::Extent2D,
        frame_slots: usize,
        ablation: TemporalAblation,
    ) -> Result<Self, TemporalCreateError> {
        let resources = AnchoredResources::new(context, extent)?;
        let pipelines = AnchoredPipelines::new(context, frame_slots, ablation)?;
        let frame_uniforms = (0..frame_slots)
            .map(|_| {
                HostBuffer::new(
                    context,
                    ANCHORED_FRAME_UNIFORM_BYTES,
                    HostBufferUsage::UniformParameters,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            resources,
            pipelines,
            frame_uniforms,
            tracker: AnchorFrameTracker::new(),
            latest: None,
            last_was_restart: false,
            last_step: None,
            ablation,
        })
    }

    pub(crate) fn frame_slot_count(&self) -> usize {
        self.frame_uniforms.len()
    }

    pub(crate) fn memory_bytes(&self) -> TemporalMemoryBytes {
        TemporalMemoryBytes {
            history_planes: self.resources.image_bytes(),
            frame_uniforms: self.frame_uniforms.iter().map(HostBuffer::size_bytes).sum(),
        }
    }

    pub(crate) fn latest_history(&self) -> Option<AnchoredHistoryView<'_>> {
        self.latest.map(|index| {
            let pair = &self.resources.pairs[index];
            AnchoredHistoryView {
                values_dn: &pair.values_dn,
                counts: &pair.counts,
                plane_extent: self.resources.plane_extent,
                cell_extent: self.resources.cell_extent,
                current_use: pair.prev_use,
                origin_cells: self.tracker.origin_cells(),
                last_step: self.last_step,
            }
        })
    }

    /// Однобайтовая карта накопления В КООРДИНАТАХ ТЕКУЩЕГО КАДРА (для пространственного слоя 06
    /// и вида «Сложилось кадров»): на кадре рестарта — из новой пары памяти (совпадает с кадром),
    /// на кадре сложения — из `frame_counts`, записанной проходом `output`.
    pub(crate) fn latest_frame_counts(&self) -> Option<&ByteStorageImage> {
        let latest = self.latest?;
        if self.last_was_restart {
            Some(&self.resources.pairs[latest].counts)
        } else if self.ablation == TemporalAblation::AnchorUpdateOnly {
            None
        } else {
            Some(&self.resources.frame_counts)
        }
    }

    pub(crate) fn needs_reanchor(&self) -> bool {
        self.last_step.is_some_and(|step| step.needs_reanchor())
    }

    pub(crate) fn clear_latest_on_failure(&mut self) {
        self.latest = None;
        self.last_was_restart = false;
        self.last_step = None;
        self.tracker.reset();
    }

    /// Снимает копию внутреннего состояния перед записью команд кадра (для отката при отмене сабмита).
    pub(crate) fn snapshot(&self) -> AnchoredRollbackSnapshot {
        AnchoredRollbackSnapshot {
            tracker: self.tracker.snapshot(),
            latest: self.latest,
            last_was_restart: self.last_was_restart,
            last_step: self.last_step,
            pair_prev_uses: [self.resources.pairs[0].prev_use, self.resources.pairs[1].prev_use],
            current_prev_use: self.resources.current_prev_use,
            frame_counts_prev_use: self.resources.frame_counts_prev_use,
        }
    }

    /// Восстанавливает состояние и отслеженные раскладки картинок, если записанный командный буфер не отправили на GPU.
    pub(crate) fn restore(&mut self, snap: AnchoredRollbackSnapshot) {
        self.tracker.restore(snap.tracker);
        self.latest = snap.latest;
        self.last_was_restart = snap.last_was_restart;
        self.last_step = snap.last_step;
        self.resources.pairs[0].prev_use = snap.pair_prev_uses[0];
        self.resources.pairs[1].prev_use = snap.pair_prev_uses[1];
        self.resources.current_prev_use = snap.current_prev_use;
        self.resources.frame_counts_prev_use = snap.frame_counts_prev_use;
    }

    pub(crate) fn check_dispatch_shapes(&self, params: &TemporalParams) -> Result<(), QualityError> {
        let cells = self.resources.cells();
        let wide_groups = self.pipelines.wide_groups(cells);
        let update_groups = self.pipelines.update_groups(cells);
        self.pipelines.restart.check_dispatch_shape(0, wide_groups)?;
        self.pipelines.pack.check_dispatch_shape(0, wide_groups)?;
        self.pipelines
            .update_pipeline(params.sampler)
            .check_dispatch_shape(0, update_groups)?;
        self.pipelines
            .output_pipeline(params.sampler)
            .check_dispatch_shape(0, wide_groups)?;
        Ok(())
    }

    pub(crate) fn record_decision(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        decision: &FrameDecision,
        reference: AlignmentReference,
        variant: &TemporalVariant,
        params: &TemporalParams,
    ) -> Result<(), QualityError> {
        let TemporalVariant::NoiseModelCheck(knobs) = variant else {
            return Err(QualityError::InvalidInput {
                what: "опорная память поддерживает только вариант «проверка по модели шума»".to_owned(),
            });
        };
        let target = self.latest.map_or(0, |latest| 1 - latest);
        let slot = frame.frame_slot;
        let extent = self.resources.plane_extent;
        let cells = self.resources.cells();
        let wide_groups = self.pipelines.wide_groups(cells);
        let meaning = frame.meaning.bindings();

        match decision {
            FrameDecision::Restart(_) => {
                self.tracker.reset();
                let bytes = anchored_frame_uniform_bytes(AnchoredUniformSource::Restart, extent, knobs, params);
                self.frame_uniforms[slot].write_bytes(0, &bytes)?;
                let frame_binding = self.frame_uniforms[slot].binding();

                let written = &mut self.resources.pairs[target];
                written
                    .values_dn
                    .record_prepare_for_compute_write(command_buffer, written.prev_use);
                written
                    .counts
                    .record_prepare_for_compute_write(command_buffer, written.prev_use);

                let writes = [
                    write(pack_binding::PLANE_IN, frame.planes.input().read_only_binding()),
                    write(pack_binding::IMAGE_OUT, written.values_dn.storage_binding()),
                    write(pack_binding::BYTE_OUT, written.counts.storage_binding()),
                    write(pack_binding::FRAME, frame_binding),
                    write(pack_binding::MEANING, meaning.parameters()),
                    write(pack_binding::LENS_SHADING, meaning.lens_shading_map()),
                ];
                self.pipelines.restart.bind(slot, &writes)?;
                self.pipelines
                    .restart
                    .record_dispatch(command_buffer, slot, &[], wide_groups)?;

                written
                    .values_dn
                    .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
                written
                    .counts
                    .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
                written.prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);

                // Опыт `AnchorUpdateOnly`: готовим `current_dn`/`current_flags` один раз на рестарте,
                // чтобы на кадрах `Fold` крутить только `anchor_update` (замер цены склеенного пути 07/08).
                if self.ablation == TemporalAblation::AnchorUpdateOnly {
                    self.record_pack(command_buffer, frame, slot, frame_binding, wide_groups)?;
                }

                self.latest = Some(target);
                self.last_was_restart = true;
                self.last_step = None;
                Ok(())
            }
            FrameDecision::Fold(plan) => {
                let latest = self.latest.ok_or_else(|| QualityError::InvalidInput {
                    what: "опорная память: решение «сложить», а памяти на GPU нет".to_owned(),
                })?;
                let geometry = PlaneGeometry::new(
                    PixelSize::new(extent.width, extent.height),
                    PlaneOrigin { left: 0, top: 0 },
                    BayerLayout::Bggr,
                )
                .map_err(|err| QualityError::InvalidInput {
                    what: format!("опорная память: геометрия: {err}"),
                })?;
                let step = self
                    .tracker
                    .advance(&geometry, plan.alignment, reference)
                    .map_err(|err| QualityError::InvalidInput {
                        what: format!("опорная память: шаг якоря: {err}"),
                    })?;

                let bytes = anchored_frame_uniform_bytes(
                    AnchoredUniformSource::Fold { plan, step: &step },
                    extent,
                    knobs,
                    params,
                );
                self.frame_uniforms[slot].write_bytes(0, &bytes)?;
                let frame_binding = self.frame_uniforms[slot].binding();

                let update_only = self.ablation == TemporalAblation::AnchorUpdateOnly;
                if !update_only {
                    self.record_pack(command_buffer, frame, slot, frame_binding, wide_groups)?;
                }

                // Проход 2: update (`read` + `current` → `written`).
                let (read_values_binding, read_counts_binding, written_values_binding, written_counts_binding) = {
                    let read_pair = &self.resources.pairs[latest];
                    let written_pair = &self.resources.pairs[target];
                    written_pair
                        .values_dn
                        .record_prepare_for_compute_write(command_buffer, written_pair.prev_use);
                    written_pair
                        .counts
                        .record_prepare_for_compute_write(command_buffer, written_pair.prev_use);
                    (
                        read_pair.values_dn.read_only_binding(),
                        read_pair.counts.sampled_binding(),
                        written_pair.values_dn.storage_binding(),
                        written_pair.counts.storage_binding(),
                    )
                };
                let update_writes = [
                    write(update_binding::MEMORY_IN, read_values_binding),
                    write(update_binding::COUNT_IN, read_counts_binding),
                    write(
                        update_binding::CURRENT_DN,
                        self.resources.current_dn.read_only_binding(),
                    ),
                    write(
                        update_binding::CURRENT_FLAGS,
                        self.resources.current_flags.sampled_binding(),
                    ),
                    write(update_binding::MEMORY_OUT, written_values_binding),
                    write(update_binding::COUNT_OUT, written_counts_binding),
                    write(update_binding::FRAME, frame_binding),
                ];
                let update_groups = self.pipelines.update_groups(cells);
                let update_pipeline = self.pipelines.update_pipeline_mut(params.sampler);
                update_pipeline.bind(slot, &update_writes)?;
                update_pipeline.record_dispatch(command_buffer, slot, &[], update_groups)?;

                let written = &mut self.resources.pairs[target];
                written
                    .values_dn
                    .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
                written
                    .counts
                    .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
                written.prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);

                // Проход 3: output (`written` + `current_flags` → `plane_out` InPlace + `frame_counts`).
                if !update_only {
                    self.resources
                        .frame_counts
                        .record_prepare_for_compute_write(command_buffer, self.resources.frame_counts_prev_use);
                    let output_writes = [
                        write(output_binding::PLANE_OUT, frame.planes.output().read_write_binding()),
                        write(output_binding::MEMORY_IN, written.values_dn.read_only_binding()),
                        write(output_binding::COUNT_IN, written.counts.sampled_binding()),
                        write(
                            output_binding::CURRENT_FLAGS,
                            self.resources.current_flags.sampled_binding(),
                        ),
                        write(output_binding::FRAME, frame_binding),
                        write(output_binding::MEANING, meaning.parameters()),
                        write(output_binding::LENS_SHADING, meaning.lens_shading_map()),
                        write(
                            output_binding::FRAME_COUNT_OUT,
                            self.resources.frame_counts.storage_binding(),
                        ),
                    ];
                    let output_pipeline = self.pipelines.output_pipeline_mut(params.sampler);
                    output_pipeline.bind(slot, &output_writes)?;
                    output_pipeline.record_dispatch(command_buffer, slot, &[], wide_groups)?;
                    self.resources
                        .frame_counts
                        .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
                    self.resources.frame_counts_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
                }

                self.latest = Some(target);
                self.last_was_restart = false;
                self.last_step = Some(step);
                Ok(())
            }
        }
    }

    fn record_pack(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        slot: usize,
        frame_binding: DescriptorResource,
        wide_groups: gpu_vulkan::compute::WorkgroupCount,
    ) -> Result<(), QualityError> {
        let meaning = frame.meaning.bindings();
        self.resources
            .current_dn
            .record_prepare_for_compute_write(command_buffer, self.resources.current_prev_use);
        self.resources
            .current_flags
            .record_prepare_for_compute_write(command_buffer, self.resources.current_prev_use);

        let pack_writes = [
            write(pack_binding::PLANE_IN, frame.planes.input().read_only_binding()),
            write(pack_binding::IMAGE_OUT, self.resources.current_dn.storage_binding()),
            write(pack_binding::BYTE_OUT, self.resources.current_flags.storage_binding()),
            write(pack_binding::FRAME, frame_binding),
            write(pack_binding::MEANING, meaning.parameters()),
            write(pack_binding::LENS_SHADING, meaning.lens_shading_map()),
        ];
        self.pipelines.pack.bind(slot, &pack_writes)?;
        self.pipelines
            .pack
            .record_dispatch(command_buffer, slot, &[], wide_groups)?;

        self.resources
            .current_dn
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.resources
            .current_flags
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.resources.current_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        Ok(())
    }

    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), QualityError> {
        self.pipelines.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}

fn write(binding: u32, resource: DescriptorResource) -> BindingWrite {
    BindingWrite { binding, resource }
}
