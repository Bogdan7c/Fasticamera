//! Владение продуктовым передним проходом для разделённого пути видоискателя (`CleanedMosaic`, сессия 08).
//!
//! При старте на пути [`ViewfinderMosaicPath::Fused`] передний проход НЕ создаётся (0 аллокаций и 0 лишних
//! компиляций шейдеров); на [`ViewfinderMosaicPath::CleanedMosaic`] он создаётся заранее в конструкторе
//! (все 6 пайплайнов готовы до первого кадра). При переключении пути командой `SetMosaicPath` на ходу
//! передний проход поднимается лениво при первом кадре `CleanedMosaic`.

use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::gpu_timing::TimestampCollect;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use isp_vulkan::quality::MosaicStageSlot;
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, FrontPassSlotReport, IspStage, ViewfinderCleanedFrame, ViewfinderError,
    ViewfinderFrame, ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderIsp,
    ViewfinderIspConfig, ViewfinderSlotReport,
};

use super::{FrameTarget, NewIspFrame};
use crate::viewfinder::ViewfinderMosaicPath;

/// Состояние пути мозаики на видоискателе.
pub(super) struct MosaicPathState {
    front_pass: Option<ViewfinderFrontPass>,
    front_config: ViewfinderFrontPassConfig,
    /// Были ли записаны команды переднего прохода в слоте `slot` (чтобы время GPU учитывалось только там,
    /// где проход действительно работал).
    front_recorded_in_slot: Vec<bool>,
    context: GpuContext,
}

impl MosaicPathState {
    /// Создаёт состояние пути мозаики. На `CleanedMosaic` сразу поднимает передний проход (0 компиляций в кадре);
    /// на `Fused` оставляет `None`.
    pub(super) fn new(
        context: &GpuContext,
        isp_config: &ViewfinderIspConfig,
        initial_path: ViewfinderMosaicPath,
    ) -> Result<Self, ViewfinderError> {
        // Группы переднего прохода идут вдоль неповёрнутых строк сенсора (32×4 из Default), а не как выходной
        // проход (4×32); лимиты карты виньетирования, AWB и самого большого кадра общие с `isp_config`.
        let front_config = ViewfinderFrontPassConfig {
            frame_slots: isp_config.frame_slots,
            awb_statistics: isp_config.awb_statistics,
            lens_shading_map: isp_config.lens_shading_map,
            largest_mosaic: isp_config.largest_mosaic,
            // Слитый/фронт путь продуктов теперь передаёт мозаику в half-float CellImageDn (`RGBA16F`, `DN 0..1024`).
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        };
        let front_pass = match initial_path {
            ViewfinderMosaicPath::Fused => None,
            ViewfinderMosaicPath::CleanedMosaic => Some(ViewfinderFrontPass::new(context, &front_config)?),
        };
        Ok(Self {
            front_pass,
            front_config,
            front_recorded_in_slot: vec![false; isp_config.frame_slots],
            context: context.clone(),
        })
    }

    /// Передний проход, если он был поднят (для тестов и диагностики).
    #[allow(dead_code)]
    pub(super) fn front_pass(&self) -> Option<&ViewfinderFrontPass> {
        self.front_pass.as_ref()
    }

    /// Записывает кадр видоискателя выбранным путём (`Fused` — нетронутый слитый `ViewfinderIsp::record`).
    pub(super) fn record_frame(
        &mut self,
        isp: &mut ViewfinderIsp,
        frame: &FrameTarget,
        input: &NewIspFrame<'_>,
    ) -> Result<(), ViewfinderError> {
        let slot = frame.ring_slot;
        match input.mosaic_path {
            ViewfinderMosaicPath::Fused => {
                if let Some(used) = self.front_recorded_in_slot.get_mut(slot) {
                    *used = false;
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
                let front_pass = match self.front_pass.as_mut() {
                    Some(existing) => existing,
                    None => {
                        let created = ViewfinderFrontPass::new(&self.context, &self.front_config)?;
                        self.front_pass.insert(created)
                    }
                };
                let awb_mode = if input.stages.contains(IspStage::AwbStatistics) {
                    FrontPassAwbMode::Compute
                } else {
                    FrontPassAwbMode::Skip
                };
                let (mosaic, isp_geometry) = match &input.preview_plan {
                    Some(plan) => (
                        front_pass.record_preview_grid(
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
                        )?,
                        plan.isp_geometry,
                    ),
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
                    *used = true;
                }
                isp.record_from_cleaned_mosaic(
                    frame.command_buffer,
                    &ViewfinderCleanedFrame {
                        mosaic,
                        expected_stream: input.stream,
                        params: input.params,
                        geometry: isp_geometry,
                        display_color_space: frame.display_color_space,
                        // Статистику AWB в этом пути уже посчитал передний проход.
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

    /// Собирает итоги переднего прохода слота (если он поднимался) и объединяет их с итогом `ViewfinderIsp::collect`.
    /// Обе половины собираются независимо от ошибки другой, чтобы выведенные буферы и слоты всегда освобождались.
    pub(super) fn collect_slot(
        &mut self,
        slot: usize,
        isp_result: Result<ViewfinderSlotReport, ViewfinderError>,
    ) -> Result<ViewfinderSlotReport, ViewfinderError> {
        let was_front_used = self.front_recorded_in_slot.get_mut(slot).is_some_and(|flag| {
            let previous = *flag;
            *flag = false;
            previous
        });
        let front_result = self.front_pass.as_mut().map(|front| front.collect(slot));
        let mut isp_report = isp_result?;
        let Some(front_report) = front_result.transpose()? else {
            return Ok(isp_report);
        };
        if was_front_used {
            merge_front_report(&mut isp_report, front_report);
        }
        Ok(isp_report)
    }

    /// Слот не ушёл на GPU: отменяет незавершённую статистику AWB переднего прохода и помечает плоскость неготовностью.
    pub(super) fn note_frame_not_submitted(&mut self, slot: usize) {
        if let Some(used) = self.front_recorded_in_slot.get_mut(slot) {
            *used = false;
        }
        if let Some(front) = self.front_pass.as_mut() {
            front.note_frame_not_submitted(slot);
        }
    }

    /// Поток ушёл (смена камеры / остановка): сбрасывает готовность плоскости переднего прохода.
    pub(super) fn note_stream_inactive(&mut self) {
        if let Some(front) = self.front_pass.as_mut() {
            front.invalidate_plane();
        }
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

        // 1. Стартовый путь Fused не поднимает передний проход.
        let fused_pipelines = CameraPipelines::new(
            &context,
            &target_info,
            &ViewfinderIspConfig::default(),
            ViewfinderMosaicPath::Fused,
            &UiOverlayConfig::default(),
            &ScopesConfig::default(),
        )
        .expect("конвейеры Fused");
        assert!(fused_pipelines.front_pass().is_none());
        drop(fused_pipelines);

        // 2. Путь CleanedMosaic: поднимает проход, но при отказе сабмита (`note_frame_not_submitted`) сбрасывает плоскость
        //    и не публикует устаревшую статистику AWB.
        let mut pipelines = CameraPipelines::new(
            &context,
            &target_info,
            &ViewfinderIspConfig::default(),
            ViewfinderMosaicPath::CleanedMosaic,
            &UiOverlayConfig::default(),
            &ScopesConfig::default(),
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
                        preview_plan: None,
                        stream: StreamGeneration(1),
                        frame_number: 1,
                        show: ShowFrameAs::Live,
                        mirror: HorizontalMirror::Off,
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
        let collected = pipelines.collect_slot(0);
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

        // Следующий нормальный кадр снова даёт статистику и готовую плоскость.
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
                        preview_plan: None,
                        stream: StreamGeneration(1),
                        frame_number: 2,
                        show: ShowFrameAs::Live,
                        mirror: HorizontalMirror::Off,
                    },
                    None,
                    None,
                    rect(0.0, 0.0, 1.0, 1.0),
                );
                rec.isp
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
            })
            .expect("восстановленный кадр");
        let recovered = pipelines.collect_slot(0).isp.expect("итог слота");
        assert!(recovered.awb_statistics.is_some(), "следующий кадр снова отдаёт AWB");
    }
}
