//! Исполнение общих проходов 2–3b и реализация [`MosaicStage`] (`InPlace`) поверх `f32`-плоскости.

use ash::vk;
use denoise_model::{FrameDecision, FusedSpatialMode, MemoryResetCause, NoiseThresholds};
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::device_buffer::record_compute_pass_dependency;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_vulkan::plane_meaning::PlaneMeaningBindings;
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};

use super::denoise_summary::{ReadoutOutput, StageDispatch};
use super::pipelines::{
    self, hot_apply_binding, hot_detect_binding, output_binding, plane_hot_binding, spatial_binding, update_binding,
};
use super::resources::HOT_PATCH_HEADER_BYTES;
use super::{FusedDenoiser, FusedOutcome, fused_outcome_of, write};
use crate::frame::TemporalRefusal;

pub(super) struct Pass2Dispatch {
    active_cells: (u32, u32),
    is_restart: bool,
    target: usize,
    latest_before: Option<usize>,
    frame_binding: DescriptorResource,
}

impl FusedDenoiser {
    /// Переводит буферы Прохода 1a в режим чтения и при active `HotPixels` запускает общие Проходы 1b/1c.
    #[expect(
        clippy::too_many_arguments,
        reason = "единое завершение Прохода 1 и редких HotPixels для плоскостного и RAW-путей"
    )]
    pub(super) fn record_pass1_hot_pixels(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        active_cells: (u32, u32),
        is_restart: bool,
        hot_active: bool,
        target: usize,
        frame_binding: DescriptorResource,
        meaning: PlaneMeaningBindings,
    ) -> Result<(), QualityError> {
        self.resources
            .current_flags
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.resources.current_flags_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        self.resources
            .current_dn
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.resources.current_dn_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        if is_restart {
            let p = &mut self.resources.pairs[target];
            p.values_dn
                .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
            p.values_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
            if !hot_active {
                p.counts
                    .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
                p.counts_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
            }
        } else {
            let p = &mut self.resources.pairs[target];
            p.values_prev_use = StorageImagePreviousUse::ComputeWrite;
            p.counts_prev_use = StorageImagePreviousUse::ComputeWrite;
        }

        if !hot_active {
            return Ok(());
        }

        let hot_detect_groups = self.pipelines.pass1_plane_groups(active_cells);
        self.resources
            .hot_patch_buffer
            .record_clear_for_compute(command_buffer, HOT_PATCH_HEADER_BYTES)?;

        let dn_in_binding = if is_restart {
            self.resources.pairs[target].values_dn.read_only_binding()
        } else {
            self.resources.current_dn.read_only_binding()
        };
        let detect_writes = [
            write(hot_detect_binding::DN_IN, dn_in_binding),
            write(
                hot_detect_binding::FLAGS_IN,
                self.resources.current_flags.sampled_binding(),
            ),
            write(
                hot_detect_binding::STATIC_MASK,
                self.resources.defect_mask_buffer.read_only_binding(),
            ),
            write(
                hot_detect_binding::PATCH_LIST,
                self.resources.hot_patch_buffer.read_write_binding(),
            ),
            write(hot_detect_binding::FRAME, frame_binding),
            write(hot_detect_binding::MEANING, meaning.parameters()),
            write(hot_detect_binding::LENS_SHADING, meaning.lens_shading_map()),
        ];
        // Обычный пайплайн или близнец со сводкой `denoise_hot` (решает кадр).
        self.dispatch_hot_detect(&StageDispatch {
            command_buffer,
            frame_slot: slot,
            active_cells,
            writes: &detect_writes,
            groups: hot_detect_groups,
        })?;

        record_compute_pass_dependency(&self.context, command_buffer);

        self.resources
            .current_flags
            .record_prepare_for_compute_write(command_buffer, self.resources.current_flags_prev_use);
        let target_dn_out_binding = if is_restart {
            let p = &mut self.resources.pairs[target];
            p.values_dn
                .record_prepare_for_compute_write(command_buffer, p.values_prev_use);
            p.values_dn.storage_binding()
        } else {
            self.resources
                .current_dn
                .record_prepare_for_compute_write(command_buffer, self.resources.current_dn_prev_use);
            self.resources.current_dn.storage_binding()
        };
        let apply_writes = [
            write(
                hot_apply_binding::PATCH_LIST,
                self.resources.hot_patch_buffer.read_only_binding(),
            ),
            write(hot_apply_binding::TARGET_DN_OUT, target_dn_out_binding),
            write(
                hot_apply_binding::CURRENT_FLAGS_OUT,
                self.resources.current_flags.storage_binding(),
            ),
            write(
                hot_apply_binding::COUNT_OUT,
                self.resources.pairs[target].counts.storage_binding(),
            ),
            write(hot_apply_binding::FRAME, frame_binding),
        ];
        self.pipelines.hot_apply.bind(slot, &apply_writes)?;
        self.pipelines
            .hot_apply
            .record_dispatch(command_buffer, slot, &[], pipelines::HOT_APPLY_GROUPS)?;

        self.resources
            .current_flags
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.resources.current_flags_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        if is_restart {
            let p = &mut self.resources.pairs[target];
            p.values_dn
                .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
            p.counts
                .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
            p.values_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
            p.counts_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        } else {
            self.resources
                .current_dn
                .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
            self.resources.current_dn_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        }
        Ok(())
    }
    /// Параметры запуска Прохода 2 (`anchor_update`).
    pub(super) fn pass2_args(
        active_cells: (u32, u32),
        is_restart: bool,
        target: usize,
        latest_before: Option<usize>,
        frame_binding: DescriptorResource,
    ) -> Pass2Dispatch {
        Pass2Dispatch {
            active_cells,
            is_restart,
            target,
            latest_before,
            frame_binding,
        }
    }

    /// Записывает Проход 2 (`anchor_update` только на кадрах `Fold`).
    pub(super) fn record_pass2(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        dispatch: Pass2Dispatch,
    ) -> Result<(), QualityError> {
        let Pass2Dispatch {
            active_cells,
            is_restart,
            target,
            latest_before,
            frame_binding,
        } = dispatch;
        let update_groups = self.pipelines.update_groups(active_cells);
        let sampler = self.temporal_params.sampler;

        record_compute_pass_dependency(&self.context, command_buffer);

        if !is_restart {
            let prev = latest_before.ok_or_else(|| QualityError::InvalidInput {
                what: "слитый шумодав: решение Fold, а предыдущей памяти нет".to_owned(),
            })?;
            let read_pair = &self.resources.pairs[prev];
            let write_pair = &self.resources.pairs[target];
            write_pair
                .values_dn
                .record_prepare_for_compute_write(command_buffer, write_pair.values_prev_use);
            write_pair
                .counts
                .record_prepare_for_compute_write(command_buffer, write_pair.counts_prev_use);

            let update_writes = [
                write(update_binding::MEMORY_IN, read_pair.values_dn.read_only_binding()),
                write(update_binding::COUNT_IN, read_pair.counts.sampled_binding()),
                write(
                    update_binding::CURRENT_DN,
                    self.resources.current_dn.read_only_binding(),
                ),
                write(
                    update_binding::CURRENT_FLAGS,
                    self.resources.current_flags.nearest_sampler_binding(),
                ),
                write(update_binding::MEMORY_OUT, write_pair.values_dn.storage_binding()),
                write(update_binding::COUNT_OUT, write_pair.counts.storage_binding()),
                write(update_binding::FRAME, frame_binding),
            ];
            // Обычный пайплайн или близнец со сводкой `denoise_temporal` (решает кадр).
            self.dispatch_anchor_update(
                &StageDispatch {
                    command_buffer,
                    frame_slot: slot,
                    active_cells,
                    writes: &update_writes,
                    groups: update_groups,
                },
                sampler,
            )?;

            let written_mut = &mut self.resources.pairs[target];
            written_mut
                .values_dn
                .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
            written_mut
                .counts
                .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
            written_mut.values_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
            written_mut.counts_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        }
        Ok(())
    }

    /// Записывает Проход 3a: обратный перенос `Anchored CR5` (`32×2`, 0 Б SLM).
    /// При `spatial_mode == Off` пишет прямо в `target_out_binding`, иначе — в `pairs[1 - target].values_dn`.
    #[expect(
        clippy::too_many_arguments,
        reason = "разделение 3a/3b с точной передачей слотов и раскладок"
    )]
    pub(super) fn record_pass3a(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        active_cells: (u32, u32),
        is_restart: bool,
        target: usize,
        frame_binding: DescriptorResource,
        meaning_bindings: PlaneMeaningBindings,
        spatial_mode: FusedSpatialMode,
        target_out_binding: DescriptorResource,
        output_to_cell_image: bool,
    ) -> Result<(), QualityError> {
        let out_groups = self.pipelines.temporal_out_groups(active_cells);
        let sampler = self.temporal_params.sampler;
        let uses_spatial = spatial_mode != FusedSpatialMode::Off;
        let scratch = 1 - target;

        self.resources
            .frame_counts
            .record_prepare_for_compute_write(command_buffer, self.resources.frame_counts_prev_use);

        let temporal_target_binding = if uses_spatial {
            // При Spatial != Off свободная половина ping-pong служит буфером 3a→3b без лишней VRAM;
            // её `counts` не трогаются и остаются валидными для следующего шага.
            let scratch_pair = &self.resources.pairs[scratch];
            scratch_pair
                .values_dn
                .record_prepare_for_compute_write(command_buffer, scratch_pair.values_prev_use);
            scratch_pair.values_dn.storage_binding()
        } else {
            if output_to_cell_image && let Some(cell_img) = self.resources.cell_output.as_ref() {
                cell_img.record_prepare_for_compute_write(command_buffer, self.resources.cell_output_prev_use);
            }
            target_out_binding
        };

        let written = &self.resources.pairs[target];
        let current_dn_binding = if is_restart {
            written.values_dn.read_only_binding()
        } else {
            self.resources.current_dn.read_only_binding()
        };
        let out_writes = [
            write(output_binding::TARGET_OUT, temporal_target_binding),
            write(output_binding::MEMORY_IN, written.values_dn.read_only_binding()),
            write(output_binding::COUNT_IN, written.counts.sampled_binding()),
            write(output_binding::CURRENT_DN, current_dn_binding),
            write(
                output_binding::CURRENT_FLAGS,
                self.resources.current_flags.sampled_binding(),
            ),
            write(output_binding::FRAME, frame_binding),
            write(output_binding::MEANING, meaning_bindings.parameters()),
            write(output_binding::LENS_SHADING, meaning_bindings.lens_shading_map()),
            write(
                output_binding::FRAME_COUNT_OUT,
                self.resources.frame_counts.storage_binding(),
            ),
        ];

        // Обычный пайплайн или близнец со сводкой `denoise_readout` (решает кадр; близнец — только у ячейкового выхода).
        let readout_output = if uses_spatial || output_to_cell_image {
            ReadoutOutput::CellImage
        } else {
            ReadoutOutput::Plane
        };
        self.dispatch_temporal_readout(
            &StageDispatch {
                command_buffer,
                frame_slot: slot,
                active_cells,
                writes: &out_writes,
                groups: out_groups,
            },
            readout_output,
            sampler,
        )?;

        self.resources
            .frame_counts
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.resources.frame_counts_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);

        if uses_spatial {
            let scratch_mut = &mut self.resources.pairs[scratch];
            scratch_mut
                .values_dn
                .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
            scratch_mut.values_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        } else if output_to_cell_image && let Some(cell_img) = self.resources.cell_output.as_ref() {
            cell_img.record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
            self.resources.cell_output_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        }
        Ok(())
    }

    /// Записывает Проход 3b: чистый 5×5 `Bilateral`/`ChromaOnlyHalfRes` (`16×16`, fp16 SLM) и обновляет состояние.
    #[expect(
        clippy::too_many_arguments,
        reason = "финализация Прохода 3b для обоих путей (плоскость и RAW)"
    )]
    pub(super) fn record_pass3b(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        active_cells: (u32, u32),
        is_restart: bool,
        step: Option<denoise_model::anchored::AnchorStep>,
        target: usize,
        frame_binding: DescriptorResource,
        meaning_bindings: PlaneMeaningBindings,
        spatial_mode: FusedSpatialMode,
        target_out_binding: DescriptorResource,
        output_to_cell_image: bool,
    ) -> Result<(), QualityError> {
        if spatial_mode != FusedSpatialMode::Off {
            let spatial_groups = self.pipelines.spatial_groups(active_cells);
            let scratch = 1 - target;

            if output_to_cell_image && let Some(cell_img) = self.resources.cell_output.as_ref() {
                cell_img.record_prepare_for_compute_write(command_buffer, self.resources.cell_output_prev_use);
            }

            let spatial_writes = [
                write(spatial_binding::TARGET_OUT, target_out_binding),
                write(
                    spatial_binding::TEMPORAL_DN_IN,
                    self.resources.pairs[scratch].values_dn.read_only_binding(),
                ),
                write(
                    spatial_binding::FRAME_COUNT_IN,
                    self.resources.frame_counts.sampled_binding(),
                ),
                write(
                    spatial_binding::CURRENT_FLAGS_IN,
                    self.resources.current_flags.sampled_binding(),
                ),
                write(spatial_binding::FRAME, frame_binding),
                write(spatial_binding::MEANING, meaning_bindings.parameters()),
                write(spatial_binding::LENS_SHADING, meaning_bindings.lens_shading_map()),
            ];

            // Обычный пайплайн или близнец со сводкой `denoise_spatial` (решает кадр; близнец — только у ячейкового выхода).
            let spatial_output = if output_to_cell_image {
                ReadoutOutput::CellImage
            } else {
                ReadoutOutput::Plane
            };
            self.dispatch_spatial(
                &StageDispatch {
                    command_buffer,
                    frame_slot: slot,
                    active_cells,
                    writes: &spatial_writes,
                    groups: spatial_groups,
                },
                spatial_output,
                spatial_mode,
            )?;

            if output_to_cell_image && let Some(cell_img) = self.resources.cell_output.as_ref() {
                cell_img.record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
                self.resources.cell_output_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
            }
        }

        self.latest = Some(target);
        self.last_was_restart = is_restart;
        self.last_step = step;
        Ok(())
    }

    /// Проверка мозаичного кадра до записи команд (для `MosaicStage::check` и `record`).
    pub fn refusal_for(&self, frame: &MosaicStageFrame<'_>) -> Result<(), TemporalRefusal> {
        if frame.planes.access() != MosaicStageAccess::InPlace {
            return Err(TemporalRefusal::WrongPlaneLayout);
        }
        if frame.extent != self.extent {
            return Err(TemporalRefusal::ExtentMismatch {
                expected: (self.extent.width, self.extent.height),
                actual: (frame.extent.width, frame.extent.height),
            });
        }
        let needed_bytes = u64::from(self.extent.width) * u64::from(self.extent.height) * 4;
        for plane in [frame.planes.input(), frame.planes.output()] {
            if plane.size_bytes() < needed_bytes {
                return Err(TemporalRefusal::PlaneTooSmall {
                    needed_bytes,
                    actual_bytes: plane.size_bytes(),
                });
            }
        }
        let slots = self.fused_uniforms.len();
        if frame.frame_slot >= slots {
            return Err(TemporalRefusal::FrameSlotOutOfRange {
                slot: frame.frame_slot,
                slots,
            });
        }
        match &self.pending {
            None => Err(TemporalRefusal::FactsMissing),
            Some(facts) if facts.sequence.0 != frame.sequence => Err(TemporalRefusal::FactsForAnotherFrame {
                prepared: facts.sequence.0,
                frame: frame.sequence,
            }),
            Some(_) => Ok(()),
        }
    }

    fn execute_plane_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        facts: &crate::frame::TemporalFrameFacts,
        decision: &FrameDecision,
    ) -> Result<(), QualityError> {
        let is_restart = matches!(decision, FrameDecision::Restart(_));
        let hot_active = self.hot_enabled && !matches!(facts.noise, NoiseThresholds::Unavailable(_));
        let target = self.latest.map_or(0, |l| 1 - l);
        let latest_before = self.latest;
        let slot = frame.frame_slot;
        let (step, frame_binding) = self.resolve_step_and_uniforms(
            slot,
            self.extent,
            [0, 0],
            &facts.noise,
            self.resources.static_map_active,
            facts,
            decision,
        )?;
        let spatial_mode = self.effective_spatial_mode(&facts.noise);
        let meaning = frame.meaning.bindings();
        let cells = self.resources.cells();
        let pass1_groups = self.pipelines.pass1_plane_groups(cells);

        // Все выходные storage-дескрипторы Прохода 1a переводим в GENERAL, чтобы VVL не видел UNDEFINED на любом пути.
        self.resources
            .current_flags
            .record_prepare_for_compute_write(command_buffer, self.resources.current_flags_prev_use);
        self.resources
            .current_dn
            .record_prepare_for_compute_write(command_buffer, self.resources.current_dn_prev_use);
        let pair = &self.resources.pairs[target];
        pair.values_dn
            .record_prepare_for_compute_write(command_buffer, pair.values_prev_use);
        pair.counts
            .record_prepare_for_compute_write(command_buffer, pair.counts_prev_use);

        let writes = [
            write(plane_hot_binding::PLANE_IN, frame.planes.input().read_only_binding()),
            write(
                plane_hot_binding::CURRENT_DN_OUT,
                self.resources.current_dn.storage_binding(),
            ),
            write(
                plane_hot_binding::CURRENT_FLAGS_OUT,
                self.resources.current_flags.storage_binding(),
            ),
            write(plane_hot_binding::MEMORY_OUT, pair.values_dn.storage_binding()),
            write(plane_hot_binding::COUNT_OUT, pair.counts.storage_binding()),
            write(plane_hot_binding::FRAME, frame_binding),
            write(plane_hot_binding::MEANING, meaning.parameters()),
            write(plane_hot_binding::LENS_SHADING, meaning.lens_shading_map()),
        ];
        let plane_hot_pack = self.pipelines.plane_hot_pack_mut()?;
        plane_hot_pack.bind(slot, &writes)?;
        plane_hot_pack.record_dispatch(command_buffer, slot, &[], pass1_groups)?;

        self.record_pass1_hot_pixels(
            command_buffer,
            slot,
            cells,
            is_restart,
            hot_active,
            target,
            frame_binding,
            meaning,
        )?;

        let plane_out_binding = frame.planes.output().read_write_binding();
        self.record_pass2(
            command_buffer,
            slot,
            Self::pass2_args(cells, is_restart, target, latest_before, frame_binding),
        )?;
        self.record_pass3a(
            command_buffer,
            slot,
            cells,
            is_restart,
            target,
            frame_binding,
            meaning,
            spatial_mode,
            plane_out_binding,
            false,
        )?;
        self.record_pass3b(
            command_buffer,
            slot,
            cells,
            is_restart,
            step,
            target,
            frame_binding,
            meaning,
            spatial_mode,
            plane_out_binding,
            false,
        )
    }
}

impl MosaicStage for FusedDenoiser {
    fn access(&self) -> MosaicStageAccess {
        MosaicStageAccess::InPlace
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.refusal_for(frame)
            .map_err(|r| QualityError::InvalidInput { what: r.to_string() })?;
        let cells = self.resources.cells();
        self.pipelines
            .plane_hot_pack()?
            .check_dispatch_shape(0, self.pipelines.pass1_plane_groups(cells))?;
        if self.hot_enabled {
            self.pipelines
                .hot_detect
                .check_dispatch_shape(0, self.pipelines.pass1_plane_groups(cells))?;
            self.pipelines
                .hot_apply
                .check_dispatch_shape(0, pipelines::HOT_APPLY_GROUPS)?;
        }
        self.pipelines
            .update_pipeline(self.temporal_params.sampler)?
            .check_dispatch_shape(0, self.pipelines.update_groups(cells))?;
        let mode = self
            .pending
            .as_ref()
            .map_or(self.spatial_mode, |f| self.effective_spatial_mode(&f.noise));
        let uses_spatial = mode != FusedSpatialMode::Off;
        self.pipelines
            .temporal_out_pipeline(uses_spatial, self.temporal_params.sampler)?
            .check_dispatch_shape(0, self.pipelines.temporal_out_groups(cells))?;
        if let Some(sp) = self.pipelines.spatial_plane.as_ref().and_then(|s| s.select(mode)) {
            sp.check_dispatch_shape(0, self.pipelines.spatial_groups(cells))?;
        }
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        if let Err(refusal) = self.refusal_for(frame) {
            self.pending = None;
            self.outcome = FusedOutcome::Refused(refusal.clone());
            return Err(QualityError::InvalidInput {
                what: refusal.to_string(),
            });
        }
        let Some(facts) = self.pending.take() else {
            self.outcome = FusedOutcome::Refused(TemporalRefusal::FactsMissing);
            return Err(QualityError::InvalidInput {
                what: TemporalRefusal::FactsMissing.to_string(),
            });
        };

        let rollback = self.take_rollback(None);
        if !self.temporal_enabled {
            self.ledger.request_reset(MemoryResetCause::ModeChanged);
        }
        let decision = self
            .ledger
            .decide(&facts.as_ledger_facts(), self.temporal_params.alignment_tolerance);

        let result = self.execute_plane_frame(command_buffer, frame, &facts, &decision);
        match result {
            Ok(()) => {
                self.outcome = fused_outcome_of(&decision, self.hot_enabled, self.effective_spatial_mode(&facts.noise));
                self.last_rollback = Some(rollback);
                Ok(())
            }
            Err(error) => {
                self.last_rollback = None;
                self.ledger.request_reset(MemoryResetCause::ProcessingFailed);
                self.clear_state_on_failure();
                Err(error)
            }
        }
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.pipelines.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}
