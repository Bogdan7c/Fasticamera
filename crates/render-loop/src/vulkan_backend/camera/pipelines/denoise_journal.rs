//! Шумодав в журнале на стороне набора конвейеров: итог GPU-решателя слота и сводки стадий шумодава (flight-recorder,
//! сессия 04).

use frame_journal::record::AlignmentFate;

use super::CameraPipelines;
use super::denoise_summaries::{DenoiseJournalRequest, DenoiseSummariesCollected};
use super::motion_bridge::AlignOutcome;

impl CameraPipelines {
    /// Журнал: итог GPU-решателя слота (вердикт и плитки), только что собранного `collect_slot` (отдаётся один раз;
    /// `None` — решатель в слоте не работал). Читает сессия сразу после сбора слота: так итог попадает к ключу шага
    /// этого слота.
    pub(in crate::vulkan_backend::camera) fn take_denoise_align_outcome(
        &mut self,
        slot: usize,
    ) -> Option<AlignOutcome> {
        self.mosaic_path.take_denoise_align_outcome(slot)
    }

    /// Журнал: что мост сделал с вердиктом только что собранного слота (отдаётся один раз).
    pub(in crate::vulkan_backend::camera) fn take_denoise_align_fate(&mut self, slot: usize) -> AlignmentFate {
        self.mosaic_path.take_denoise_align_fate(slot)
    }

    /// Взвод видеоцепочки: сводки стадий шумодава и копия плиток совмещения (см. `MosaicPathState::arm_denoise_journal`).
    pub(in crate::vulkan_backend::camera) fn arm_denoise_journal(&mut self, request: DenoiseJournalRequest) {
        self.mosaic_path.arm_denoise_journal(request);
    }

    /// Причина, по которой запрос сводок шумодава пришлось выполнить без сводок (раз за причину).
    pub(in crate::vulkan_backend::camera) fn take_denoise_summaries_failure(
        &mut self,
    ) -> Option<crate::vulkan_backend::camera::journal::summary_failure::SummaryFailure> {
        self.mosaic_path.take_denoise_summaries_failure()
    }

    /// Сводки стадий шумодава слота после fence и после `collect_slot` (не ждёт).
    pub(in crate::vulkan_backend::camera) fn collect_denoise_summaries(
        &mut self,
        slot: usize,
    ) -> DenoiseSummariesCollected<'_> {
        self.mosaic_path.collect_denoise_summaries(slot)
    }
}
