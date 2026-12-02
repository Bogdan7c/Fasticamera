//! [`HeadroomSaturation`] — цепочка стенда V4 (`VideoHeadroomWorkload`) под стендом насыщения.
//!
//! # Чему соответствует
//! Один кадр работы = один кадр бенча «запас под видео» (`render-loop/.../headroom_bench.rs`): приём RAW для
//! compute → `VideoHeadroomWorkload::record` (уровни → 8 проходов Menon 2007 → [шумодав] → вывод) → возврат RAW.
//! Приёмник кадра — `OffscreenFrameSink` (картинка на слот). Это цена будущего видео-ISP на кадре 4096×2304.
//!
//! # Откуда умолчания
//! * кадр 4096×2304 (16:9, основная камера на 60 к/с) — `VideoHeadroomWorkload::new` («на телефоне — 4096×2304»);
//! * цепочка — `VideoHeadroomConfig::default()`, то же умолчание, что у стенда V4 в видоискателе (2 слота, рабочая
//!   группа 128×2, формат вывода 10 бит UNORM, временной шумодав ВЫКЛЮЧЕН — решение владельца 169: прототип шумодава
//!   не входит в цену по умолчанию); прототип включается [`HeadroomSaturationConfig::with_temporal_denoise_reference`]
//!   только «справочно».
//!
//! # Приёмник и публикация
//! Описание приёмника — `VideoHeadroomConfig::frame_sink_desc` (читатель — compute), как у стенда в видоискателе:
//! барьеры кадра те же, значит, и кадр тот же. До 04a здесь стоял читатель `Fragment` (цифры 16a/16b сняты с ним).
//! `FrameSink::after_submit` вызывается из `release_slot_after_fence`: стенд владеет отправкой, а у
//! `OffscreenFrameSink` это только учёт публикации (семафоров нет), поэтому порядок безопасен.
//!
//! # Стадия над мозаикой (пакет G1 сессии `denoise` 05)
//! [`HeadroomSaturation::new_synthetic_with_stage`] ставит стадию-кандидата в шов V4 (уровни → стадия → Menon,
//! `VideoHeadroomWorkload::record_with_mosaic_stage`): в журнале появляется проход `mosaic_stage`, слот стадии
//! освобождается рядом со своим (`collect`). Стадия требует серию кадров и детерминированный отпечаток
//! ([`super::frames`]); после окна [`HeadroomSaturation::replay_for_digest_blocking`] сбрасывает стадию и гонит K кадров.
//! Без стадии ([`HostedStage::NoStage`], умолчание) команды, кадр и отпечаток — прежние.

use camera_contract::geometry::PixelSize;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::frame_sink::{FrameSink, FrameSinkPublish, OffscreenFrameSink, OffscreenFrameSinkDesc};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use gpu_vulkan::saturation::{
    FrameRecording, OutputPixels, PassTimeLog, PassTimeSummary, SaturationWorkload, SlotId, WorkloadDigest,
    digest_storage_image, read_storage_image_pixels,
};
use isp_model::params::IspParams;
use std::time::Duration;

use super::bench_stage::HostedStage;
use super::blocking::run_blocking;
use super::error::{FirstFailure, SaturationWorkError};
use super::frames::{BenchFrames, DIGEST_STREAM, DigestRecipe, FrameSet, WINDOW_STREAM, check_stage_frames};
use super::memory::{GpuMemoryReport, image_bytes};
use super::scene::{SceneContent, check_raw10_size};
use super::source::RawFrameHolder;
use super::viewfinder::{PASS_LOG_CAPACITY_FRAMES, check_source_size};
use crate::quality::{
    HeadroomPass, HeadroomRecordOutcome, HeadroomTimingCollect, MosaicStageSlot, StreamGeneration, VideoFrameInput,
    VideoHeadroomConfig, VideoHeadroomWorkload,
};

/// Кадр бенча V4: основная камера 16:9 на 60 к/с.
pub const HEADROOM_FRAME_SIZE: PixelSize = PixelSize::new(4096, 2304);
/// Длительность кадра при 60 к/с, нс: метка времени кадра для приёмника (`FrameSinkStamp`).
const FRAME_PERIOD_NS_AT_60_FPS: u64 = 16_666_667;

/// Настройки работы «стенд V4».
#[derive(Debug, Clone, Copy)]
pub struct HeadroomSaturationConfig {
    /// Размер кадра (RAW10): ширина кратна 4, высота кратна 2.
    pub frame_size: PixelSize,
    /// Настройки стенда V4 (по умолчанию — `VideoHeadroomConfig::default()`, общее с видоискателем, без шумодава).
    pub headroom: VideoHeadroomConfig,
    /// Содержимое синтетического кадра.
    pub content: SceneContent,
    /// Паддинг конца строки RAW10, байты.
    pub raw10_row_padding_bytes: u32,
    /// Кадры RAW: один по кругу с `content` (умолчание, как до G1) или серия (строки со стадией).
    pub frames: BenchFrames,
    /// Как снимается отпечаток (умолчание — последний кадр окна, как до G1).
    pub digest: DigestRecipe,
}

impl Default for HeadroomSaturationConfig {
    fn default() -> Self {
        Self {
            frame_size: HEADROOM_FRAME_SIZE,
            headroom: VideoHeadroomConfig::default(),
            content: SceneContent::default(),
            raw10_row_padding_bytes: 0,
            frames: BenchFrames::RepeatedContent,
            digest: DigestRecipe::LastWindowFrame,
        }
    }
}

impl HeadroomSaturationConfig {
    /// Справочный вариант с прототипом временного шумодава (решение 169: не входит в цену по умолчанию).
    #[must_use]
    pub fn with_temporal_denoise_reference(mut self) -> Self {
        self.headroom.temporal_denoise.enabled = true;
        self
    }

    /// Проверка без GPU.
    pub fn validate(&self) -> Result<(), SaturationWorkError> {
        check_raw10_size(self.frame_size)?;
        self.headroom.validate()?;
        Ok(())
    }

    /// Описание приёмника кадра работы: общее со стендом в видоискателе (`VideoHeadroomConfig::frame_sink_desc`).
    pub fn frame_sink_desc(&self) -> OffscreenFrameSinkDesc {
        self.headroom.frame_sink_desc(ash::vk::Extent2D {
            width: self.frame_size.width,
            height: self.frame_size.height,
        })
    }

    /// Метки проходов в порядке записи без стадии над мозаикой: шумодав выключен — проходов 10, включён — 11.
    pub fn pass_labels(&self) -> Vec<&'static str> {
        self.headroom.active_passes().iter().map(|pass| pass.label()).collect()
    }

    /// Метки проходов со стадией над мозаикой (`mosaic_stage` — после уровней, как в `HeadroomPass::ORDER`) или без.
    pub fn pass_labels_for(&self, stage: &HostedStage) -> Vec<&'static str> {
        let active = self.headroom.active_passes();
        HeadroomPass::ORDER
            .into_iter()
            .filter(|pass| active.contains(pass) || (*pass == HeadroomPass::MosaicStage && stage.is_present()))
            .map(|pass| pass.label())
            .collect()
    }
}

/// Счётчики работы.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeadroomCounters {
    /// Кадров записано.
    pub frames_recorded: u64,
    /// Кадров освобождено после fence.
    pub frames_released: u64,
    /// Кадров, опубликованных приёмником (`after_submit` → `Published`).
    pub frames_published: u64,
}

/// Работа «стенд V4» (см. описание модуля).
pub struct HeadroomSaturation {
    // Порядок полей = порядок уничтожения: работа и приёмник раньше источника.
    workload: VideoHeadroomWorkload,
    sink: OffscreenFrameSink,
    stage: HostedStage,
    params: IspParams,
    config: HeadroomSaturationConfig,
    frames: FrameSet,
    context: GpuContext,
    labels: Vec<&'static str>,
    times: PassTimeLog,
    counters: HeadroomCounters,
    /// Слот последнего записанного кадра: из его картинки читают результат в тестах.
    last_recorded_slot: Option<usize>,
    /// Кадров отпечатка прогнано (`replay_for_digest_blocking`).
    digest_frames: u64,
    failure: FirstFailure,
}

/// Писать ли кадр в журнал времён и счётчики окна.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameAccounting {
    /// Кадр окна стенда.
    Window,
    /// Кадр отпечатка после окна: цену не трогает.
    OutsideWindow,
}

/// Слот кадров отпечатка.
const BLOCKING_SLOT: usize = 0;

impl HeadroomSaturation {
    /// Создаёт работу. `params` — параметры `Quality` ([`ProductParamsRecipe::quality`](super::ProductParamsRecipe)).
    pub fn new(
        context: &GpuContext,
        config: HeadroomSaturationConfig,
        params: IspParams,
        holder: Box<dyn RawFrameHolder>,
    ) -> Result<Self, SaturationWorkError> {
        config.validate()?;
        let gpu_bytes = raw10_frame_bytes(&config);
        Self::with_frames(
            context,
            config,
            params,
            FrameSet::single(holder, gpu_bytes),
            HostedStage::NoStage,
        )
    }

    /// Общая часть конструкторов: кадры уже загружены, стадия создана вызывающим.
    fn with_frames(
        context: &GpuContext,
        config: HeadroomSaturationConfig,
        params: IspParams,
        frames: FrameSet,
        stage: HostedStage,
    ) -> Result<Self, SaturationWorkError> {
        check_stage_frames(stage.is_present(), &config.frames, config.digest)?;
        for source in frames.sources() {
            check_source_size(source, config.frame_size)?;
        }
        let extent = ash::vk::Extent2D {
            width: config.frame_size.width,
            height: config.frame_size.height,
        };
        let workload = VideoHeadroomWorkload::new(context, extent, &config.headroom)?;
        let sink = OffscreenFrameSink::new(context, &config.frame_sink_desc())?;
        let labels = config.pass_labels_for(&stage);
        Ok(Self {
            times: PassTimeLog::new(&labels, PASS_LOG_CAPACITY_FRAMES),
            workload,
            sink,
            stage,
            params,
            config,
            frames,
            context: context.clone(),
            labels,
            counters: HeadroomCounters::default(),
            last_recorded_slot: None,
            digest_frames: 0,
            failure: FirstFailure::default(),
        })
    }

    /// Метки проходов, под которые создан журнал.
    pub fn labels(&self) -> &[&'static str] {
        &self.labels
    }

    /// Сколько слотов кадров у работы.
    pub fn slots(&self) -> usize {
        self.config.headroom.frame_slots
    }

    /// Настройки.
    pub fn config(&self) -> &HeadroomSaturationConfig {
        &self.config
    }

    /// Счётчики.
    pub fn counters(&self) -> HeadroomCounters {
        self.counters
    }

    /// Итог по проходам (метки — [`HeadroomSaturationConfig::pass_labels`]).
    pub fn pass_times(&self) -> PassTimeSummary {
        self.times.summary()
    }

    /// Обнуляет журнал времён и счётчики.
    pub fn reset_statistics(&mut self) {
        self.times.clear();
        self.counters = HeadroomCounters::default();
    }

    /// Первая ошибка, случившаяся внутри `record_frame`/`release_slot_after_fence`.
    pub fn take_failure(&mut self) -> Option<SaturationWorkError> {
        self.failure.take()
    }

    fn record_inner(&mut self, recording: FrameRecording) -> Result<(), SaturationWorkError> {
        self.record_commands(
            recording.command_buffer(),
            recording.slot().index(),
            recording.frame_index(),
            WINDOW_STREAM,
        )
    }

    /// Команды кадра: приём RAW → цепочка V4 [со стадией в шве] → возврат RAW.
    fn record_commands(
        &mut self,
        command_buffer: ash::vk::CommandBuffer,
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
        let input = VideoFrameInput {
            source: &source,
            params: &self.params,
            valid_area: ValidArea {
                left: 0,
                top: 0,
                width: self.config.frame_size.width,
                height: self.config.frame_size.height,
            },
            stream,
            sequence: frame_index,
            presentation_time_ns: frame_index * FRAME_PERIOD_NS_AT_60_FPS,
        };
        source.record_acquire_for(&self.context, command_buffer, ConsumerStage::Compute);
        let stage_slot = match &mut self.stage {
            HostedStage::NoStage => MosaicStageSlot::Empty,
            HostedStage::Stage(stage) => MosaicStageSlot::Stage(stage.as_mut()),
        };
        let outcome = self
            .workload
            .record_with_mosaic_stage(command_buffer, slot, &input, stage_slot, &mut self.sink);
        // Возврат кадра записан всегда (как у бенча продукта).
        source.record_release_for(&self.context, command_buffer, ConsumerStage::Compute);
        match outcome? {
            HeadroomRecordOutcome::Recorded { .. } => {
                // Счётчик окна — только у кадров окна (кадры отпечатка идут на своём потоке).
                if stream == WINDOW_STREAM {
                    self.counters.frames_recorded += 1;
                }
                self.last_recorded_slot = Some(slot);
                Ok(())
            }
            // Пустой кадр нельзя засчитывать в пропускную способность: стенд остановится с ошибкой.
            HeadroomRecordOutcome::SkippedSinkBusy => Err(SaturationWorkError::EmptyFrame {
                what: "приёмник кадра занят (SkippedSinkBusy): в командный буфер ничего не записано".to_owned(),
            }),
        }
    }

    fn release_inner(&mut self, slot: SlotId) -> Result<(), SaturationWorkError> {
        self.release(slot.index(), FrameAccounting::Window)
    }

    /// Освобождение слота `index`: приёмник, цепочка, стадия. Все шаги выполняются всегда, первая ошибка — итог.
    fn release(&mut self, index: usize, accounting: FrameAccounting) -> Result<(), SaturationWorkError> {
        // Порядок: сначала публикация в приёмнике (учёт), потом сбор меток, но обе операции выполняются всегда.
        let published = self.sink.after_submit(index);
        let collected = self.workload.collect(index);
        // Слот стадии освобождает её владелец — работа — рядом с `collect` того же слота (контракт шва).
        let stage_released = self.stage.release_slot_after_fence(index);
        let collected = collected?;
        stage_released?;
        if accounting == FrameAccounting::OutsideWindow {
            published?;
            return Ok(());
        }
        self.counters.frames_released += 1;
        match collected {
            HeadroomTimingCollect::Ready(timings) => {
                // По метке прохода, в порядке журнала: проход без отрезка — кадр «без замера», а не сдвиг столбцов.
                let durations: Option<Vec<Duration>> = self
                    .labels
                    .iter()
                    .map(|label| {
                        timings
                            .passes
                            .iter()
                            .find(|timing| timing.pass.label() == *label)
                            .map(|timing| Duration::from_nanos(timing.duration_ns))
                    })
                    .collect();
                match durations {
                    Some(durations) => self.times.record_frame(&durations),
                    None => self.times.record_unmeasured_frame(),
                }
            }
            HeadroomTimingCollect::NotReady
            | HeadroomTimingCollect::NothingRecorded
            | HeadroomTimingCollect::Unsupported => self.times.record_unmeasured_frame(),
        }
        if matches!(published?, FrameSinkPublish::Published(_)) {
            self.counters.frames_published += 1;
        }
        Ok(())
    }
}

impl SaturationWorkload for HeadroomSaturation {
    fn record_frame(&mut self, recording: FrameRecording) -> Result<(), GpuError> {
        self.record_inner(recording).map_err(|error| self.failure.note(error))
    }

    fn release_slot_after_fence(&mut self, slot: SlotId) {
        if let Err(error) = self.release_inner(slot) {
            self.failure.note(error);
        }
    }
}

impl HeadroomSaturation {
    /// Работа на синтетических кадрах `config.frames` без стадии (ПК и телефон).
    pub fn new_synthetic(
        context: &GpuContext,
        config: HeadroomSaturationConfig,
        params: IspParams,
    ) -> Result<Self, SaturationWorkError> {
        Self::new_synthetic_with_stage(context, config, params, HostedStage::NoStage)
    }

    /// Работа на синтетических кадрах со стадией над мозаикой в шве V4 (см. модуль). Стадию вызывающий создаёт
    /// целиком заранее (размер плоскости — `config.frame_size`, слотов — `config.headroom.frame_slots`).
    pub fn new_synthetic_with_stage(
        context: &GpuContext,
        config: HeadroomSaturationConfig,
        params: IspParams,
        stage: HostedStage,
    ) -> Result<Self, SaturationWorkError> {
        config.validate()?;
        check_stage_frames(stage.is_present(), &config.frames, config.digest)?;
        let frames = FrameSet::synthesize(
            context,
            &config.frames,
            config.content,
            config.frame_size,
            config.raw10_row_padding_bytes,
        )?;
        Self::with_frames(context, config, params, frames, stage)
    }

    /// Кадры отпечатка после окна (у [`DigestRecipe::LastWindowFrame`] — ничего): ожидание GPU, сброс стадии, ровно K
    /// блокирующих кадров с кадра 0 серии на новом потоке. Журнал времён и счётчики окна не трогает.
    pub fn replay_for_digest_blocking(&mut self) -> Result<(), SaturationWorkError> {
        let DigestRecipe::DeterministicTail { frames } = self.config.digest else {
            return Ok(());
        };
        self.context.wait_idle()?;
        self.stage.reset_for_digest();
        for frame_index in 0..u64::from(frames) {
            let mut recorded: Result<(), SaturationWorkError> = Ok(());
            let context = self.context.clone();
            run_blocking(&context, |command_buffer| {
                recorded = self.record_commands(command_buffer, BLOCKING_SLOT, frame_index, DIGEST_STREAM);
                recorded.as_ref().map_err(SaturationWorkError::to_gpu_error).map(|_| ())
            })
            .map_err(|error| match std::mem::replace(&mut recorded, Ok(())) {
                Err(typed) => typed,
                Ok(()) => SaturationWorkError::Gpu(error),
            })?;
            self.release(BLOCKING_SLOT, FrameAccounting::OutsideWindow)?;
            self.digest_frames += 1;
        }
        Ok(())
    }

    /// Сколько кадров отпечатка прогнано.
    pub fn digest_frames(&self) -> u64 {
        self.digest_frames
    }

    /// Память GPU работы по долям (см. `memory`): кадры RAW, плоскости V4, прототип шумодава (если включён),
    /// картинки приёмника, стадия.
    pub fn gpu_memory(&self) -> GpuMemoryReport {
        let mut report = GpuMemoryReport::default();
        report.push("raw_frames", self.frames.gpu_bytes());
        report.push("quality_planes", self.workload.planes().gpu_bytes());
        let lut_bytes = self.workload.lut_gpu_bytes();
        if lut_bytes > 0 {
            report.push("color_lut_3d", lut_bytes);
        }
        if self.config.headroom.temporal_denoise.enabled {
            // Три плоскости истории прототипа (`TemporalDenoise::new`): R, G, B по f32.
            let size = self.config.frame_size;
            report.push(
                "temporal_denoise_prototype",
                3 * u64::from(size.width) * u64::from(size.height) * 4,
            );
        }
        let sink_bytes: u64 = (0..self.slots())
            .filter_map(|slot| self.sink.image(slot))
            .map(|image| image_bytes(image.extent().width, image.extent().height, image.format()))
            .sum();
        report.push("frame_sink", sink_bytes);
        report.push("stage", self.stage.memory_bytes());
        report
    }
}

/// Байт упакованного RAW10 кадра работы (шаг строки × высота).
fn raw10_frame_bytes(config: &HeadroomSaturationConfig) -> u64 {
    let row_stride = u64::from(config.frame_size.width / 4 * 5 + config.raw10_row_padding_bytes);
    row_stride * u64::from(config.frame_size.height)
}

impl HeadroomSaturation {
    /// Пиксели картинки последнего записанного кадра для пар «эталон и вариант» (`read_storage_image_pixels`).
    /// Звать ПОСЛЕ конца прогона стенда и `wait_idle`; работает без `test-support`.
    pub fn output_pixels(&self) -> Result<OutputPixels, SaturationWorkError> {
        let missing = || SaturationWorkError::EmptyFrame {
            what: "ни один кадр ещё не записан".to_owned(),
        };
        let slot = self.last_recorded_slot.ok_or_else(missing)?;
        let image = self.sink.image(slot).ok_or_else(missing)?;
        let last_use = self.sink.last_use(slot).ok_or_else(missing)?;
        Ok(read_storage_image_pixels(image, last_use, image.extent())?)
    }

    /// Дайджест картинки последнего записанного кадра (выход приёмника). Звать после конца прогона стенда и
    /// `wait_idle`; работает без `test-support`.
    pub fn output_digest(&self) -> Result<WorkloadDigest, SaturationWorkError> {
        let missing = || SaturationWorkError::EmptyFrame {
            what: "ни один кадр ещё не записан".to_owned(),
        };
        let slot = self.last_recorded_slot.ok_or_else(missing)?;
        let image = self.sink.image(slot).ok_or_else(missing)?;
        let last_use = self.sink.last_use(slot).ok_or_else(missing)?;
        let digest = digest_storage_image(image, last_use, image.extent())?;
        let mut parts = vec![gpu_vulkan::saturation::DigestPart {
            label: "output",
            digest,
        }];
        parts.extend(self.stage.digest_parts()?);
        Ok(WorkloadDigest::from_parts(parts))
    }
}

#[cfg(feature = "test-support")]
impl HeadroomSaturation {
    /// Картинка последнего записанного кадра (RGBA построчно) — блокирующее чтение, после конца прогона.
    pub fn read_last_output_blocking(&self) -> Result<Vec<[f32; 4]>, SaturationWorkError> {
        use gpu_vulkan::kit_test_support::read_storage_image_rgba;
        let missing = || SaturationWorkError::EmptyFrame {
            what: "ни один кадр ещё не записан".to_owned(),
        };
        let slot = self.last_recorded_slot.ok_or_else(missing)?;
        let image = self.sink.image(slot).ok_or_else(missing)?;
        let last_use = self.sink.last_use(slot).ok_or_else(missing)?;
        Ok(read_storage_image_rgba(image, last_use)?)
    }
    /// Последнее использование картинки последнего кадра у приёмника: после законченного кадра — чтение на стадии
    /// читателя из описания приёмника (`SampledRead(Compute)`, как у стенда в видоискателе). Тесты сверяют по нему
    /// барьеры, которые работа действительно записала.
    pub fn last_output_use(&self) -> Option<gpu_vulkan::storage_image::StorageImagePreviousUse> {
        self.sink.last_use(self.last_recorded_slot?)
    }
}
