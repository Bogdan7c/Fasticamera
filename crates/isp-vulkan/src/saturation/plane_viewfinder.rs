//! [`PlaneViewfinderSaturation`] — видоискатель через нормированную плоскость под стендом насыщения (план `denoise`,
//! сессия 05, шаг 0 «налог разреза», пакет G1).
//!
//! # Чему соответствует
//! Один кадр работы — то, что будет у продукта после разреза уровней (сессия 08): приём кадра камеры для compute →
//! передний проход ([`NormalizedPlaneFrontPass`]: RAW → нормированная плоскость над всей полезной областью) →
//! [необязательная стадия над плоскостью] → видоискатель из плоскости ([`ViewfinderIsp::record_from_plane`]) → возврат
//! кадра. Сравнивается со слитым проходом без статистики AWB (`ViewfinderSaturation`, вариант `AwbNever`): разница цен
//! и есть налог разреза (лишняя запись и чтение плоскости 4096×3072 f32 = 48 МиБ туда и обратно).
//!
//! # Чем отличается от слитого прохода
//! * Статистики AWB нет (плоскость её не умеет, см. `viewfinder::plane_source`) — поэтому эталон пары тоже без неё.
//! * Виньетирование — «по отсчёту», а не «по центру ячейки» (решение 174): картинка отличается от слитой на доли
//!   разряда 10 бит (там, где карта виньетирования не плоская).
//!
//! # Проходы в журнале времён
//! `front_pass` (уровни, своими метками времени), `mosaic_stage` (только со стадией; метка ставится в начале стадии
//! обёрткой [`StageStartTimestamp`], передний проход не тронут), `isp-end` (видоискатель, его метки).
//!
//! # Стадия и отпечаток
//! Без стадии — один кадр по кругу и отпечаток последнего кадра окна (как у слитого прохода). Со стадией — серия
//! кадров ([`BenchFrames::Sequence`]) и детерминированный отпечаток ([`DigestRecipe::DeterministicTail`]):
//! [`PlaneViewfinderSaturation::replay_for_digest_blocking`] после окна сбрасывает стадию и гонит ровно K кадров.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampStage};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::{MosaicSource, ValidArea};
use gpu_vulkan::saturation::{
    DigestPart, FrameRecording, OutputPixels, PassTimeLog, PassTimeSummary, SaturationWorkload, SlotId, WorkloadDigest,
    digest_storage_image, read_storage_image_pixels,
};
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::params::IspParams;

use super::bench_stage::{HostedStage, StageStartTimestamp};
use super::blocking::run_blocking;
use super::error::{FirstFailure, SaturationWorkError};
use super::frames::{BenchFrames, DIGEST_STREAM, DigestRecipe, FrameSet, WINDOW_STREAM, check_stage_frames};
use super::memory::{GpuMemoryReport, image_bytes};
use super::timing::pass_durations;
use super::viewfinder::{IMAGE_PART_LABEL, PASS_LOG_CAPACITY_FRAMES, ViewfinderSaturationConfig};
use crate::normalized_plane::NormalizedMosaicPlane;
use crate::quality::{
    MosaicStageAccess, MosaicStageSlot, NeighbourStagePlanes, NormalizedPlaneFrontInput, NormalizedPlaneFrontPass,
    NormalizedPlaneFrontPassConfig, StreamGeneration,
};
use crate::viewfinder::{
    IspStage, IspStageSet, ViewfinderGeometry, ViewfinderImage, ViewfinderIsp, ViewfinderIspConfig,
    ViewfinderPlaneFrame,
};

/// Метки точек времени работы (передний проход и стадия; видоискатель меряет себя сам).
const POINT_START: usize = 0;
const POINT_FRONT_DONE: usize = 1;
const POINT_STAGE_DONE: usize = 2;
const POINTS_WITHOUT_STAGE: [&str; 2] = ["plane-start", FRONT_PASS_LABEL];
const POINTS_WITH_STAGE: [&str; 3] = ["plane-start", FRONT_PASS_LABEL, STAGE_PASS_LABEL];
/// Проход «передний проход» в журнале времён.
pub const FRONT_PASS_LABEL: &str = "front_pass";
/// Проход стадии над плоскостью (та же метка, что у шва цепочки V4 — `HeadroomPass::MosaicStage`).
pub const STAGE_PASS_LABEL: &str = "mosaic_stage";
/// Проход видоискателя из плоскости (метка самого `ViewfinderIsp`).
const ISP_PASS_LABELS: [&str; 1] = ["isp-end"];
/// Слот прогрева и кадров отпечатка.
const BLOCKING_SLOT: usize = 0;

/// Настройки работы. `Default` = продукт (кадр 4096×3072, стадии видоискателя без статистики AWB).
#[derive(Debug, Clone, Copy)]
pub struct PlaneViewfinderSaturationConfig {
    /// Размер кадра RAW10 (= полезная область = плоскость).
    pub frame_size: PixelSize,
    /// Кадрирование видоискателя.
    pub crop: ViewfinderCrop,
    /// Ориентация сенсора.
    pub sensor_orientation: SensorOrientation,
    /// Цель показа.
    pub display: DisplayColorSpace,
    /// Стадии видоискателя: без `AwbStatistics`, с уровнями, виньетированием и балансом (их делает передний проход).
    pub stages: IspStageSet,
    /// Конфиг ISP видоискателя (слоты, формат выхода, прогрев вариантов).
    pub isp: ViewfinderIspConfig,
    /// Кто читает картинку после ISP.
    pub reader: ConsumerStage,
    /// Паддинг конца строки RAW10, байты.
    pub raw10_row_padding_bytes: u32,
    /// Содержимое кадра при [`BenchFrames::RepeatedContent`] (у серии сцена — своя, в `SequenceConfig`).
    pub content: super::scene::SceneContent,
    /// Кадры RAW (один по кругу или серия).
    pub frames: BenchFrames,
    /// Как снимается отпечаток.
    pub digest: DigestRecipe,
}

impl Default for PlaneViewfinderSaturationConfig {
    fn default() -> Self {
        Self::matching(&ViewfinderSaturationConfig::default())
    }
}

impl PlaneViewfinderSaturationConfig {
    /// Те же кадр, геометрия, цель, ISP и сцена, что у слитого прохода `fused` (пара «плоскость → слитый» сравнивает
    /// только путь, а не настройки); стадии — те же без статистики AWB. Один кадр по кругу, отпечаток последнего кадра.
    pub fn matching(fused: &ViewfinderSaturationConfig) -> Self {
        Self {
            frame_size: fused.frame_size,
            crop: fused.crop,
            sensor_orientation: fused.sensor_orientation,
            display: fused.display,
            stages: fused.stages.without(IspStage::AwbStatistics),
            isp: fused.isp,
            reader: fused.reader,
            raw10_row_padding_bytes: fused.raw10_row_padding_bytes,
            content: fused.content,
            frames: BenchFrames::RepeatedContent,
            digest: DigestRecipe::LastWindowFrame,
        }
    }

    /// Проверка без GPU (стадия — есть ли она: от этого зависят требования к кадрам и отпечатку).
    pub fn validate(&self, stage_present: bool) -> Result<(), SaturationWorkError> {
        super::scene::check_raw10_size(self.frame_size)?;
        if self.stages.contains(IspStage::AwbStatistics) {
            return Err(SaturationWorkError::invalid_config(
                "видоискатель из плоскости не считает статистику AWB: уберите IspStage::AwbStatistics",
            ));
        }
        self.isp.validate()?;
        check_stage_frames(stage_present, &self.frames, self.digest)
    }

    fn front_pass_config(&self, stage_access: Option<MosaicStageAccess>) -> NormalizedPlaneFrontPassConfig {
        NormalizedPlaneFrontPassConfig {
            frame_slots: self.isp.frame_slots,
            // Запасные плоскости — только стадии «чтение соседей» (2 × 48 МиБ на кадре 4096×3072).
            neighbour_stage_planes: match stage_access {
                Some(MosaicStageAccess::ReadNeighbours) => NeighbourStagePlanes::Reserved,
                Some(MosaicStageAccess::InPlace) | None => NeighbourStagePlanes::NotReserved,
            },
            ..NormalizedPlaneFrontPassConfig::default()
        }
    }
}

/// Счётчики работы.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlaneViewfinderCounters {
    /// Кадров записано в окне стенда (прогрев конструктора и кадры отпечатка не входят).
    pub frames_recorded: u64,
    /// Кадров освобождено после fence (то же).
    pub frames_released: u64,
    /// Кадров отпечатка прогнано (`replay_for_digest_blocking`).
    pub digest_frames: u64,
}

/// Писать ли кадр в журнал времён и счётчики окна.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameAccounting {
    /// Кадр окна стенда.
    Window,
    /// Кадр вне окна (прогрев, отпечаток): цену не трогает.
    OutsideWindow,
}

/// Работа «видоискатель через плоскость» (см. модуль).
pub struct PlaneViewfinderSaturation {
    // Порядок полей = порядок уничтожения: проходы и стадия раньше кадров RAW.
    isp: ViewfinderIsp,
    front: NormalizedPlaneFrontPass,
    stage: HostedStage,
    timestamps: GpuTimestamps,
    params: IspParams,
    geometry: ViewfinderGeometry,
    config: PlaneViewfinderSaturationConfig,
    frames: FrameSet,
    context: GpuContext,
    times: PassTimeLog,
    front_labels: Vec<&'static str>,
    counters: PlaneViewfinderCounters,
    failure: FirstFailure,
}

impl PlaneViewfinderSaturation {
    /// Создаёт работу на синтетических кадрах `config.frames` и прогревает пайплайны блокирующим кадром (в окне
    /// замера ничего не создаётся). Стадию вызывающий создаёт целиком заранее.
    pub fn new_synthetic(
        context: &GpuContext,
        config: PlaneViewfinderSaturationConfig,
        params: IspParams,
        stage: HostedStage,
    ) -> Result<Self, SaturationWorkError> {
        config.validate(stage.is_present())?;
        let frames = FrameSet::synthesize(
            context,
            &config.frames,
            config.content,
            config.frame_size,
            config.raw10_row_padding_bytes,
        )?;
        for source in frames.sources() {
            super::viewfinder::check_source_size(source, config.frame_size)?;
        }
        let valid_area = PixelRect {
            left: 0,
            top: 0,
            size: config.frame_size,
        };
        let geometry = ViewfinderGeometry::from_crop(valid_area, &config.crop, config.sensor_orientation)?;
        let extent = vk::Extent2D {
            width: config.frame_size.width,
            height: config.frame_size.height,
        };
        let front = NormalizedPlaneFrontPass::new(context, extent, &config.front_pass_config(stage.access()))?;
        let points: &[&'static str] = if stage.is_present() {
            &POINTS_WITH_STAGE
        } else {
            &POINTS_WITHOUT_STAGE
        };
        let front_labels: Vec<&'static str> = points[1..].to_vec();
        let pass_labels: Vec<&'static str> = front_labels.iter().copied().chain(ISP_PASS_LABELS).collect();
        let mut work = Self {
            isp: ViewfinderIsp::new(context, &config.isp)?,
            front,
            timestamps: GpuTimestamps::new(context, config.isp.frame_slots, points)?,
            stage,
            params,
            geometry,
            config,
            frames,
            context: context.clone(),
            times: PassTimeLog::new(&pass_labels, PASS_LOG_CAPACITY_FRAMES),
            front_labels,
            counters: PlaneViewfinderCounters::default(),
            failure: FirstFailure::default(),
        };
        // Прогрев: вариант видоискателя «из плоскости» и картинка выхода создаются здесь, а не в окне.
        work.blocking_frame(0, WINDOW_STREAM)?;
        work.stage.reset_for_digest();
        Ok(work)
    }

    /// Сколько слотов кадров у работы.
    pub fn slots(&self) -> usize {
        self.isp.frame_slots()
    }

    /// Настройки.
    pub fn config(&self) -> &PlaneViewfinderSaturationConfig {
        &self.config
    }

    /// Счётчики.
    pub fn counters(&self) -> PlaneViewfinderCounters {
        self.counters
    }

    /// Метки проходов журнала в порядке записи.
    pub fn pass_labels(&self) -> Vec<&'static str> {
        self.front_labels.iter().copied().chain(ISP_PASS_LABELS).collect()
    }

    /// Итог по проходам.
    pub fn pass_times(&self) -> PassTimeSummary {
        self.times.summary()
    }

    /// Обнуляет журнал времён и счётчики.
    pub fn reset_statistics(&mut self) {
        self.times.clear();
        self.counters = PlaneViewfinderCounters::default();
    }

    /// Первая ошибка, случившаяся внутри `record_frame`/`release_slot_after_fence`.
    pub fn take_failure(&mut self) -> Option<SaturationWorkError> {
        self.failure.take()
    }

    /// ISP (чтение: счётчики вариантов пайплайна).
    pub fn isp(&self) -> &ViewfinderIsp {
        &self.isp
    }

    /// Картинка видоискателя последнего записанного кадра.
    pub fn image(&self) -> Option<&ViewfinderImage> {
        self.isp.image()
    }

    /// Память GPU работы по долям (см. `memory`): кадры RAW, плоскость, запасные плоскости, картинка, стадия.
    pub fn gpu_memory(&self) -> GpuMemoryReport {
        let mut report = GpuMemoryReport::default();
        let extent = self.front.extent();
        let plane = NormalizedMosaicPlane::bytes_for(extent);
        report.push("raw_frames", self.frames.gpu_bytes());
        report.push("normalized_plane", plane);
        let reserved = match self
            .config
            .front_pass_config(self.stage.access())
            .neighbour_stage_planes
        {
            NeighbourStagePlanes::Reserved => 2 * plane,
            NeighbourStagePlanes::NotReserved => 0,
        };
        report.push("neighbour_planes", reserved);
        if let Some(image) = self.isp.image() {
            let capacity = image.extent();
            report.push(
                "viewfinder_image",
                image_bytes(capacity.width, capacity.height, image.format()),
            );
        }
        report.push("stage", self.stage.memory_bytes());
        report
    }

    /// Команды одного кадра: приём RAW → передний проход [→ стадия] → видоискатель из плоскости → возврат RAW.
    fn record_commands(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        frame_index: u64,
        stream: StreamGeneration,
    ) -> Result<(), SaturationWorkError> {
        let slots = self.slots();
        if slot >= slots {
            return Err(SaturationWorkError::SlotOutOfRange { slot, slots });
        }
        if let Some(facts) = self.frames.facts_for(frame_index, stream) {
            self.stage.prepare_frame(&facts)?;
        }
        let source = self.frames.source_for(frame_index);
        self.timestamps.record_reset(command_buffer, slot)?;
        self.timestamps
            .record_point(command_buffer, slot, POINT_START, TimestampStage::AllCommandsDone)?;
        source.record_acquire_for(&self.context, command_buffer, ConsumerStage::Compute);
        let recorded = self.record_passes(command_buffer, slot, frame_index, stream, &source);
        // Возврат кадра записан всегда (как в продукте).
        source.record_release_for(&self.context, command_buffer, ConsumerStage::Compute);
        recorded
    }

    fn record_passes(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        frame_index: u64,
        stream: StreamGeneration,
        source: &MosaicSource,
    ) -> Result<(), SaturationWorkError> {
        let input = NormalizedPlaneFrontInput {
            source,
            params: &self.params,
            valid_area: ValidArea {
                left: 0,
                top: 0,
                width: self.config.frame_size.width,
                height: self.config.frame_size.height,
            },
            stream,
            sequence: frame_index,
        };
        let plane = match &mut self.stage {
            HostedStage::NoStage => {
                let plane = self.front.record(command_buffer, slot, &input)?;
                self.timestamps.record_point(
                    command_buffer,
                    slot,
                    POINT_FRONT_DONE,
                    TimestampStage::ComputeShaderDone,
                )?;
                plane
            }
            HostedStage::Stage(stage) => {
                let mut timed = StageStartTimestamp {
                    stage: stage.as_mut(),
                    timestamps: &mut self.timestamps,
                    point: POINT_FRONT_DONE,
                };
                let plane = self.front.record_with_mosaic_stage(
                    command_buffer,
                    slot,
                    &input,
                    MosaicStageSlot::Stage(&mut timed),
                )?;
                self.timestamps.record_point(
                    command_buffer,
                    slot,
                    POINT_STAGE_DONE,
                    TimestampStage::ComputeShaderDone,
                )?;
                plane
            }
        };
        self.isp.record_from_plane(
            command_buffer,
            &ViewfinderPlaneFrame {
                plane,
                params: &self.params,
                geometry: self.geometry,
                display_color_space: self.config.display,
                stages: self.config.stages,
                frame: BackdropFrameNumber(frame_index + 1),
                frame_slot: slot,
                reader: self.config.reader,
            },
        )?;
        Ok(())
    }

    /// Освобождение слота: передний проход, стадия, видоискатель, метки. Все шаги выполняются, первая ошибка — итог.
    fn release(&mut self, slot: usize, accounting: FrameAccounting) -> Result<(), SaturationWorkError> {
        let front = self.front.release_slot_after_fence(slot);
        let stage = self.stage.release_slot_after_fence(slot);
        let report = self.isp.collect(slot);
        let own = self.timestamps.try_collect(slot);
        front?;
        stage?;
        let report = report?;
        let own = own?;
        if accounting == FrameAccounting::Window {
            self.counters.frames_released += 1;
            match (
                pass_durations(&own, &self.front_labels),
                pass_durations(&report.isp_gpu_time, &ISP_PASS_LABELS),
            ) {
                (Some(front), Some(isp)) => {
                    let durations: Vec<_> = front.into_iter().chain(isp).collect();
                    self.times.record_frame(&durations);
                }
                _ => self.times.record_unmeasured_frame(),
            }
        }
        Ok(())
    }

    /// Один блокирующий кадр на слоте прогрева (вне окна): запись, отправка, ожидание, освобождение слота.
    fn blocking_frame(&mut self, frame_index: u64, stream: StreamGeneration) -> Result<(), SaturationWorkError> {
        let mut recorded: Result<(), SaturationWorkError> = Ok(());
        let context = self.context.clone();
        run_blocking(&context, |command_buffer| {
            recorded = self.record_commands(command_buffer, BLOCKING_SLOT, frame_index, stream);
            recorded.as_ref().map_err(SaturationWorkError::to_gpu_error).map(|_| ())
        })
        .map_err(|error| match std::mem::replace(&mut recorded, Ok(())) {
            Err(typed) => typed,
            Ok(()) => SaturationWorkError::Gpu(error),
        })?;
        self.release(BLOCKING_SLOT, FrameAccounting::OutsideWindow)
    }

    /// Кадры отпечатка после окна (см. модуль). У [`DigestRecipe::LastWindowFrame`] — ничего. Звать после конца прогона
    /// стенда (все его кадры завершены и освобождены): ждёт GPU, сбрасывает стадию, гонит K кадров с кадра 0 серии на
    /// новом потоке. Журнал времён и счётчики окна не трогает.
    pub fn replay_for_digest_blocking(&mut self) -> Result<(), SaturationWorkError> {
        let DigestRecipe::DeterministicTail { frames } = self.config.digest else {
            return Ok(());
        };
        self.context.wait_idle()?;
        self.stage.reset_for_digest();
        for frame_index in 0..u64::from(frames) {
            self.blocking_frame(frame_index, DIGEST_STREAM)?;
            self.counters.digest_frames += 1;
        }
        Ok(())
    }

    /// Байты картинки последнего записанного кадра для пар «эталон и вариант». Звать после прогона и `wait_idle`
    /// (и после [`Self::replay_for_digest_blocking`], если отпечаток детерминированный).
    pub fn output_pixels(&self) -> Result<OutputPixels, SaturationWorkError> {
        let image = self.existing_image()?;
        Ok(read_storage_image_pixels(
            image.storage_image(),
            image.current_use(),
            image.content_extent(),
        )?)
    }

    /// Отпечаток: картинка последнего кадра (`image`) и части стадии. Когда звать — как [`Self::output_pixels`].
    pub fn output_digest(&self) -> Result<WorkloadDigest, SaturationWorkError> {
        let image = self.existing_image()?;
        let digest = digest_storage_image(image.storage_image(), image.current_use(), image.content_extent())?;
        let mut parts = vec![DigestPart {
            label: IMAGE_PART_LABEL,
            digest,
        }];
        parts.extend(self.stage.digest_parts()?);
        Ok(WorkloadDigest::from_parts(parts))
    }

    fn existing_image(&self) -> Result<&ViewfinderImage, SaturationWorkError> {
        self.isp.image().ok_or_else(|| SaturationWorkError::EmptyFrame {
            what: "картинка видоискателя из плоскости ещё не создана".to_owned(),
        })
    }
}

impl SaturationWorkload for PlaneViewfinderSaturation {
    fn record_frame(&mut self, recording: FrameRecording) -> Result<(), GpuError> {
        let result = self.record_commands(
            recording.command_buffer(),
            recording.slot().index(),
            recording.frame_index(),
            WINDOW_STREAM,
        );
        match result {
            Ok(()) => {
                self.counters.frames_recorded += 1;
                Ok(())
            }
            Err(error) => Err(self.failure.note(error)),
        }
    }

    fn release_slot_after_fence(&mut self, slot: SlotId) {
        if let Err(error) = self.release(slot.index(), FrameAccounting::Window) {
            // Контракт стенда не принимает ошибку из этого метода: запоминаем для `take_failure`.
            self.failure.note(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_config_takes_the_fused_settings_without_awb_statistics() {
        let fused = ViewfinderSaturationConfig::default();
        let plane = PlaneViewfinderSaturationConfig::matching(&fused);
        assert_eq!(plane.frame_size, fused.frame_size);
        assert_eq!(plane.stages, fused.stages.without(IspStage::AwbStatistics));
        assert_eq!(
            (plane.frames, plane.content),
            (BenchFrames::RepeatedContent, fused.content)
        );
        assert_eq!(plane.digest, DigestRecipe::LastWindowFrame);
        assert!(plane.validate(false).is_ok());
    }

    #[test]
    fn statistics_stage_and_stage_on_a_repeated_frame_are_config_errors() {
        let with_statistics = PlaneViewfinderSaturationConfig {
            stages: IspStageSet::ALL,
            ..PlaneViewfinderSaturationConfig::default()
        };
        assert!(matches!(
            with_statistics.validate(false),
            Err(SaturationWorkError::InvalidConfig { .. })
        ));
        // Стадия на одном кадре по кругу — вырождена; со стадией нужен ещё и детерминированный отпечаток.
        let repeated = PlaneViewfinderSaturationConfig::default();
        assert!(repeated.validate(true).is_err());
        let sequence_without_tail = PlaneViewfinderSaturationConfig {
            frames: BenchFrames::Sequence(super::super::sequence::SequenceConfig::default()),
            ..repeated
        };
        assert!(sequence_without_tail.validate(true).is_err());
        let staged = PlaneViewfinderSaturationConfig {
            digest: DigestRecipe::DEFAULT_TAIL,
            ..sequence_without_tail
        };
        assert!(staged.validate(true).is_ok());
    }
}
