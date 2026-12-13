//! Сводки стадий шумодава и плитки совмещения в журнале (flight-recorder 04, слой «Denoise & Motion»): крючки живого
//! шумодава. Решение и учёт — `super::super::denoise_summaries`, близнецы и чтение — `denoise-vulkan`.
//!
//! Шумодав создаётся лениво (на первом кадре), поэтому его близнецы строятся вместе с созданием: первый кадр, которому
//! сводки нужны, строит их сразу после `ensure_live_for_extent`. Шумодав пересоздаётся при смене размера кадра — тогда
//! близнецы нового строятся заново, а сводки кадра, записанного на уходящем шумодаве, теряются вместе с ним.

use denoise_vulkan::{
    DenoiseSummaryCollect, DenoiseSummaryReadouts, DenoiseSummaryRequest, DenoiseSummaryStage, FusedDenoiser,
};
use isp_vulkan::quality::QualityError;
use isp_vulkan::viewfinder::PreviewGridPlan;

use super::ViewfinderDenoisePass;
use crate::vulkan_backend::camera::pipelines::denoise_summaries::{
    DenoiseJournalHook, DenoiseSummaryChannel, TileCopyRequest,
};

/// Что кадр делает со сводками стадий на живом шумодаве: проверенный запрос журнала (`Off` при отказе).
pub(super) fn resolve_summaries(
    hook: &mut DenoiseJournalHook<'_>,
    denoiser: &mut FusedDenoiser,
    plan: Option<&PreviewGridPlan>,
) -> DenoiseSummaryRequest {
    hook.channel.resolve(hook.request.summaries, plan, denoiser)
}

impl ViewfinderDenoisePass {
    /// Взвод видеоцепочки: буферы копии плиток совмещения (журнал) готовятся, если журнал их просит (см.
    /// `MotionBridge::arm_tile_copy`); слой выключен — ничего не выделяется.
    pub(in crate::vulkan_backend::camera) fn arm_tile_copy(&mut self, request: TileCopyRequest) {
        self.motion_bridge.arm_tile_copy(request);
    }

    /// Взвод: шумодав уже живёт (прошлый взвод или кадр показа) и слой включён — близнецы строятся сразу.
    pub(in crate::vulkan_backend::camera) fn prebuild_denoise_summaries(
        &mut self,
        channel: &mut DenoiseSummaryChannel,
    ) {
        if let Some(live) = self.live.as_mut() {
            channel.prebuild(&mut live.denoiser);
        }
    }

    /// Сводки стадий слота после fence (и после `collect_slot`) в `readouts`. `None` — читать нечего: живого шумодава
    /// нет (его заменили или сняли), у живого ни одна стадия слота не ждёт чтения (кадр шёл без сводок или записан
    /// уходящим шумодавом) — потеря сводки вместе с шумодавом не отказ чтения.
    pub(in crate::vulkan_backend::camera) fn collect_denoise_summaries(
        &mut self,
        slot: usize,
        readouts: &mut DenoiseSummaryReadouts,
    ) -> Result<Option<DenoiseSummaryCollect>, QualityError> {
        let Some(live) = self.live.as_mut() else {
            return Ok(None);
        };
        let any_pending = DenoiseSummaryStage::ALL
            .into_iter()
            .any(|stage| live.denoiser.denoise_summary_is_pending(stage, slot));
        if !any_pending {
            return Ok(None);
        }
        live.denoiser.collect_denoise_summaries(slot, readouts).map(Some)
    }
}
