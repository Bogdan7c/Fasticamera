//! Буферы сводки одной стадии по слотам кадров + вариант шейдера ожидающей сводки каждого слота.
//!
//! Тонкая обёртка над [`ShaderSummaryBuffers`]: добавляет то, чего механизм не знает, — вариант, которым записан кадр
//! (уходит в запись журнала), и единый порядок «заголовок → dispatch → барьер чтения» с откатом ожидания при ошибке.

use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::shader_summary::{
    ShaderSummaryBuffers, SummaryActivation, SummaryCollect, SummaryGrid, SummaryReadout,
};
use isp_vulkan::quality::QualityError;

use ash::vk;

use super::error::DenoiseSummaryError;
use super::fields::{DenoiseSummaryStage, stage_dispatch_shape};
use super::frame::{DenoiseStageCollect, DenoiseStageInfo};

/// Буферы сводки стадии по слотам и вариант ожидающей сводки слота.
pub(super) struct StageSummary {
    stage: DenoiseSummaryStage,
    buffers: ShaderSummaryBuffers,
    /// Вариант шейдера ожидающей сводки слота (параллельно `ShaderSummaryBuffers::is_pending`).
    pending_variant: Vec<Option<&'static str>>,
}

impl StageSummary {
    /// Выделяет по буферу сводки на каждый слот кадра.
    pub(super) fn new(
        context: &GpuContext,
        frame_slots: usize,
        stage: DenoiseSummaryStage,
    ) -> Result<Self, DenoiseSummaryError> {
        let buffers = ShaderSummaryBuffers::new(context, frame_slots, stage.fields()?)?;
        Ok(Self {
            stage,
            buffers,
            pending_variant: vec![None; frame_slots],
        })
    }

    /// Записывает стадию со сводкой: заголовок и обнуление → `dispatch` (привязывает буфер сводки и запускает
    /// близнец) → барьер чтения хоста. Ошибка `dispatch` снимает ожидание слота (сводка не будет записана GPU), а не
    /// оставляет чужие числа до следующего кадра.
    pub(super) fn record<Dispatch>(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        recording: StageRecording,
        dispatch: Dispatch,
    ) -> Result<(), QualityError>
    where
        Dispatch: FnOnce(DescriptorResource) -> Result<(), QualityError>,
    {
        let shape = stage_dispatch_shape(self.stage, recording.active_cells).map_err(DenoiseSummaryError::from)?;
        let resource = self.buffers.binding(frame_slot).map_err(DenoiseSummaryError::from)?;
        self.buffers
            .record_begin(
                command_buffer,
                frame_slot,
                SummaryActivation::Collect {
                    grid: recording.grid,
                    shape,
                },
            )
            .map_err(DenoiseSummaryError::from)?;
        self.pending_variant[frame_slot] = Some(recording.variant);
        match dispatch(resource) {
            Ok(()) => self
                .buffers
                .record_end(command_buffer, frame_slot)
                .map_err(|error| DenoiseSummaryError::from(error).into()),
            Err(error) => {
                self.discard(frame_slot);
                Err(error)
            }
        }
    }

    /// Собирает сводку слота (после fence) в `readout`; слот без ожидающей сводки — [`DenoiseStageCollect::NotRun`].
    pub(super) fn collect(
        &mut self,
        frame_slot: usize,
        readout: &mut SummaryReadout,
    ) -> Result<DenoiseStageCollect, DenoiseSummaryError> {
        match self.buffers.collect(frame_slot, readout)? {
            SummaryCollect::Ready(zone_map) => {
                let variant = self.pending_variant[frame_slot].take().unwrap_or("unknown");
                Ok(DenoiseStageCollect::Ready(DenoiseStageInfo { zone_map, variant }))
            }
            SummaryCollect::NothingPending => Ok(DenoiseStageCollect::NotRun),
        }
    }

    /// Снимает ожидающую сводку слота без чтения при откате (откат отправки, сбой записи): сводка не была записана GPU,
    /// потерей не считается. Слот вне кольца — пустая операция: в нём нечего снимать.
    pub(super) fn discard(&mut self, frame_slot: usize) {
        let Some(variant) = self.pending_variant.get_mut(frame_slot) else {
            return;
        };
        *variant = None;
        // Слот проверен выше: единственная причина ошибки (слот вне кольца) исключена.
        let discarded = self.buffers.note_not_submitted(frame_slot);
        debug_assert!(
            discarded.is_ok(),
            "слот {frame_slot} проверен, снятие ожидания не может отказать"
        );
    }

    /// Снимает сводку, которую записали и отправили, но не собрали, перед записью нового кадра в слот: это ПОТЕРЯННАЯ
    /// сводка, её число копится в [`Self::uncollected_discarded`]. Слот вне кольца — пустая операция.
    pub(super) fn discard_uncollected(&mut self, frame_slot: usize) {
        let Some(variant) = self.pending_variant.get_mut(frame_slot) else {
            return;
        };
        *variant = None;
        // Слот проверен выше: единственная причина ошибки (слот вне кольца) исключена.
        let discarded = self.buffers.discard_uncollected(frame_slot);
        debug_assert!(
            discarded.is_ok(),
            "слот {frame_slot} проверен, снятие ожидания не может отказать"
        );
    }

    /// Сколько несобранных сводок этой стадии отброшено записью нового кадра в слот (потерянные сводки).
    pub(super) fn uncollected_discarded(&self) -> u64 {
        self.buffers.uncollected_discarded()
    }

    /// Ждёт ли слот сбора (для тестов и проверок владельца).
    pub(super) fn is_pending(&self, frame_slot: usize) -> bool {
        self.buffers.is_pending(frame_slot).unwrap_or(false)
    }

    /// Сырые накопители слота — для тестов выключенной сводки.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn read_raw_accumulators_for_tests(
        &self,
        frame_slot: usize,
        destination: &mut [u32],
    ) -> Result<(), DenoiseSummaryError> {
        Ok(self.buffers.read_raw_accumulators_for_tests(frame_slot, destination)?)
    }
}

/// Что записывается в кадре для стадии: сетка, активный размер выхода (в ячейках) и вариант шейдера.
#[derive(Debug, Clone, Copy)]
pub(super) struct StageRecording {
    pub(super) grid: SummaryGrid,
    pub(super) active_cells: (u32, u32),
    pub(super) variant: &'static str,
}
