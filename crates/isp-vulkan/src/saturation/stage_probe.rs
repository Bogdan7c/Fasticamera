//! [`StageParityProbe`] — блокирующий прогон стадии над мозаикой по кадрам серии с чтением ВХОДА и ВЫХОДА стадии
//! каждого кадра (план `denoise`, сессия 05, пакет G2): опора паритета «GPU стадии ↔ эталон CPU» на самом телефоне.
//!
//! # Зачем отдельный прогон, а не кадры отпечатка работы стенда
//! Паритету нужен вход стадии кадра бит в бит. Работы стенда ([`super::PlaneViewfinderSaturation`],
//! [`super::HeadroomSaturation`]) его не сохраняют: стадия «на месте» затирает плоскость, а записать копию плоскости
//! внутри кадра нечем (у буфера плоскости нет публичной команды копирования, и вклинивать её в кадр работы — менять
//! цену и барьеры работы). Поэтому кадр здесь отправляется ДВАЖДЫ, оба раза блокирующе и вне окна замера:
//! 1. передний проход без стадии — плоскость читается назад: это ровно вход стадии (уровни детерминированы, кадр тот же);
//! 2. факты кадра стадии, передний проход со стадией — плоскость читается назад: это выход стадии.
//!
//! Память стадии (у шумодава — значения и карта накопления) читает вызывающий: он знает тип своей стадии.
//!
//! # Что прогон знает и чего не знает
//! Свой передний проход и свои кадры серии ([`super::sequence`]) размера `frame_size`; стадию даёт вызывающий
//! (`&mut dyn BenchMosaicStage`, созданную под этот размер и [`STAGE_PROBE_FRAME_SLOTS`] слотов). Эталона, допуска и
//! вердикта здесь нет — это дело вызывающего (у шумодава — `denoise-model` в приложении).

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use isp_model::params::IspParams;

use super::bench_stage::{BenchMosaicStage, SequenceFrameFacts};
use super::blocking::run_blocking;
use super::error::SaturationWorkError;
use super::frames::{BenchFrames, DIGEST_STREAM, FrameSet};
use super::scene::SceneContent;
use super::sequence::SequenceConfig;
use crate::plane_meaning::PlaneMeaningFacts;
use crate::quality::{
    MosaicStageAccess, MosaicStageSlot, NeighbourStagePlanes, NormalizedPlaneFrontInput, NormalizedPlaneFrontPass,
    NormalizedPlaneFrontPassConfig,
};

/// Слотов кадра у прогона (кадры блокирующие — больше одного не нужно); стадию вызывающий создаёт под это число.
pub const STAGE_PROBE_FRAME_SLOTS: usize = 1;
/// Слот, на котором идут все кадры прогона.
const PROBE_SLOT: usize = 0;

/// Настройки прогона.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageParityProbeConfig {
    /// Размер кадра RAW10 (= полезная область = плоскость стадии).
    pub frame_size: PixelSize,
    /// Серия кадров (та же, что у строки стенда, но своего размера).
    pub sequence: SequenceConfig,
    /// Паддинг конца строки RAW10, байты.
    pub raw10_row_padding_bytes: u32,
}

/// Один кадр прогона: факты, вход и выход стадии (f32 по строкам плоскости).
#[derive(Debug, Clone, PartialEq)]
pub struct StageProbeFrame {
    /// Факты кадра, которые получила стадия.
    pub facts: SequenceFrameFacts,
    /// Плоскость до стадии (выход переднего прохода).
    pub input: Vec<f32>,
    /// Плоскость после стадии (то, что прочитал бы следующий проход).
    pub output: Vec<f32>,
}

/// Блокирующий прогон стадии с чтением входа и выхода (см. модуль).
pub struct StageParityProbe {
    // Порядок полей = порядок уничтожения: проход раньше кадров RAW.
    front: NormalizedPlaneFrontPass,
    frames: FrameSet,
    params: IspParams,
    config: StageParityProbeConfig,
    context: GpuContext,
}

impl std::fmt::Debug for StageParityProbe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "StageParityProbe({:?})", self.config.frame_size)
    }
}

impl StageParityProbe {
    /// Создаёт передний проход (с запасными плоскостями, если стадия — «чтение соседей») и загружает кадры серии.
    pub fn new(
        context: &GpuContext,
        config: StageParityProbeConfig,
        params: IspParams,
        stage_access: MosaicStageAccess,
    ) -> Result<Self, SaturationWorkError> {
        super::scene::check_raw10_size(config.frame_size)?;
        let frames = FrameSet::synthesize(
            context,
            &BenchFrames::Sequence(config.sequence),
            // Содержимое одиночного кадра серии не нужно (сцена серии — в `SequenceConfig`).
            SceneContent::Probe,
            config.frame_size,
            config.raw10_row_padding_bytes,
        )?;
        for source in frames.sources() {
            super::viewfinder::check_source_size(source, config.frame_size)?;
        }
        let front_config = NormalizedPlaneFrontPassConfig {
            frame_slots: STAGE_PROBE_FRAME_SLOTS,
            neighbour_stage_planes: match stage_access {
                MosaicStageAccess::ReadNeighbours => NeighbourStagePlanes::Reserved,
                MosaicStageAccess::InPlace => NeighbourStagePlanes::NotReserved,
            },
            ..NormalizedPlaneFrontPassConfig::default()
        };
        let front = NormalizedPlaneFrontPass::new(context, Self::extent_of(config.frame_size), &front_config)?;
        Ok(Self {
            front,
            frames,
            params,
            config,
            context: context.clone(),
        })
    }

    fn extent_of(size: PixelSize) -> vk::Extent2D {
        vk::Extent2D {
            width: size.width,
            height: size.height,
        }
    }

    /// Размер плоскости.
    pub fn extent(&self) -> vk::Extent2D {
        self.front.extent()
    }

    /// Смысл плоскости, который передний проход отдаёт стадии (усиление и обрезка каждого отсчёта — для эталона).
    pub fn meaning_facts(&self) -> PlaneMeaningFacts {
        PlaneMeaningFacts::for_cell_centre_levels_pass(&self.params, self.front.extent())
    }

    /// Кадр `frame_index` серии потока отпечатка (см. модуль: две блокирующие отправки). Память стадии вызывающий
    /// сбрасывает сам (`reset_for_digest`) перед кадром 0.
    pub fn run_frame_blocking(
        &mut self,
        frame_index: u64,
        stage: &mut dyn BenchMosaicStage,
    ) -> Result<StageProbeFrame, SaturationWorkError> {
        let facts = self
            .frames
            .facts_for(frame_index, DIGEST_STREAM)
            .ok_or_else(|| SaturationWorkError::invalid_config("у прогона паритета нет фактов серии"))?;
        self.submit_frame(frame_index, MosaicStageSlot::Empty)?;
        let input = self.read_plane()?;
        stage.prepare_frame(&facts)?;
        let staged = self.submit_frame(frame_index, MosaicStageSlot::Stage(&mut *stage));
        // Слот стадии освобождается после fence при любом исходе записи (как у работ стенда).
        let released = stage.release_slot_after_fence(PROBE_SLOT);
        staged?;
        released?;
        let output = self.read_plane()?;
        Ok(StageProbeFrame { facts, input, output })
    }

    /// Одна блокирующая отправка кадра: приём RAW → передний проход [→ стадия] → возврат RAW, затем освобождение слота.
    fn submit_frame(&mut self, frame_index: u64, stage: MosaicStageSlot<'_>) -> Result<(), SaturationWorkError> {
        let source = self.frames.source_for(frame_index);
        let size = self.config.frame_size;
        let mut recorded: Result<(), SaturationWorkError> = Ok(());
        let context = self.context.clone();
        let front = &mut self.front;
        let params = &self.params;
        let mut stage = Some(stage);
        let submitted = run_blocking(&context, |command_buffer| {
            let input = NormalizedPlaneFrontInput {
                source: &source,
                params,
                valid_area: ValidArea {
                    left: 0,
                    top: 0,
                    width: size.width,
                    height: size.height,
                },
                stream: DIGEST_STREAM,
                sequence: frame_index,
            };
            source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
            let slot = stage.take().unwrap_or(MosaicStageSlot::Empty);
            recorded = front
                .record_with_mosaic_stage(command_buffer, PROBE_SLOT, &input, slot)
                .map(|_| ())
                .map_err(SaturationWorkError::from);
            source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
            recorded.as_ref().map_err(SaturationWorkError::to_gpu_error).map(|_| ())
        });
        let released = self.front.release_slot_after_fence(PROBE_SLOT);
        submitted.map_err(|error| match std::mem::replace(&mut recorded, Ok(())) {
            Err(typed) => typed,
            Ok(()) => SaturationWorkError::Gpu(error),
        })?;
        released?;
        Ok(())
    }

    /// Плоскость прохода назад на CPU (блокирующее чтение; GPU уже закончил кадр).
    fn read_plane(&self) -> Result<Vec<f32>, SaturationWorkError> {
        let plane = self.front.plane_for_next_pass()?;
        let bytes = plane.buffer().read_back_blocking()?;
        Ok(bytes
            .chunks_exact(4)
            .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .collect())
    }
}
