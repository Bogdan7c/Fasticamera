//! [`ProductSplitViewfinderSaturation`] — продуктовый разделённый путь видоискателя со статистикой AWB
//! под стендом насыщения (`plane_cut_awb`, сессия 08 `denoise`).
//!
//! В отличие от лабораторного [`super::PlaneViewfinderSaturation`] (без статистики AWB, нормированный буфер V4),
//! эта работа использует продуктовые компоненты:
//! `ViewfinderFrontPass` (AWB каждый 4-й кадр, `SignedBelowBlack`) → пустой шов (`MosaicStageSlot::Empty`) →
//! `ViewfinderIsp::record_from_cleaned_mosaic`.
//! Сравнивается в группе `plane_cut_awb` напрямую с продуктовым слитым видоискателем [`super::ViewfinderSaturation`].

use camera_contract::geometry::PixelRect;
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::saturation::{
    DigestPart, FrameRecording, OutputPixels, PassTimeLog, PassTimeSummary, SaturationWorkload, SlotId, WorkloadDigest,
    digest_counts, digest_storage_image, read_storage_image_pixels,
};
use isp_model::params::IspParams;
use isp_model::statistics::AwbStatistics;

use super::blocking::run_blocking;
use super::error::{FirstFailure, SaturationWorkError};
use super::memory::{GpuMemoryReport, image_bytes};
use super::source::RawFrameHolder;
use super::timing::pass_durations;
use super::viewfinder::{
    AWB_STATISTICS_PART_LABEL, IMAGE_PART_LABEL, PASS_LOG_CAPACITY_FRAMES, ViewfinderCounters,
    ViewfinderSaturationConfig, awb_statistics_words, check_source_size,
};
use crate::quality::{MosaicStageSlot, StreamGeneration};
use crate::viewfinder::{
    FrontPassAwbMode, IspStage, ViewfinderCleanedFrame, ViewfinderFrontFrame, ViewfinderFrontPass,
    ViewfinderFrontPassConfig, ViewfinderGeometry, ViewfinderIsp,
};

const FRONT_TIMESTAMP_END: [&str; 1] = ["front-end"];
const ISP_TIMESTAMP_END: [&str; 1] = ["isp-end"];
const PASS_LABELS: [&str; 2] = ["front_pass", "isp-end"];
const WARMUP_SLOT: usize = 0;
const WORKLOAD_STREAM: StreamGeneration = StreamGeneration(1);

/// Продуктовый разделённый видоискатель со статистикой AWB каждый N-й кадр (по умолчанию каждый 4-й).
pub struct ProductSplitViewfinderSaturation {
    // Поля уничтожаются сверху вниз: проходы завершают работу раньше кадра RAW.
    isp: ViewfinderIsp,
    front: ViewfinderFrontPass,
    params: IspParams,
    geometry: ViewfinderGeometry,
    config: ViewfinderSaturationConfig,
    source: MosaicSource,
    _holder: Box<dyn RawFrameHolder>,
    context: GpuContext,
    times: PassTimeLog,
    counters: ViewfinderCounters,
    last_awb_statistics: Option<AwbStatistics>,
    failure: FirstFailure,
}

impl ProductSplitViewfinderSaturation {
    /// Создаёт работу на синтетическом RAW10 `config.frame_size` и прогревает пайплайны до окна замера.
    pub fn new_synthetic(
        context: &GpuContext,
        config: ViewfinderSaturationConfig,
        params: IspParams,
    ) -> Result<Self, SaturationWorkError> {
        config.validate()?;
        let frame = super::scene::synthesize_raw10(config.frame_size, config.content, config.raw10_row_padding_bytes)?;
        let holder = super::source::synthetic_raw10_holder(context, &frame)?;
        let source = holder.source();
        check_source_size(&source, config.frame_size)?;
        let valid_area = PixelRect {
            left: 0,
            top: 0,
            size: config.frame_size,
        };
        let geometry = ViewfinderGeometry::from_crop(valid_area, &config.crop, config.sensor_orientation)?;
        let front_config = ViewfinderFrontPassConfig {
            frame_slots: config.isp.frame_slots,
            awb_statistics: config.isp.awb_statistics,
            lens_shading_map: config.isp.lens_shading_map,
            largest_mosaic: config.isp.largest_mosaic,
            ..ViewfinderFrontPassConfig::default()
        };
        let mut work = Self {
            isp: ViewfinderIsp::new(context, &config.isp)?,
            front: ViewfinderFrontPass::new(context, &front_config)?,
            params,
            geometry,
            config,
            source,
            _holder: holder,
            context: context.clone(),
            times: PassTimeLog::new(&PASS_LABELS, PASS_LOG_CAPACITY_FRAMES),
            counters: ViewfinderCounters::default(),
            last_awb_statistics: None,
            failure: FirstFailure::default(),
        };
        work.warm_up()?;
        Ok(work)
    }

    fn warm_up(&mut self) -> Result<(), SaturationWorkError> {
        // Прогрев делает вариант «из очищенной мозаики», плоскость и изображение выхода до старта окна замера.
        let mut modes = vec![FrontPassAwbMode::Compute];
        if self.config.awb_statistics_every_n_frames > 1 {
            modes.push(FrontPassAwbMode::Skip);
        }
        for awb_mode in modes {
            let mut recorded = Ok(());
            let context = self.context.clone();
            run_blocking(&context, |command_buffer| {
                recorded = record_split_frame(
                    &context,
                    &mut self.front,
                    &mut self.isp,
                    command_buffer,
                    &self.source,
                    &self.params,
                    self.geometry,
                    &self.config,
                    awb_mode,
                    WARMUP_SLOT,
                    0,
                );
                recorded.as_ref().map_err(SaturationWorkError::to_gpu_error).map(|_| ())
            })
            .map_err(|gpu| match std::mem::replace(&mut recorded, Ok(())) {
                Err(typed) => typed,
                Ok(()) => SaturationWorkError::Gpu(gpu),
            })?;
            let front = self.front.collect(WARMUP_SLOT);
            let isp = self.isp.collect(WARMUP_SLOT);
            front?;
            isp?;
        }
        Ok(())
    }

    /// Число слотов кадров.
    pub fn slots(&self) -> usize {
        self.isp.frame_slots()
    }

    /// ISP (для чтения счётчиков вариантов).
    pub fn isp(&self) -> &ViewfinderIsp {
        &self.isp
    }

    /// Счётчики работы за окно замера (прогрев не входит).
    pub fn counters(&self) -> ViewfinderCounters {
        self.counters
    }

    /// Итоги времени по двум проходам (`front_pass`, `isp-end`).
    pub fn pass_times(&self) -> PassTimeSummary {
        self.times.summary()
    }

    /// Первая ошибка внутри `record_frame`/`release_slot_after_fence`.
    pub fn take_failure(&mut self) -> Option<SaturationWorkError> {
        self.failure.take()
    }

    /// Память GPU работы: кадр RAW, активная плоскость переднего прохода и картинка видоискателя.
    pub fn gpu_memory(&self) -> GpuMemoryReport {
        let mut report = GpuMemoryReport::default();
        let size = self.config.frame_size;
        let row_stride = u64::from(size.width / 4 * 5 + self.config.raw10_row_padding_bytes);
        report.push("raw_frames", row_stride * u64::from(size.height));
        report.push("normalized_plane", self.front.plane_memory_bytes());
        if let Some(image) = self.isp.image() {
            let capacity = image.extent();
            report.push(
                "viewfinder_image",
                image_bytes(capacity.width, capacity.height, image.format()),
            );
        }
        report
    }

    /// Пиксели последнего кадра для сравнения пар.
    pub fn output_pixels(&self) -> Result<OutputPixels, SaturationWorkError> {
        let image = self.isp.image().ok_or_else(|| SaturationWorkError::EmptyFrame {
            what: "картинка разделённого видоискателя ещё не создана".to_owned(),
        })?;
        Ok(read_storage_image_pixels(
            image.storage_image(),
            image.current_use(),
            image.content_extent(),
        )?)
    }

    /// Дайджест последнего кадра: картинка и статистика AWB последнего кадра со статистикой.
    pub fn output_digest(&self) -> Result<WorkloadDigest, SaturationWorkError> {
        let image = self.isp.image().ok_or_else(|| SaturationWorkError::EmptyFrame {
            what: "картинка разделённого видоискателя ещё не создана".to_owned(),
        })?;
        let digest = digest_storage_image(image.storage_image(), image.current_use(), image.content_extent())?;
        let mut parts = vec![DigestPart {
            label: IMAGE_PART_LABEL,
            digest,
        }];
        if let Some(statistics) = &self.last_awb_statistics {
            parts.push(DigestPart {
                label: AWB_STATISTICS_PART_LABEL,
                digest: digest_counts(&awb_statistics_words(statistics)),
            });
        }
        Ok(WorkloadDigest::from_parts(parts))
    }

    fn record_inner(&mut self, recording: FrameRecording) -> Result<(), SaturationWorkError> {
        let slot = recording.slot().index();
        let slots = self.slots();
        if slot >= slots {
            return Err(SaturationWorkError::SlotOutOfRange { slot, slots });
        }
        let frame_index = recording.frame_index();
        let statistics_due =
            self.config.stages.contains(IspStage::AwbStatistics) && self.config.statistics_due(frame_index);
        let awb_mode = if statistics_due {
            FrontPassAwbMode::Compute
        } else {
            FrontPassAwbMode::Skip
        };
        record_split_frame(
            &self.context,
            &mut self.front,
            &mut self.isp,
            recording.command_buffer(),
            &self.source,
            &self.params,
            self.geometry,
            &self.config,
            awb_mode,
            slot,
            frame_index,
        )?;
        self.counters.frames_recorded += 1;
        if statistics_due {
            self.counters.statistics_recorded += 1;
        }
        self.counters.last_frame_had_statistics = Some(statistics_due);
        Ok(())
    }

    fn release_inner(&mut self, slot: SlotId) -> Result<(), SaturationWorkError> {
        let front_result = self.front.collect(slot.index());
        let isp_result = self.isp.collect(slot.index());
        let front = front_result?;
        let isp = isp_result?;
        self.counters.frames_released += 1;
        if let Some(statistics) = front.awb_statistics {
            self.counters.statistics_collected += 1;
            self.last_awb_statistics = Some(statistics);
        }
        match (
            pass_durations(&front.front_gpu_time, &FRONT_TIMESTAMP_END),
            pass_durations(&isp.isp_gpu_time, &ISP_TIMESTAMP_END),
        ) {
            (Some(front_dur), Some(isp_dur)) => {
                self.times.record_frame(&[front_dur[0], isp_dur[0]]);
            }
            _ => self.times.record_unmeasured_frame(),
        }
        Ok(())
    }
}

impl SaturationWorkload for ProductSplitViewfinderSaturation {
    fn record_frame(&mut self, recording: FrameRecording) -> Result<(), GpuError> {
        self.record_inner(recording).map_err(|error| self.failure.note(error))
    }

    fn release_slot_after_fence(&mut self, slot: SlotId) {
        if let Err(error) = self.release_inner(slot) {
            self.failure.note(error);
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "независимые входы одного кадра без лишней обёртки"
)]
fn record_split_frame(
    context: &GpuContext,
    front: &mut ViewfinderFrontPass,
    isp: &mut ViewfinderIsp,
    command_buffer: ash::vk::CommandBuffer,
    source: &MosaicSource,
    params: &IspParams,
    geometry: ViewfinderGeometry,
    config: &ViewfinderSaturationConfig,
    awb_mode: FrontPassAwbMode,
    slot: usize,
    frame_index: u64,
) -> Result<(), SaturationWorkError> {
    source.record_acquire_for(context, command_buffer, ConsumerStage::Compute);
    let result: Result<(), SaturationWorkError> = (|| {
        let mosaic = front.record_with_mosaic_stage(
            command_buffer,
            &ViewfinderFrontFrame {
                source,
                params,
                geometry,
                awb_mode,
                frame_slot: slot,
                stream: WORKLOAD_STREAM,
                sequence: frame_index,
            },
            MosaicStageSlot::Empty,
        )?;
        isp.record_from_cleaned_mosaic(
            command_buffer,
            &ViewfinderCleanedFrame {
                mosaic,
                expected_stream: WORKLOAD_STREAM,
                params,
                geometry,
                display_color_space: config.display,
                stages: config.stages.without(IspStage::AwbStatistics),
                frame: BackdropFrameNumber(frame_index + 1),
                frame_slot: slot,
                reader: config.reader,
            },
        )?;
        Ok(())
    })();
    source.record_release_for(context, command_buffer, ConsumerStage::Compute);
    result
}
