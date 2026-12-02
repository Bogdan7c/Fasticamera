//! Сторона сравнения в качественном пути: цепочка V4 продукта (уровни → стадии → Menon → цвет, тон) со своим
//! приёмником кадра и, если это набор настроек, своей цепочкой стадий.
//!
//! # Владение
//! * Сторона владеет цепочкой V4, приёмником и цепочкой стадий. У каждого набора (A, B) — своя сторона, поэтому
//!   память стадий наборов не смешивается.
//! * Сторона «продукт» стадий не имеет вовсе: её кадр записывается продуктовым `record` (без шва), то есть это
//!   ровно качественный путь продукта.
//! * Один слот кадра: стенд отправляет кадр и дожидается его, прежде чем записать следующий.

use super::mosaic_tap::{MosaicTap, TapDemand, TapError, TappedChain};
use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::frame_sink::{FrameSink, OffscreenFrameSink, OffscreenFrameSinkDesc};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::storage_image::{StorageImage, StorageImagePreviousUse};
use isp_vulkan::quality::{
    DemosaicVariant, HeadroomRecordOutcome, HeadroomTimingCollect, HeadroomTimings, HeadroomTuning, MosaicStage,
    MosaicStageSlot, QualityError, QualityOutputFormat, VideoFrameInput, VideoHeadroomConfig, VideoHeadroomWorkload,
};
use lab_stages::{
    MemoryReset, MotionDemands, SettingsSet, StageChain, StageCountMap, StageCreateError, StageFrameFacts,
    StageFrameOutcome, StageGpuSetup, StageId, StageMemoryState, StageRegistry,
};

/// Единственный слот кадра стороны (см. модуль).
const FRAME_SLOT: usize = 0;

/// Ошибка стороны.
#[derive(Debug, thiserror::Error)]
pub enum SideError {
    /// Цепочка V4 или приёмник отказали.
    #[error("качественный путь: {0}")]
    Quality(#[from] QualityError),
    /// Стадия не создалась.
    #[error(transparent)]
    Stage(#[from] StageCreateError),
    /// Приёмник занят: кадр не записан (при одном слоте и ожидании кадра это дефект порядка вызовов).
    #[error("приёмник кадра занят: кадр не записан")]
    SinkBusy,
    /// Вид «что убрано» отказал.
    #[error(transparent)]
    Removed(#[from] super::removed_view::RemovedViewError),
    /// Срез мозаики отказал.
    #[error(transparent)]
    Tap(#[from] TapError),
    /// Картинки нет: кадр ещё не записывался.
    #[error("у стороны ещё нет картинки")]
    NoPicture,
}

/// Есть ли у стороны стадии.
#[allow(
    clippy::large_enum_variant,
    reason = "сторона создаётся один раз на серию; коробка ничего не даёт"
)]
enum SideStages {
    /// Продукт: стадий нет, запись без шва.
    ProductOnly,
    /// Набор настроек: своя цепочка стадий и срез мозаики (выключен, пока его не просили).
    Chain { chain: StageChain, tap: MosaicTap },
}

/// Сторона качественного пути (см. модуль).
pub struct QualitySide {
    workload: VideoHeadroomWorkload,
    sink: OffscreenFrameSink,
    stages: SideStages,
    extent: vk::Extent2D,
    recorded: bool,
}

impl QualitySide {
    /// Сторона «продукт без стадий».
    pub fn product(context: &GpuContext, extent: vk::Extent2D) -> Result<Self, SideError> {
        Self::new(context, extent, SideStages::ProductOnly, DemosaicVariant::Reference)
    }

    /// Сторона набора настроек: все стадии реестра созданы сразу (включение стадии шейдеры не компилирует).
    pub fn with_stages(
        context: &GpuContext,
        extent: vk::Extent2D,
        registry: &StageRegistry,
    ) -> Result<Self, SideError> {
        Self::with_stages_and_demosaic(context, extent, registry, DemosaicVariant::Reference)
    }

    /// Сторона набора настроек с выбранным демозаиком (развилка `denoise 07`).
    pub fn with_stages_and_demosaic(
        context: &GpuContext,
        extent: vk::Extent2D,
        registry: &StageRegistry,
        demosaic: DemosaicVariant,
    ) -> Result<Self, SideError> {
        let chain = StageChain::new(
            &StageGpuSetup {
                context,
                extent,
                frame_slots: 1,
            },
            registry,
        )?;
        let tap = MosaicTap::new(context)?;
        Self::new(context, extent, SideStages::Chain { chain, tap }, demosaic)
    }

    fn new(
        context: &GpuContext,
        extent: vk::Extent2D,
        stages: SideStages,
        demosaic: DemosaicVariant,
    ) -> Result<Self, SideError> {
        let mut config = VideoHeadroomConfig {
            frame_slots: 1,
            output_format: if demosaic == DemosaicVariant::Reference {
                VideoHeadroomConfig::default().output_format
            } else {
                QualityOutputFormat::PreferTenBitUnorm
            },
            tuning: HeadroomTuning {
                demosaic,
                ..HeadroomTuning::PRODUCT
            },
            ..VideoHeadroomConfig::default()
        };
        // Прототип временного шумодава V4 выбрасывается (решение 169): в стенде он выключен всегда.
        config.temporal_denoise.enabled = false;
        let workload = VideoHeadroomWorkload::new(context, extent, &config)?;
        let sink = OffscreenFrameSink::new(
            context,
            &OffscreenFrameSinkDesc {
                extent,
                format_policy: config.output_format.storage_policy(),
                frame_slots: 1,
                // Картинку читает проход сборки окна (compute) в том же командном буфере.
                reader: ConsumerStage::Compute,
            },
        )
        .map_err(QualityError::from)?;
        Ok(Self {
            workload,
            sink,
            stages,
            extent,
            recorded: false,
        })
    }

    /// Применяет набор настроек (у стороны «продукт» — ничего не делает: стадий нет).
    pub fn apply(&mut self, settings: &SettingsSet) {
        if let SideStages::Chain { chain, .. } = &mut self.stages {
            chain.apply(settings);
        }
    }

    /// Сбрасывает память стадий.
    pub fn reset_memory(&mut self, reason: MemoryReset) {
        if let SideStages::Chain { chain, .. } = &mut self.stages {
            chain.reset_memory(reason);
        }
    }

    /// Память стадий (для строки состояния окна).
    pub fn memory_states(&self) -> Vec<(StageId, StageMemoryState)> {
        match &self.stages {
            SideStages::ProductOnly => Vec::new(),
            SideStages::Chain { chain, .. } => chain.memory_states(),
        }
    }

    /// Какие ответы о движении камеры нужны стадиям стороны в следующем кадре (у стороны «продукт» — никакие).
    pub fn motion_demands(&self) -> MotionDemands {
        match &self.stages {
            SideStages::ProductOnly => MotionDemands::default(),
            SideStages::Chain { chain, .. } => chain.motion_demands(),
        }
    }

    /// Факты следующего кадра для стадий стороны (до [`Self::record`]).
    pub fn prepare_stage_frame(&mut self, facts: &StageFrameFacts<'_>) {
        if let SideStages::Chain { chain, .. } = &mut self.stages {
            chain.prepare_frame(facts);
        }
    }

    /// Что каждая включённая стадия сделала с последним кадром.
    pub fn stage_outcomes(&self) -> Vec<(StageId, StageFrameOutcome)> {
        match &self.stages {
            SideStages::ProductOnly => Vec::new(),
            SideStages::Chain { chain, .. } => chain.frame_outcomes(),
        }
    }

    /// Карта «сколько кадров сложилось» последнего кадра (первая включённая стадия, у которой она есть).
    pub fn count_map(&self) -> Option<(StageId, StageCountMap<'_>)> {
        match &self.stages {
            SideStages::ProductOnly => None,
            SideStages::Chain { chain, .. } => chain.count_map(),
        }
    }

    /// Начала ли хоть одна стадия опорную память заново на последнем кадре.
    pub fn any_anchor_restarted_last_frame(&self) -> bool {
        match &self.stages {
            SideStages::ProductOnly => false,
            SideStages::Chain { chain, .. } => chain.any_anchor_restarted_last_frame(),
        }
    }

    /// Записывает кадр. Набор без включённых стадий записывается без шва — как продукт.
    pub fn record(&mut self, command_buffer: vk::CommandBuffer, input: &VideoFrameInput<'_>) -> Result<(), SideError> {
        let outcome = match &mut self.stages {
            SideStages::ProductOnly => self
                .workload
                .record(command_buffer, FRAME_SLOT, input, &mut self.sink)?,
            SideStages::Chain { chain, tap } if tap.demand() == TapDemand::Wanted => {
                // Срез просили: цепочка идёт через обёртку, даже если стадий нет («до» копируется всё равно).
                tap.prepare(self.extent, chain.has_enabled_stages())?;
                let mut tapped = TappedChain::new(chain, tap);
                self.workload.record_with_mosaic_stage(
                    command_buffer,
                    FRAME_SLOT,
                    input,
                    MosaicStageSlot::Stage(&mut tapped),
                    &mut self.sink,
                )?
            }
            SideStages::Chain { chain, .. } => self.workload.record_with_mosaic_stage(
                command_buffer,
                FRAME_SLOT,
                input,
                chain.slot(),
                &mut self.sink,
            )?,
        };
        match outcome {
            HeadroomRecordOutcome::Recorded { .. } => {
                self.recorded = true;
                Ok(())
            }
            HeadroomRecordOutcome::SkippedSinkBusy => Err(SideError::SinkBusy),
        }
    }

    /// Сабмит с кадром принят очередью (контракт приёмника).
    pub fn after_submit(&mut self) -> Result<(), SideError> {
        self.sink.after_submit(FRAME_SLOT).map_err(QualityError::from)?;
        Ok(())
    }

    /// Fence кадра сигнален: освобождает ресурсы слота и отдаёт время проходов (`None` — метки не готовы или
    /// не поддержаны).
    pub fn collect(&mut self) -> Result<Option<HeadroomTimings>, SideError> {
        let timings = self.workload.collect(FRAME_SLOT)?;
        if let SideStages::Chain { chain, tap } = &mut self.stages {
            chain.release_slot_after_fence(FRAME_SLOT)?;
            tap.release_slots_after_fence()?;
        }
        Ok(match timings {
            HeadroomTimingCollect::Ready(timings) => Some(timings),
            HeadroomTimingCollect::NotReady
            | HeadroomTimingCollect::NothingRecorded
            | HeadroomTimingCollect::Unsupported => None,
        })
    }

    /// Просит или снимает срез мозаики (у стороны «продукт» стадий нет, срез не нужен — вызов ничего не делает).
    pub fn set_tap_demand(&mut self, demand: TapDemand) {
        if let SideStages::Chain { tap, .. } = &mut self.stages {
            tap.set_demand(demand);
        }
    }

    /// Срез мозаики (`None` — у стороны «продукт» его нет).
    pub fn tap(&self) -> Option<&MosaicTap> {
        match &self.stages {
            SideStages::ProductOnly => None,
            SideStages::Chain { tap, .. } => Some(tap),
        }
    }

    /// Картинка последнего кадра и как её в последний раз использовали (для прохода сборки окна).
    pub fn picture(&self) -> Result<(&StorageImage, StorageImagePreviousUse), SideError> {
        if !self.recorded {
            return Err(SideError::NoPicture);
        }
        let image = self.sink.image(FRAME_SLOT).ok_or(SideError::NoPicture)?;
        let last_use = self.sink.last_use(FRAME_SLOT).ok_or(SideError::NoPicture)?;
        Ok((image, last_use))
    }
}
