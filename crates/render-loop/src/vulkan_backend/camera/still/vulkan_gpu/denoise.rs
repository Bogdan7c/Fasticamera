//! GPU-путь шумодава снимка (`StillDenoiseGpu`): разбег по кольцу и очистка финального кадра
//! на отдельном `FusedDenoiser` + общем кольце гироскопа с видоискателем (сессия 10 `denoise`, DN8/DN9).

use std::sync::Arc;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use camera_motion::{NoMotionReason, StreamEpoch, StreamKey};
use denoise_model::{
    AlignmentReference, FrameAlignment, FusedSpatialMode, HistorySampler, MemoryResetCause, NoiseThresholds,
};
use denoise_vulkan::{
    CleanedRaw16Exporter, FusedDenoiser, FusedDenoiserConfig, FusedOutcome, FusedPipelineProfile, FusedRawConfig,
    FusedRawFrame, FusedSpatialStage, PendingCleanedRaw16, TemporalFrameFacts,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_readback::{HostReadbackBuffer, SealedHostBytes};
use gpu_vulkan::one_shot_queue::{CompletedWork, OneShotSubmitter, SubmitError, SubmittedWork, WorkStatus};
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use gpu_vulkan::sync::{GpuReleaseFence, import_wait_fence};
use isp_model::cfa::BayerPattern;
use isp_model::demosaic::DemosaicMethod;
use isp_model::statistics::AwbStatisticsSettings;
use isp_vulkan::lens_shading_map::LensShadingMapLimits;
use isp_vulkan::photo::{CleanedPhotoMosaic, PendingRawCapture, RawCapture, RawCapturer};
use isp_vulkan::quality::{QualityError, StreamGeneration};
use isp_vulkan::viewfinder::{FrontPassAwbMode, LargestMosaicConfig, OutputAllocation, ViewfinderGeometry};
use raw_frame_stream::RawFrameLease;
use shell_contract::motion::MotionRing;
use still_contract::denoise::{StillDenoiseAlignment, StillDenoiseMode};
use still_contract::shot::{PixelStorage, RawSamples16};

use super::super::gpu::{
    DenoiseCompleted, DenoiseResetPolicy, DenoiseStepInput, DenoiseStepKind, DenoiseStepPoll, FinalRawCaptureMode,
};
use super::workshop::{StillWorkshop, Ticket, collect_next_capture_buffer, request_next_capture_buffer};
use crate::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
use crate::vulkan_backend::camera::denoise_runtime::ViewfinderDenoiseRuntime;
use crate::vulkan_backend::camera::pipelines::motion_bridge::{InlineAlignPlan, MotionBridge, PreparedMotion};
use crate::vulkan_backend::camera::pipelines::viewfinder_denoise::{
    resolve_frame_exposure, resolve_noise_thresholds_with_table,
};
use crate::vulkan_backend::camera::{CameraFrameImporter, SubmissionSerial};

/// Число кадровых слотов в отдельном шумодаве снимка (достаточно для пошагового разбега 0/1).
const DENOISE_FRAME_SLOTS: usize = 2;

/// Запечатанные байтыCleaned DNG как `PixelStorage` для `RawSamples16` без копирования памяти.
struct SealedRawPixels(SealedHostBytes);

impl PixelStorage for SealedRawPixels {
    fn bytes(&self) -> &[u8] {
        self.0.bytes()
    }
}

/// Заимствованная GPU-инфраструктура `VulkanStillGpu`, общая с сырым захватом.
pub(super) struct StillDenoiseIo<'a> {
    pub context: &'a GpuContext,
    pub submitter: &'a mut OneShotSubmitter,
    pub capturer: &'a mut RawCapturer,
    pub importer: Option<&'a mut (dyn CameraFrameImporter + 'static)>,
    pub next_capture_buffer: &'a mut Option<Ticket<Result<HostReadbackBuffer, gpu_vulkan::error::GpuError>>>,
    pub serial: SubmissionSerial,
}

/// Записанный на GPU шаг разбега или финального кадра снимка.
struct DenoiseJob {
    work: SubmittedWork,
    lease: RawFrameLease,
    serial: SubmissionSerial,
    slot: usize,
    valid_size: PixelSize,
    kind: DenoiseStepKind,
    cleaned_mosaic: Option<Arc<CleanedPhotoMosaic>>,
    pending_capture: Option<PendingRawCapture>,
    pending_export: Option<PendingCleanedRaw16>,
}

/// Лениво выделенные ресурсы шумодава снимка (0 байт, если снимки идут с `Off`).
struct StillDenoiseResources {
    valid_size: PixelSize,
    denoiser: FusedDenoiser,
    motion_bridge: MotionBridge,
    exporter: Option<CleanedRaw16Exporter>,
    /// Кэш выходной мозаики: переиспользуется, когда предыдущее проявление её уже отпустило.
    reusable_mosaic: Option<(Arc<CleanedPhotoMosaic>, StorageImagePreviousUse)>,
}

/// Владелец отдельного шумодава снимка [`FusedDenoiser`] и моста совмещения [`MotionBridge`].
pub(super) struct StillDenoiseGpu {
    context: GpuContext,
    lens_shading_limits: LensShadingMapLimits,
    runtime: ViewfinderDenoiseRuntime,
    gyro_ring: Option<Arc<MotionRing>>,
    resources: Option<StillDenoiseResources>,
    in_flight: Option<DenoiseJob>,
    next_slot: usize,
    shot_stream_gen: u64,
}

impl StillDenoiseGpu {
    pub(super) fn new(
        context: &GpuContext,
        lens_shading_limits: LensShadingMapLimits,
        runtime: ViewfinderDenoiseRuntime,
    ) -> Self {
        Self {
            context: context.clone(),
            lens_shading_limits,
            runtime,
            gyro_ring: None,
            resources: None,
            in_flight: None,
            next_slot: 0,
            shot_stream_gen: 1,
        }
    }

    pub(super) fn is_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    pub(super) fn set_gyro_ring(&mut self, ring: Option<Arc<MotionRing>>) {
        self.gyro_ring = ring.clone();
        if let Some(res) = self.resources.as_mut() {
            res.motion_bridge.set_external_gyro_ring(ring);
        }
    }

    pub(super) fn start_step(&mut self, io: StillDenoiseIo<'_>, input: DenoiseStepInput<'_>) -> Result<(), String> {
        let DenoiseStepInput {
            lease,
            params,
            mode,
            alignment,
            kind,
            reset,
            step_sequence,
        } = input;

        let Some(spatial_mode) = map_spatial_mode(mode) else {
            return refuse_denoise_lease(lease, io.importer, io.serial, "шумодав снимка выключен".to_owned());
        };
        if self.in_flight.is_some() {
            return refuse_denoise_lease(lease, io.importer, io.serial, "шаг шумодава снимка уже идёт".to_owned());
        }

        let valid_area = lease.passport().stream.valid_area;
        let Some(importer) = io.importer else {
            return refuse_denoise_lease(lease, None, io.serial, "импортёр снимков остановлен".to_owned());
        };

        if let Err(error) = self.ensure_resources(valid_area.size, spatial_mode) {
            return refuse_denoise_lease(lease, Some(importer), io.serial, error);
        }
        let Some(resources) = self.resources.as_mut() else {
            return refuse_denoise_lease(
                lease,
                Some(importer),
                io.serial,
                "ресурсы шумодава не созданы".to_owned(),
            );
        };

        let need_raw_capture = match kind {
            DenoiseStepKind::Runup => false,
            DenoiseStepKind::Final {
                raw_capture,
                cleaned_dng_level_scale,
            } => raw_capture == FinalRawCaptureMode::CaptureUntouched || cleaned_dng_level_scale.is_some(),
        };
        if need_raw_capture {
            collect_next_capture_buffer(io.next_capture_buffer, io.capturer);
        }

        // `FusedDenoiser::record_still_raw_step` требует `DemosaicMethod::Preview` (`check_front_params`),
        // тогда как проявление (`PhotoDeveloper::begin_cleaned`) использует исходные `Quality`-параметры.
        let mut front_params = params.clone();
        front_params.demosaic = DemosaicMethod::Preview;

        let vf_mode = map_vf_mode(mode);
        let vf_align = map_vf_align(alignment);
        resources.motion_bridge.set_external_gyro_ring(self.gyro_ring.clone());
        resources.motion_bridge.sync_mode(vf_mode, vf_align);
        resources.denoiser.set_spatial_mode(spatial_mode);

        if reset == DenoiseResetPolicy::ResetForNewShot {
            resources.denoiser.reset(MemoryResetCause::ModeChanged);
            resources.motion_bridge.invalidate_anchor();
            self.shot_stream_gen = self.shot_stream_gen.saturating_add(1);
        }

        let passport = lease.passport();
        let stream_gen = StreamGeneration(self.shot_stream_gen);
        let stream_key = StreamKey {
            camera: passport.stream.camera.clone(),
            epoch: StreamEpoch(stream_gen.0),
        };
        let noise = resolve_noise_thresholds_with_table(self.runtime.noise_table.as_ref(), passport);
        let exposure = resolve_frame_exposure(passport);
        let tolerance_px = self.runtime.preset.temporal_params.alignment_tolerance.pixels();

        let motion = if matches!(noise, NoiseThresholds::Ready(_)) {
            resources
                .motion_bridge
                .prepare_alignment(passport, stream_gen, None, vf_align, tolerance_px)
        } else {
            resources.motion_bridge.invalidate_anchor();
            PreparedMotion {
                alignment: FrameAlignment::Unavailable(NoMotionReason::DifferentStream),
                target_stamp: None,
                sensor_to_anchor: None,
                promoted_keyframe: false,
                inline_plan: InlineAlignPlan::Skip,
            }
        };

        resources.denoiser.prepare_frame(&TemporalFrameFacts {
            stream: stream_key,
            sequence: FrameSequence(step_sequence),
            noise,
            alignment: motion.alignment,
            alignment_reference: AlignmentReference::AnchorFrame,
            exposure,
        });

        let cleaned_target = match kind {
            DenoiseStepKind::Runup => None,
            DenoiseStepKind::Final {
                cleaned_dng_level_scale,
                ..
            } => {
                if cleaned_dng_level_scale.is_some() && resources.exporter.is_none() {
                    match CleanedRaw16Exporter::new(&self.context, DENOISE_FRAME_SLOTS) {
                        Ok(exporter) => resources.exporter = Some(exporter),
                        Err(error) => {
                            return refuse_denoise_lease(
                                lease,
                                Some(importer),
                                io.serial,
                                format!("экспортёр Cleaned DNG: {error}"),
                            );
                        }
                    }
                }
                match acquire_cleaned_mosaic(
                    &self.context,
                    &mut resources.reusable_mosaic,
                    valid_area.size,
                    params.pattern,
                ) {
                    Ok(target) => Some(target),
                    Err(error) => return refuse_denoise_lease(lease, Some(importer), io.serial, error),
                }
            }
        };

        let source = match importer.import_frame(&lease, io.serial) {
            Ok(source) => source,
            Err(error) => return refuse_denoise_lease(lease, Some(importer), io.serial, error.to_string()),
        };
        let wait = match lease
            .acquire_fence()
            .map_err(|error| format!("acquire-fence кадра: {error}"))
            .and_then(|fence| {
                import_wait_fence(io.context, fence).map_err(|error| format!("импорт acquire-fence: {}", error.reason))
            }) {
            Ok(wait) => wait,
            Err(error) => return refuse_denoise_lease(lease, Some(importer), io.serial, error),
        };

        let slot = self.next_slot % DENOISE_FRAME_SLOTS;
        let geometry = ViewfinderGeometry {
            valid_area,
            crop: valid_area,
            sensor_orientation: passport.stream.sensor_orientation,
            allocation: OutputAllocation::Exact,
        };
        let raw_frame = FusedRawFrame {
            source: &source,
            params: &front_params,
            geometry,
            awb_mode: FrontPassAwbMode::Skip,
            frame_slot: slot,
            stream: stream_gen,
            sequence: step_sequence,
        };
        let spatial_stage = match kind {
            DenoiseStepKind::Runup => FusedSpatialStage::RunupTemporalOnly,
            DenoiseStepKind::Final { .. } => FusedSpatialStage::FullSpatial,
        };
        let area = ValidArea {
            left: valid_area.left,
            top: valid_area.top,
            width: valid_area.size.width,
            height: valid_area.size.height,
        };

        let target_stamp = motion.target_stamp;
        let sensor_to_anchor = motion.sensor_to_anchor;
        let inline_plan = motion.inline_plan;
        let mut recorded_anchor = false;
        let mut pending_capture: Option<PendingRawCapture> = None;
        let mut pending_export: Option<PendingCleanedRaw16> = None;

        let denoiser = &mut resources.denoiser;
        let motion_bridge = &mut resources.motion_bridge;
        let exporter = resources.exporter.as_mut();
        let cleaned_for_record = cleaned_target.as_ref();

        let submitted = io.submitter.submit(vec![wait], |command_buffer| {
            source.record_acquire_for(io.context, command_buffer, ConsumerStage::Compute);
            if need_raw_capture {
                pending_capture = Some(
                    io.capturer
                        .record_capture(command_buffer, &source, area)
                        .map_err(|error| QualityError::InvalidInput {
                            what: error.to_string(),
                        })?,
                );
            }
            let mut inline_hook = |stage: &denoise_vulkan::InlineAlignmentStage| {
                let (patch, anchor) = motion_bridge.record_inline_stage(stage, &inline_plan, target_stamp.as_ref())?;
                recorded_anchor |= anchor;
                Ok(patch)
            };
            denoiser.record_still_raw_step(command_buffer, &raw_frame, spatial_stage, Some(&mut inline_hook))?;
            if let DenoiseStepKind::Final {
                cleaned_dng_level_scale: Some(level_scale),
                ..
            } = kind
            {
                let exporter = exporter.ok_or_else(|| QualityError::InvalidConfig {
                    what: "CleanedRaw16Exporter не инициализирован".to_owned(),
                })?;
                let raw_fallback = pending_capture
                    .as_ref()
                    .and_then(PendingRawCapture::buffer_read_only_binding);
                // Строго ДО `record_copy_cell_output_to`, пока `cell_output` открыт на чтение в Compute.
                pending_export = Some(denoiser.record_export_cleaned_raw16(
                    command_buffer,
                    slot,
                    exporter,
                    level_scale,
                    raw_fallback,
                )?);
            }
            if let Some((mosaic, prev_use)) = cleaned_for_record {
                denoiser.record_copy_cell_output_to(command_buffer, mosaic.image(), *prev_use)?;
            }
            source.record_release_for(io.context, command_buffer, ConsumerStage::Compute);
            Ok::<(), QualityError>(())
        });

        match submitted {
            Ok(work) => {
                if let Some(cap) = pending_capture.as_mut() {
                    cap.note_submitted(&work);
                }
                if let Some(exp) = pending_export.as_mut() {
                    exp.note_submitted(&work);
                }
                let restarted = matches!(resources.denoiser.last_outcome(), FusedOutcome::Restarted { .. });
                resources.motion_bridge.commit_after_submit(
                    restarted,
                    recorded_anchor,
                    false,
                    target_stamp.clone(),
                    sensor_to_anchor,
                );

                let cleaned_mosaic = if let Some((mosaic, _)) = cleaned_target {
                    resources.reusable_mosaic = Some((
                        Arc::clone(&mosaic),
                        StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
                    ));
                    Some(mosaic)
                } else {
                    None
                };

                self.next_slot = (slot + 1) % DENOISE_FRAME_SLOTS;
                self.in_flight = Some(DenoiseJob {
                    work,
                    lease,
                    serial: io.serial,
                    slot,
                    valid_size: valid_area.size,
                    kind,
                    cleaned_mosaic,
                    pending_capture,
                    pending_export,
                });
                Ok(())
            }
            Err(error) => {
                resources.motion_bridge.note_frame_not_submitted(slot);
                if let Some(pending) = pending_capture
                    && let Err(discard) = io.capturer.discard_unsubmitted(pending)
                {
                    tracing::warn!(target: crate::vulkan_backend::camera::still::LOG_TARGET, error = %discard, "несостоявшийся захват для шумодава не сброшен");
                }
                if let Some(pending) = pending_export
                    && let Some(exporter) = resources.exporter.as_mut()
                    && let Err(discard) = exporter.discard_unsubmitted(pending)
                {
                    tracing::warn!(target: crate::vulkan_backend::camera::still::LOG_TARGET, error = %discard, "несостоявшийся экспорт Cleaned DNG не сброшен");
                }
                let reason = match &error {
                    SubmitError::CapacityExhausted { capacity } => format!("очередь работ занята ({capacity} слотов)"),
                    SubmitError::Record(error) => format!("запись шага шумодава: {error}"),
                    SubmitError::Gpu(error) => format!("отправка шага шумодава: {error}"),
                };
                refuse_denoise_lease(lease, Some(importer), io.serial, reason)
            }
        }
    }

    pub(super) fn poll_step(&mut self, mut io: PollIo<'_>) -> DenoiseStepPoll<RawCapture, Arc<CleanedPhotoMosaic>> {
        let Some(job) = self.in_flight.take() else {
            return DenoiseStepPoll::NothingInFlight;
        };
        match io.submitter.poll(&job.work) {
            WorkStatus::Pending => {
                self.in_flight = Some(job);
                DenoiseStepPoll::Pending
            }
            WorkStatus::Completed(proof) => self.finish_completed_job(job, &proof, &mut io),
            WorkStatus::Failed(failure) => {
                let DenoiseJob {
                    lease,
                    pending_capture,
                    pending_export,
                    ..
                } = job;
                std::mem::forget(pending_capture);
                std::mem::forget(pending_export);
                drop(lease);
                DenoiseStepPoll::Lost(format!("опрос шага шумодава: {failure:?}"))
            }
        }
    }

    pub(super) fn settle_after_idle(&mut self, mut io: PollIo<'_>) {
        let Some(job) = self.in_flight.take() else {
            return;
        };
        match io.submitter.poll(&job.work) {
            WorkStatus::Completed(proof) => {
                drop(self.finish_completed_job(job, &proof, &mut io));
            }
            WorkStatus::Pending | WorkStatus::Failed(_) => {
                let DenoiseJob {
                    lease,
                    pending_capture,
                    pending_export,
                    ..
                } = job;
                std::mem::forget(pending_capture);
                std::mem::forget(pending_export);
                drop(lease);
            }
        }
    }

    pub(super) fn abandon_leaking(&mut self) {
        if let Some(job) = self.in_flight.take() {
            std::mem::forget(job.pending_capture);
            std::mem::forget(job.pending_export);
            drop(job.lease);
        }
    }

    fn finish_completed_job(
        &mut self,
        job: DenoiseJob,
        proof: &CompletedWork,
        io: &mut PollIo<'_>,
    ) -> DenoiseStepPoll<RawCapture, Arc<CleanedPhotoMosaic>> {
        let DenoiseJob {
            lease,
            serial,
            slot,
            valid_size,
            kind,
            cleaned_mosaic,
            pending_capture,
            pending_export,
            work: _,
        } = job;

        let mut error_reason: Option<String> = None;
        if let Some(resources) = self.resources.as_mut() {
            if let Err(error) = resources.denoiser.collect_raw_slot(slot) {
                error_reason.get_or_insert_with(|| error.to_string());
            }
            resources.motion_bridge.collect_slot_without_stats(slot);
        }

        let captured_raw = if let Some(pending) = pending_capture {
            match io.capturer.complete_after_fence(pending, proof) {
                Ok(raw) => {
                    request_next_capture_buffer(
                        io.context,
                        io.workshop,
                        io.capturer,
                        io.next_capture_buffer,
                        raw.size(),
                    );
                    Some(raw)
                }
                Err(error) => {
                    error_reason.get_or_insert_with(|| error.to_string());
                    None
                }
            }
        } else {
            None
        };

        let cleaned_samples = if let Some(pending) = pending_export {
            if let Some(exporter) = self.resources.as_mut().and_then(|res| res.exporter.as_mut()) {
                match exporter.complete_after_fence(pending, proof) {
                    Ok(sealed) => match RawSamples16::new(valid_size, Arc::new(SealedRawPixels(sealed))) {
                        Ok(samples) => Some(samples),
                        Err(mismatch) => {
                            error_reason.get_or_insert_with(|| mismatch.to_string());
                            None
                        }
                    },
                    Err(error) => {
                        error_reason.get_or_insert_with(|| error.to_string());
                        None
                    }
                }
            } else {
                std::mem::forget(pending);
                error_reason.get_or_insert_with(|| "CleanedRaw16Exporter потерян до подтверждения fence".to_owned());
                None
            }
        } else {
            None
        };

        // Завершившийся fence гарантирует, что GPU больше не читает кадр камеры: лизинг возвращается сразу.
        lease.release_after_gpu_fence(GpuReleaseFence::already_signaled());
        if let Some(importer) = io.importer.as_mut() {
            importer.retire_completed(serial);
        }

        if let Some(reason) = error_reason {
            return DenoiseStepPoll::Failed(reason);
        }

        match kind {
            DenoiseStepKind::Runup => DenoiseStepPoll::RunupStepDone,
            DenoiseStepKind::Final { raw_capture, .. } => {
                let Some(cleaned) = cleaned_mosaic else {
                    return DenoiseStepPoll::Failed("очищенная мозаика снимка отсутствует после Final".to_owned());
                };
                let raw = (raw_capture == FinalRawCaptureMode::CaptureUntouched)
                    .then_some(captured_raw)
                    .flatten();
                DenoiseStepPoll::FinalReady(DenoiseCompleted {
                    cleaned,
                    raw,
                    cleaned_samples,
                })
            }
        }
    }

    fn ensure_resources(&mut self, valid_size: PixelSize, spatial_mode: FusedSpatialMode) -> Result<(), String> {
        if self.resources.as_ref().is_some_and(|res| res.valid_size == valid_size) {
            return Ok(());
        }
        let extent = vk::Extent2D {
            width: valid_size.width,
            height: valid_size.height,
        };
        let pipeline_profile = if self.runtime.preset.temporal_params.sampler == HistorySampler::CatmullRom {
            FusedPipelineProfile::ViewfinderRaw
        } else {
            FusedPipelineProfile::All
        };
        let cfg = FusedDenoiserConfig {
            extent,
            frame_slots: DENOISE_FRAME_SLOTS,
            hot_enabled: self.runtime.preset.hot_pixels_enabled,
            hot_params: self.runtime.preset.hot_pixels,
            static_defect_map: None,
            temporal_knobs: self.runtime.preset.temporal_knobs,
            temporal_params: self.runtime.preset.temporal_params,
            spatial_mode,
            spatial_params: self.runtime.preset.spatial_params,
            raw_support: Some(FusedRawConfig {
                awb_statistics: AwbStatisticsSettings::default(),
                lens_shading_map: self.lens_shading_limits,
                largest_mosaic: LargestMosaicConfig {
                    width: valid_size.width,
                    height: valid_size.height,
                },
            }),
            pipeline_profile,
        };
        let denoiser = FusedDenoiser::new(&self.context, &cfg).map_err(|error| format!("шумодав снимка: {error}"))?;
        let mut motion_bridge = MotionBridge::new(
            &self.context,
            DENOISE_FRAME_SLOTS,
            self.runtime.motion_profile.clone(),
            None,
        );
        motion_bridge.set_external_gyro_ring(self.gyro_ring.clone());
        self.resources = Some(StillDenoiseResources {
            valid_size,
            denoiser,
            motion_bridge,
            exporter: None,
            reusable_mosaic: None,
        });
        Ok(())
    }
}

pub(super) struct PollIo<'a> {
    pub context: &'a GpuContext,
    pub submitter: &'a mut OneShotSubmitter,
    pub capturer: &'a mut RawCapturer,
    pub importer: Option<&'a mut (dyn CameraFrameImporter + 'static)>,
    pub workshop: Option<&'a Arc<StillWorkshop>>,
    pub next_capture_buffer: &'a mut Option<Ticket<Result<HostReadbackBuffer, gpu_vulkan::error::GpuError>>>,
}

fn acquire_cleaned_mosaic(
    context: &GpuContext,
    reusable: &mut Option<(Arc<CleanedPhotoMosaic>, StorageImagePreviousUse)>,
    valid_size: PixelSize,
    cfa: BayerPattern,
) -> Result<(Arc<CleanedPhotoMosaic>, StorageImagePreviousUse), String> {
    if let Some((mosaic, prev_use)) = reusable.as_ref()
        && Arc::strong_count(mosaic) == 1
        && mosaic.valid_size() == valid_size
        && mosaic.cfa() == cfa
    {
        return Ok((Arc::clone(mosaic), *prev_use));
    }
    let fresh = CleanedPhotoMosaic::new(context, valid_size, cfa).map_err(|error| error.to_string())?;
    Ok((Arc::new(fresh), StorageImagePreviousUse::NotUsedYet))
}

fn refuse_denoise_lease(
    lease: RawFrameLease,
    importer: Option<&mut (dyn CameraFrameImporter + 'static)>,
    serial: SubmissionSerial,
    error: String,
) -> Result<(), String> {
    lease.release_unused();
    if let Some(importer) = importer {
        importer.retire_completed(serial);
    }
    Err(error)
}

fn map_spatial_mode(mode: StillDenoiseMode) -> Option<FusedSpatialMode> {
    match mode {
        StillDenoiseMode::Off => None,
        StillDenoiseMode::Bilateral5x5 => Some(FusedSpatialMode::Bilateral5x5),
        StillDenoiseMode::ChromaOnlyHalfRes => Some(FusedSpatialMode::ChromaOnlyHalfRes),
        StillDenoiseMode::Bilateral3x3 => Some(FusedSpatialMode::Bilateral3x3),
        StillDenoiseMode::ChromaOnlyHalfRes3x3 => Some(FusedSpatialMode::ChromaOnlyHalfRes3x3),
    }
}

fn map_vf_mode(mode: StillDenoiseMode) -> ViewfinderDenoiseMode {
    match mode {
        StillDenoiseMode::Off => ViewfinderDenoiseMode::Off,
        StillDenoiseMode::Bilateral5x5 => ViewfinderDenoiseMode::Bilateral5x5,
        StillDenoiseMode::ChromaOnlyHalfRes => ViewfinderDenoiseMode::ChromaOnlyHalfRes,
        StillDenoiseMode::Bilateral3x3 => ViewfinderDenoiseMode::Bilateral3x3,
        StillDenoiseMode::ChromaOnlyHalfRes3x3 => ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
    }
}

fn map_vf_align(alignment: StillDenoiseAlignment) -> ViewfinderDenoiseAlignment {
    match alignment {
        StillDenoiseAlignment::GyroOnly => ViewfinderDenoiseAlignment::GyroOnly,
        StillDenoiseAlignment::GyroAndImage => ViewfinderDenoiseAlignment::GyroAndImage,
    }
}
