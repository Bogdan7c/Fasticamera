//! Владение передним проходом мозаики (`CleanedMosaic`, сессия 08) и продуктовым шумодавом (`denoise` 09).
//!
//! При выключенном шумодаве (`Off`) работает чистый `ViewfinderFrontPass` без выделения памяти шумодава и пирамид;
//! при включённом шумодаве (`Bilateral5x5` / `ChromaOnlyHalfRes`) `ViewfinderDenoisePass` строит ту же очищенную мозаику
//! `CellImageDn` + AWB напрямую с RAW-входа.

use camera_contract::frame_passport::RawFramePassport;
use denoise_model::MemoryResetCause;
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::gpu_timing::TimestampCollect;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use isp_vulkan::quality::{MosaicStageSlot, StreamGeneration};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, FrontPassSlotReport, IspStage, PreviewGridPlan, ViewfinderCleanedFrame,
    ViewfinderError, ViewfinderFrame, ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig,
    ViewfinderGeometry, ViewfinderIsp, ViewfinderIspConfig, ViewfinderSlotReport,
};

#[cfg(test)]
use super::FrameTarget;
use super::denoise_summaries::{DenoiseJournalHook, DenoiseJournalRequest, DenoiseSummaryChannel};
use super::front_levels::{
    FrontLevelsChannel, FrontLevelsCollected, FrontLevelsReadError, FrontLevelsRequest, FrontLevelsRoute, LevelsHook,
    ReadyLevels,
};
use super::step_gpu_timer::StepGpuStage;
use super::viewfinder_denoise::{DenoiseFactsWish, SubmittedDenoise, ViewfinderDenoisePass};
use super::{IspTarget, NewIspFrame};
use crate::config::{DenoiseStrength, ViewfinderDenoiseAlignment, ViewfinderDenoiseMode, ViewfinderDenoisePolicy};
use crate::viewfinder::ViewfinderMosaicPath;
use crate::vulkan_backend::camera::denoise_runtime::ViewfinderDenoiseRuntime;
use crate::vulkan_backend::camera::journal::summary_failure::SummaryFailure;
use crate::vulkan_backend::camera::viewfinder_stats::DenoiseStats;
use isp_vulkan::viewfinder::front_pass::summary::FrontLevelsCollect;
use shell_contract::time_source::SharedTimeSource;

mod denoise_summaries;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrontRecorder {
    None,
    FrontPass,
    Denoise,
}

/// Состояние пути мозаики на видоискателе.
pub(super) struct MosaicPathState {
    front_pass: Option<ViewfinderFrontPass>,
    front_config: ViewfinderFrontPassConfig,
    denoise: ViewfinderDenoisePass,
    front_recorded_in_slot: Vec<FrontRecorder>,
    /// Сводка уровней переднего прохода / шумодава (слой журнала «Обработка и зум»), см. `front_levels`.
    levels: FrontLevelsChannel,
    /// Сводки стадий шумодава (слой журнала «Denoise & Motion»), см. `denoise_summaries`.
    denoise_summaries: DenoiseSummaryChannel,
    context: GpuContext,
}

impl MosaicPathState {
    /// Создаёт состояние пути мозаики и контроллер живого шумодава.
    pub(super) fn new(
        context: &GpuContext,
        isp_config: &ViewfinderIspConfig,
        initial_path: ViewfinderMosaicPath,
        denoise_runtime: ViewfinderDenoiseRuntime,
        initial_denoise_reset: Option<MemoryResetCause>,
        time: SharedTimeSource,
    ) -> Result<Self, ViewfinderError> {
        let front_config = ViewfinderFrontPassConfig {
            frame_slots: isp_config.frame_slots,
            awb_statistics: isp_config.awb_statistics,
            lens_shading_map: isp_config.lens_shading_map,
            largest_mosaic: isp_config.largest_mosaic,
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        };
        let front_pass = match initial_path {
            ViewfinderMosaicPath::Fused => None,
            ViewfinderMosaicPath::CleanedMosaic => Some(ViewfinderFrontPass::new(context, &front_config)?),
        };
        let denoise = ViewfinderDenoisePass::new(context, &front_config, denoise_runtime, initial_denoise_reset, time);
        Ok(Self {
            front_pass,
            front_config,
            denoise,
            front_recorded_in_slot: vec![FrontRecorder::None; isp_config.frame_slots],
            levels: FrontLevelsChannel::default(),
            denoise_summaries: DenoiseSummaryChannel::default(),
            context: context.clone(),
        })
    }

    #[allow(dead_code)]
    pub(super) fn front_pass(&self) -> Option<&ViewfinderFrontPass> {
        self.front_pass.as_ref()
    }

    pub(super) fn denoise_memory_bytes(&self) -> (u64, u64) {
        (
            self.denoise.denoise_memory_bytes(),
            self.denoise.alignment_memory_bytes(),
        )
    }

    pub(super) fn note_denoise_lifecycle_reset(&mut self, cause: MemoryResetCause) {
        self.denoise.note_lifecycle_reset(cause);
    }

    pub(super) fn note_denoise_scene_start(&mut self) {
        self.denoise.note_scene_start();
    }

    pub(super) fn set_denoise_context(&mut self, context: denoise_model::DenoiseContext) {
        self.denoise.set_context(context);
    }

    pub(super) fn restart_denoise_memory_for_new_chain(&mut self) {
        self.denoise.restart_memory_for_new_chain();
    }

    pub(super) fn set_denoise_grid_change_policy(&mut self, policy: denoise_vulkan::GridChangePolicy) {
        self.denoise.set_grid_change_policy(policy);
    }

    pub(super) fn sync_denoise_mode(
        &mut self,
        mode: ViewfinderDenoiseMode,
        alignment: ViewfinderDenoiseAlignment,
        policy: ViewfinderDenoisePolicy,
        strength: DenoiseStrength,
    ) {
        self.denoise.sync_mode(mode, alignment, policy, strength);
    }

    pub(super) fn note_denoise_awb_statistics(
        &mut self,
        statistics: &isp_model::statistics::AwbStatistics,
        luminance: isp_model::exposure::LuminanceWeights,
    ) {
        self.denoise.note_awb_statistics(statistics, luminance);
    }

    pub(super) fn notify_still_burst_bypass(&mut self) {
        self.denoise.notify_burst();
    }

    pub(super) fn denoise_gyro_ring(&self) -> Option<std::sync::Arc<shell_contract::motion::MotionRing>> {
        self.denoise.gyro_ring()
    }

    pub(super) fn set_external_gyro_ring(&mut self, ring: Option<std::sync::Arc<shell_contract::motion::MotionRing>>) {
        self.denoise.set_external_gyro_ring(ring);
    }

    pub(super) fn motion_source(&self) -> Option<std::sync::Arc<dyn shell_contract::motion::MotionSource>> {
        self.denoise.motion_source()
    }

    pub(super) fn motion_profile(&self) -> Option<std::sync::Arc<camera_motion::DeviceMotionProfile>> {
        self.denoise.motion_profile()
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "готовит политику, движение и факты шумодава до записи кадра"
    )]
    pub(super) fn prepare_denoise_frame(
        &mut self,
        geometry: ViewfinderGeometry,
        preview_plan: Option<&PreviewGridPlan>,
        stream_gen: StreamGeneration,
        passport: &RawFramePassport,
        mode: ViewfinderDenoiseMode,
        alignment: ViewfinderDenoiseAlignment,
        policy: ViewfinderDenoisePolicy,
    ) {
        self.denoise.prepare_frame(
            geometry.valid_area,
            preview_plan,
            stream_gen,
            passport,
            mode,
            alignment,
            policy,
        );
    }

    pub(super) fn finish_denoise_submitted(
        &mut self,
        slot: usize,
        stats: &mut DenoiseStats,
        wish: DenoiseFactsWish,
    ) -> Option<SubmittedDenoise> {
        self.denoise.finish_submitted(slot, stats, wish)
    }

    /// Журнал: итог GPU-решателя слота, собранного последним `collect_slot` (отдаётся один раз).
    pub(super) fn take_denoise_align_outcome(&mut self, slot: usize) -> Option<super::motion_bridge::AlignOutcome> {
        self.denoise.take_align_outcome(slot)
    }

    /// Журнал: что мост сделал с вердиктом слота, собранного последним `collect_slot` (отдаётся один раз).
    pub(super) fn take_denoise_align_fate(&mut self, slot: usize) -> frame_journal::record::AlignmentFate {
        self.denoise.take_align_fate(slot)
    }

    /// Записывает кадр видоискателя выбранным путём (`Fused`, `CleanedMosaic` или `CleanedMosaic + Denoise`).
    pub(super) fn record_frame(
        &mut self,
        isp: &mut ViewfinderIsp,
        frame: &IspTarget,
        input: &NewIspFrame<'_>,
    ) -> Result<(), ViewfinderError> {
        let slot = frame.ring_slot;
        match input.mosaic_path {
            ViewfinderMosaicPath::Fused => {
                if let Some(used) = self.front_recorded_in_slot.get_mut(slot) {
                    *used = FrontRecorder::None;
                }
                isp.record(
                    frame.command_buffer,
                    &ViewfinderFrame {
                        source: input.source,
                        params: input.params,
                        geometry: input.geometry,
                        display_color_space: frame.display_color_space,
                        stages: input.stages,
                        frame: BackdropFrameNumber(input.frame_number),
                        frame_slot: slot,
                        reader: ConsumerStage::Fragment,
                    },
                )
                .map(|_recorded| ())
            }
            ViewfinderMosaicPath::CleanedMosaic => {
                let (mosaic, isp_geometry) =
                    self.record_cleaned_front(frame, input, FrontLevelsRequest::Off, DenoiseJournalRequest::OFF)?;
                isp.record_from_cleaned_mosaic(
                    frame.command_buffer,
                    &ViewfinderCleanedFrame {
                        mosaic,
                        expected_stream: input.stream,
                        params: input.params,
                        geometry: isp_geometry,
                        display_color_space: frame.display_color_space,
                        stages: input.stages.without(IspStage::AwbStatistics),
                        frame: BackdropFrameNumber(input.frame_number),
                        frame_slot: slot,
                        reader: ConsumerStage::Fragment,
                    },
                )
                .map(|_recorded| ())
            }
        }
    }

    /// Записывает один кадр единой видеоцепочки `16b` (`FusedDenoiser` или `ViewfinderFrontPass` →
    /// [`VideoChainController`]), минуя [`ViewfinderIsp`].
    pub(super) fn record_video_frame(
        &mut self,
        video_chain: &mut super::video_chain::VideoChainController,
        frame: &IspTarget,
        input: &NewIspFrame<'_>,
        step_timer: &mut super::step_gpu_timer::StepGpuTimer,
    ) -> Result<(), ViewfinderError> {
        let (mosaic, isp_geometry) =
            self.record_cleaned_front(frame, input, frame.front_levels, frame.denoise_journal)?;
        step_timer.mark(frame.command_buffer, frame.ring_slot, StepGpuStage::FrontPass);
        let recorded = video_chain.record_from_cleaned(frame, input, mosaic, isp_geometry);
        if recorded.is_ok() {
            step_timer.mark(frame.command_buffer, frame.ring_slot, StepGpuStage::VideoChain);
        }
        recorded
    }

    fn record_cleaned_front<'a>(
        &'a mut self,
        frame: &IspTarget,
        input: &NewIspFrame<'_>,
        levels: FrontLevelsRequest,
        denoise_journal: DenoiseJournalRequest,
    ) -> Result<(isp_vulkan::normalized_plane::CleanedMosaic<'a>, ViewfinderGeometry), ViewfinderError> {
        let slot = frame.ring_slot;
        // Новая запись в слот отменяет ожидание сводки уровней прошлой записи.
        self.levels.forget_slot(slot);
        if self.denoise.is_active_for_record() {
            let hook = LevelsHook {
                request: levels,
                channel: &mut self.levels,
            };
            let journal_hook = DenoiseJournalHook {
                request: denoise_journal,
                channel: &mut self.denoise_summaries,
            };
            let mosaic = self
                .denoise
                .record_frame(frame.command_buffer, slot, input, hook, journal_hook)?;
            let isp_geometry = match &input.preview_plan {
                Some(plan) => plan.isp_geometry,
                None => input.geometry,
            };
            if let Some(used) = self.front_recorded_in_slot.get_mut(slot) {
                *used = FrontRecorder::Denoise;
            }
            return Ok((mosaic, isp_geometry));
        }

        if self.front_pass.is_none() {
            let created = ViewfinderFrontPass::new(&self.context, &self.front_config)?;
            self.front_pass = Some(created);
        }
        let front_pass = self.front_pass.as_mut().ok_or_else(|| ViewfinderError::InvalidConfig {
            what: "front_pass не создан".to_owned(),
        })?;
        let awb_mode = if input.stages.contains(IspStage::AwbStatistics) {
            FrontPassAwbMode::Compute
        } else {
            FrontPassAwbMode::Skip
        };
        let (mosaic, isp_geometry) = match &input.preview_plan {
            Some(plan) => {
                let summary = self
                    .levels
                    .resolve(FrontLevelsRoute::FrontPass, levels, Some(plan), front_pass);
                let recorded = front_pass.record_preview_grid_with_summary(
                    frame.command_buffer,
                    &ViewfinderFrontFrame {
                        source: input.source,
                        params: input.params,
                        geometry: input.geometry,
                        awb_mode,
                        frame_slot: slot,
                        stream: input.stream,
                        sequence: input.frame_number,
                    },
                    plan,
                    summary,
                )?;
                // Записано без отказа: слот теперь ждёт чтения сводки (или нет, если кадр шёл как `Off`).
                self.levels.note_recorded(slot, FrontLevelsRoute::FrontPass, summary);
                (recorded, plan.isp_geometry)
            }
            None => (
                front_pass.record_with_mosaic_stage(
                    frame.command_buffer,
                    &ViewfinderFrontFrame {
                        source: input.source,
                        params: input.params,
                        geometry: input.geometry,
                        awb_mode,
                        frame_slot: slot,
                        stream: input.stream,
                        sequence: input.frame_number,
                    },
                    MosaicStageSlot::Empty,
                )?,
                input.geometry,
            ),
        };
        if let Some(used) = self.front_recorded_in_slot.get_mut(slot) {
            *used = FrontRecorder::FrontPass;
        }
        self.denoise.note_bypass_recorded_in_slot(slot);
        Ok((mosaic, isp_geometry))
    }

    /// Собирает итоги переднего прохода / шумодава слота и объединяет с `ViewfinderIsp::collect`.
    pub(super) fn collect_slot(
        &mut self,
        slot: usize,
        isp_result: Result<ViewfinderSlotReport, ViewfinderError>,
        denoise_stats: &mut DenoiseStats,
    ) -> Result<ViewfinderSlotReport, ViewfinderError> {
        let recorded = self
            .front_recorded_in_slot
            .get_mut(slot)
            .map_or(FrontRecorder::None, |flag| {
                let previous = *flag;
                *flag = FrontRecorder::None;
                previous
            });
        let front_result = self.front_pass.as_mut().map(|front| front.collect(slot));
        let denoise_result = self.denoise.collect_slot(slot, denoise_stats);

        let mut isp_report = isp_result?;
        let front_report = front_result.transpose()?;
        let denoise_report = denoise_result?;

        match recorded {
            FrontRecorder::None => {}
            FrontRecorder::FrontPass => {
                if let Some(report) = front_report {
                    merge_front_report(&mut isp_report, report);
                }
            }
            FrontRecorder::Denoise => {
                if let Some(report) = denoise_report {
                    merge_front_report(&mut isp_report, report);
                }
            }
        }
        Ok(isp_report)
    }

    pub(super) fn note_frame_not_submitted(&mut self, slot: usize) {
        self.levels.forget_slot(slot);
        if let Some(used) = self.front_recorded_in_slot.get_mut(slot) {
            *used = FrontRecorder::None;
        }
        if let Some(front) = self.front_pass.as_mut() {
            front.note_frame_not_submitted(slot);
        }
        self.denoise.note_frame_not_submitted(slot);
    }

    /// Взвод видеоцепочки: `levels` — что журнал просит у сводки уровней сейчас. Слой включён — близнецы переднего прохода
    /// (и живого шумодава, если он уже есть) строятся сейчас; выключен — не строится ничего. Отказ сборки не теряется:
    /// первый же кадр, которому сводка нужна, назовёт причину (`take_front_levels_failure`).
    pub(super) fn arm_front_levels(&mut self, levels: FrontLevelsRequest) {
        self.levels.begin_arm();
        if let FrontLevelsRequest::Collect(_) = levels {
            if let Some(front) = self.front_pass.as_mut() {
                self.levels.prebuild(FrontLevelsRoute::FrontPass, front);
            }
            self.denoise.prebuild_levels(&mut self.levels);
        }
    }

    /// Тестовый шов: снимает живой шумодав видоискателя посреди взвода (см. `ViewfinderDenoisePass::retire_live_for_tests`).
    #[cfg(feature = "test-support")]
    pub(super) fn retire_denoiser_for_tests(&mut self) {
        self.denoise.retire_live_for_tests();
    }

    /// Причина, по которой последний запрос сводки уровней пришлось выполнить без сводки (забирается один раз).
    pub(super) fn take_front_levels_failure(&mut self) -> Option<SummaryFailure> {
        self.levels.take_failure()
    }

    /// Сводка уровней слота после fence (не ждёт): читает тот проход, который её записал. Слот без сводки —
    /// `NothingPending` без обращения к GPU.
    pub(super) fn collect_front_levels(&mut self, slot: usize) -> FrontLevelsCollected<'_> {
        let Some(route) = self.levels.take_route(slot) else {
            return FrontLevelsCollected::NothingPending;
        };
        let Some(readout) = self.levels.readout_mut() else {
            return FrontLevelsCollected::Failed(FrontLevelsReadError::ReadoutMissing);
        };
        let collected = match route {
            FrontLevelsRoute::FrontPass => match self.front_pass.as_mut() {
                Some(front) => front
                    .collect_levels_summary(slot, readout)
                    .map_err(FrontLevelsReadError::from),
                None => Ok(FrontLevelsCollect::NothingPending),
            },
            FrontLevelsRoute::DenoisePack => self
                .denoise
                .collect_levels(slot, readout)
                .map_err(FrontLevelsReadError::from),
        };
        match (collected, self.levels.readout_mut()) {
            (Ok(FrontLevelsCollect::Ready(info)), Some(readout)) => {
                FrontLevelsCollected::Ready(ReadyLevels { info, readout })
            }
            (Ok(_), _) => FrontLevelsCollected::NothingPending,
            (Err(error), _) => FrontLevelsCollected::Failed(error),
        }
    }

    pub(super) fn note_stream_inactive(&mut self) {
        if let Some(front) = self.front_pass.as_mut() {
            front.invalidate_plane();
        }
        self.denoise.note_stream_inactive();
    }
}

fn merge_front_report(isp_report: &mut ViewfinderSlotReport, front_report: FrontPassSlotReport) {
    if isp_report.awb_statistics.is_none() {
        isp_report.awb_statistics = front_report.awb_statistics;
    }
    if let (TimestampCollect::Ready(isp_spans), TimestampCollect::Ready(front_spans)) =
        (&mut isp_report.isp_gpu_time, front_report.front_gpu_time)
    {
        isp_spans.spans.extend(front_spans.spans);
        isp_spans.total_ns = isp_spans.total_ns.saturating_add(front_spans.total_ns);
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::SensorOrientation;
    use camera_contract::viewfinder_crop::ViewfinderCrop;
    use gpu_vulkan::backdrop::SubmissionSerial;
    use gpu_vulkan::gpu_timing::TimestampCollect;
    use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
    use gpu_vulkan::source_window::HorizontalMirror;
    use gpu_vulkan::swapchain::{DisplayColorSpace, DisplayTargetInfo};
    use gpu_vulkan::test_pattern::SurfaceTransform;
    use isp_vulkan::normalized_plane::CleanedMosaic;
    use isp_vulkan::quality::StreamGeneration;
    use isp_vulkan::viewfinder::{IspStageSet, ViewfinderGeometry};
    use shell_contract::time_source::SystemTimeSource;

    use super::super::scope_frame_tests::{isp_params_of, stream_passport};
    use super::super::screen_tests::{context_or_skip, rect};
    use super::super::{CameraPipelines, ShowFrameAs};
    use super::*;
    use crate::config::{ScopesConfig, UiOverlayConfig};

    #[test]
    fn fused_skips_front_pass_and_not_submitted_invalidates_plane_and_drops_pending_awb() {
        let Some(context) = context_or_skip() else { return };
        let target_info = DisplayTargetInfo {
            format: gpu_vulkan::offscreen::OffscreenTarget::FORMAT,
            color_space: ash::vk::ColorSpaceKHR::SRGB_NONLINEAR,
            display_color_space: DisplayColorSpace::Srgb,
            extent: ash::vk::Extent2D {
                width: 100,
                height: 200,
            },
            logical_extent: ash::vk::Extent2D {
                width: 100,
                height: 200,
            },
            transform: SurfaceTransform::Identity,
            image_count: 1,
            composite_alpha: ash::vk::CompositeAlphaFlagsKHR::OPAQUE,
            present_mode: ash::vk::PresentModeKHR::FIFO,
            frames_in_flight: 1,
            recreation_count: 0,
            display_timing_supported: false,
        };

        let mut denoise_stats = DenoiseStats::test_dummy(4);

        let fused_pipelines = CameraPipelines::new(
            &context,
            &target_info,
            &ViewfinderIspConfig::default(),
            ViewfinderMosaicPath::Fused,
            ViewfinderDenoiseRuntime::default(),
            None,
            &UiOverlayConfig::default(),
            &ScopesConfig::default(),
            SystemTimeSource::shared(),
        )
        .expect("конвейеры Fused");
        assert!(fused_pipelines.front_pass().is_none());
        drop(fused_pipelines);

        let mut pipelines = CameraPipelines::new(
            &context,
            &target_info,
            &ViewfinderIspConfig::default(),
            ViewfinderMosaicPath::CleanedMosaic,
            ViewfinderDenoiseRuntime::default(),
            None,
            &UiOverlayConfig::default(),
            &ScopesConfig::default(),
            SystemTimeSource::shared(),
        )
        .expect("конвейеры CleanedMosaic");
        assert!(pipelines.front_pass().is_some());

        let passport = stream_passport();
        let raw = SyntheticRaw16::new(
            &context,
            passport.buffer_size.width,
            passport.buffer_size.height,
            &vec![400_u16; (passport.buffer_size.width * passport.buffer_size.height) as usize],
        )
        .expect("синтетический RAW");
        let geometry = ViewfinderGeometry::from_crop(
            passport.valid_area,
            &ViewfinderCrop::FULL_SENSOR,
            SensorOrientation::Degrees90,
        )
        .expect("геометрия");
        let params = isp_params_of(&passport);

        let mut offscreen = gpu_vulkan::offscreen::OffscreenTarget::new(&context, 100, 200).expect("offscreen");
        offscreen
            .render(|cb, pattern_target| {
                let target = FrameTarget {
                    command_buffer: cb,
                    pattern_target,
                    format: gpu_vulkan::offscreen::OffscreenTarget::FORMAT,
                    display_color_space: DisplayColorSpace::Srgb,
                    transform: SurfaceTransform::Identity,
                    ring_slot: 0,
                };
                let rec = pipelines.record_new_frame(
                    &target,
                    &NewIspFrame {
                        submission: SubmissionSerial(1),
                        source: &raw.source(),
                        params: &params,
                        geometry,
                        stages: IspStageSet::ALL,
                        mosaic_path: ViewfinderMosaicPath::CleanedMosaic,
                        denoise_mode: ViewfinderDenoiseMode::Off,
                        preview_plan: None,
                        stream: StreamGeneration(1),
                        frame_number: 1,
                        show: ShowFrameAs::Live,
                        mirror: HorizontalMirror::Off,
                        warp_grid: None,
                        horizon: None,
                    },
                    None,
                    None,
                    rect(0.0, 0.0, 1.0, 1.0),
                );
                rec.isp
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
            })
            .expect("кадр записан");

        assert!(matches!(
            pipelines.front_pass().unwrap().current_cleaned_mosaic(),
            CleanedMosaic::Ready(_)
        ));
        pipelines.note_frame_not_submitted(0).expect("сброс слота");
        assert!(matches!(
            pipelines.front_pass().unwrap().current_cleaned_mosaic(),
            CleanedMosaic::NotReady
        ));
        let collected = pipelines.collect_slot(0, &mut denoise_stats);
        let report = collected.isp.expect("итог слота");
        assert_eq!(report.awb_statistics, None, "отменённый сабмит не отдаёт AWB");
        assert!(
            matches!(
                report.isp_gpu_time,
                TimestampCollect::Ready(_) | TimestampCollect::NothingRecorded
            ),
            "{:?}",
            report.isp_gpu_time
        );

        offscreen
            .render(|cb, pattern_target| {
                let target = FrameTarget {
                    command_buffer: cb,
                    pattern_target,
                    format: gpu_vulkan::offscreen::OffscreenTarget::FORMAT,
                    display_color_space: DisplayColorSpace::Srgb,
                    transform: SurfaceTransform::Identity,
                    ring_slot: 0,
                };
                let rec = pipelines.record_new_frame(
                    &target,
                    &NewIspFrame {
                        submission: SubmissionSerial(2),
                        source: &raw.source(),
                        params: &params,
                        geometry,
                        stages: IspStageSet::ALL,
                        mosaic_path: ViewfinderMosaicPath::CleanedMosaic,
                        denoise_mode: ViewfinderDenoiseMode::Off,
                        preview_plan: None,
                        stream: StreamGeneration(1),
                        frame_number: 2,
                        show: ShowFrameAs::Live,
                        mirror: HorizontalMirror::Off,
                        warp_grid: None,
                        horizon: None,
                    },
                    None,
                    None,
                    rect(0.0, 0.0, 1.0, 1.0),
                );
                rec.isp
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
            })
            .expect("восстановленный кадр");
        let recovered = pipelines.collect_slot(0, &mut denoise_stats).isp.expect("итог слота");
        assert!(recovered.awb_statistics.is_some(), "следующий кадр снова отдаёт AWB");
    }
}
