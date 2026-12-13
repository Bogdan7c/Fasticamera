//! Сводки стадий шумодава на уровне пути мозаики (flight-recorder 04, слой «Denoise & Motion»): взвод, отказы и сбор
//! слота. Вынесено из `mosaic_path.rs` (предел размера модуля); решения — `denoise_summaries`, чтение — шумодав.

use denoise_vulkan::DenoiseSummaryRequest;

use super::MosaicPathState;
use crate::vulkan_backend::camera::journal::summary_failure::SummaryFailure;
use crate::vulkan_backend::camera::pipelines::denoise_summaries::{
    DenoiseJournalRequest, DenoiseSummariesCollected, DenoiseSummaryReadError, ReadyDenoiseSummaries,
};

impl MosaicPathState {
    /// Взвод видеоцепочки: `request` — что журнал просит у шумодава сейчас. Слой включён — близнецы живого шумодава
    /// (если он уже есть) строятся сейчас и готовятся буферы копии плиток совмещения; выключен — не строится и не
    /// выделяется ничего. Отказ сборки не теряется: первый же кадр, которому сводки нужны, назовёт причину
    /// ([`Self::take_denoise_summaries_failure`]).
    pub(in crate::vulkan_backend::camera::pipelines) fn arm_denoise_journal(&mut self, request: DenoiseJournalRequest) {
        self.denoise_summaries.begin_arm();
        self.denoise.arm_tile_copy(request.tiles);
        if let DenoiseSummaryRequest::Collect(_) = request.summaries {
            self.denoise.prebuild_denoise_summaries(&mut self.denoise_summaries);
        }
    }

    /// Причина, по которой последний запрос сводок шумодава пришлось выполнить без сводок (забирается один раз).
    pub(in crate::vulkan_backend::camera::pipelines) fn take_denoise_summaries_failure(
        &mut self,
    ) -> Option<SummaryFailure> {
        self.denoise_summaries.take_failure()
    }

    /// Сводки стадий шумодава слота после fence и после `collect_slot` (не ждёт). Слот без сводок — `NothingPending`.
    pub(in crate::vulkan_backend::camera::pipelines) fn collect_denoise_summaries(
        &mut self,
        slot: usize,
    ) -> DenoiseSummariesCollected<'_> {
        let Some(readouts) = self.denoise_summaries.readouts_mut() else {
            // Приёмников нет только пока близнецы не строились: читать нечего, а ожидающей сводки у слота быть не может.
            return DenoiseSummariesCollected::NothingPending;
        };
        match self.denoise.collect_denoise_summaries(slot, readouts) {
            Ok(Some(collect)) => match self.denoise_summaries.readouts() {
                Some(readouts) => DenoiseSummariesCollected::Ready(ReadyDenoiseSummaries { collect, readouts }),
                None => DenoiseSummariesCollected::Failed(DenoiseSummaryReadError::ReadoutsMissing),
            },
            Ok(None) => DenoiseSummariesCollected::NothingPending,
            Err(error) => DenoiseSummariesCollected::Failed(DenoiseSummaryReadError::Denoiser(error)),
        }
    }
}
