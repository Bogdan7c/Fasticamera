//! Общие крючки RAW-кадра для двух видов сводок: уровней первого прохода (`levels_summary`) и стадий шумодава
//! (`record`). Кадр шумодава (`raw_path`) вызывает по одному методу на фазу и не знает, сколько видов сводок за ними стоит.

use gpu_vulkan::shader_summary::SummaryGrid;
use isp_vulkan::quality::QualityError;
use isp_vulkan::viewfinder::PreviewSamplingMode;
use isp_vulkan::viewfinder::front_pass::summary::FrontLevelsPlan;

use super::frame::RawFrameSummaries;
use crate::fused::FusedDenoiser;

impl FusedDenoiser {
    /// Фаза 1 записи RAW-кадра (без мутаций): проверяет запросы обеих сводок ДО того, как шумодав заберёт факты кадра.
    /// Возвращает план сводки уровней и сетку сводок стадий шумодава (`None` — стадии без сводок).
    pub(in crate::fused) fn plan_raw_frame_summaries(
        &self,
        summaries: RawFrameSummaries,
        active_cells: (u32, u32),
        sampling: PreviewSamplingMode,
    ) -> Result<(FrontLevelsPlan, Option<SummaryGrid>), QualityError> {
        let levels_plan = self.plan_raw_levels_summary(summaries.levels, active_cells, sampling)?;
        let denoise_grid = self.plan_denoise_summaries(summaries.denoise, active_cells)?;
        Ok((levels_plan, denoise_grid))
    }

    /// Кадр слота не отправлен или запись сорвалась: ожидающие сводки обоих видов снимаются без чтения.
    pub(in crate::fused) fn discard_raw_frame_summaries_pending(&mut self, frame_slot: usize) {
        self.discard_raw_levels_summary_pending(frame_slot);
        self.discard_denoise_summaries_pending(frame_slot);
    }

    /// После fence слота: освобождает наборы дескрипторов близнецов обоих видов сводок.
    pub(in crate::fused) fn release_raw_frame_summary_slots_after_fence(
        &self,
        frame_slot: usize,
    ) -> Result<(), QualityError> {
        self.release_raw_levels_summary_slot_after_fence(frame_slot)?;
        self.release_denoise_summary_slot_after_fence(frame_slot)?;
        Ok(())
    }
}
