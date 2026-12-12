//! Сводка уровней первого прохода шумодава (flight-recorder 01a, стадия `front_levels`, продолжение пакета R):
//! крючки живого шумодава. Решение и учёт — `super::super::front_levels`, близнецы и чтение — `denoise-vulkan`.
//!
//! Шумодав создаётся лениво (на первом кадре), поэтому его близнецы строятся вместе с созданием: первый кадр, которому
//! сводка нужна, строит их сразу после `ensure_live_for_extent`. Шумодав пересоздаётся при смене размера кадра — тогда
//! близнецы нового строятся заново, а сводка кадра, записанного на уходящем шумодаве, теряется вместе с ним.

use denoise_vulkan::FusedDenoiser;
use gpu_vulkan::shader_summary::SummaryReadout;
use isp_vulkan::viewfinder::PreviewGridPlan;
use isp_vulkan::viewfinder::front_pass::summary::{FrontLevelsCollect, FrontSummary};

use super::ViewfinderDenoisePass;
use crate::vulkan_backend::camera::pipelines::front_levels::{FrontLevelsRoute, LevelsHook};

/// Что кадр делает со сводкой уровней на живом шумодаве: проверенный запрос журнала (`Off` при отказе).
pub(super) fn resolve_levels(
    hook: &mut LevelsHook<'_>,
    denoiser: &mut FusedDenoiser,
    plan: Option<&PreviewGridPlan>,
) -> FrontSummary {
    hook.channel
        .resolve(FrontLevelsRoute::DenoisePack, hook.request, plan, denoiser)
}

impl ViewfinderDenoisePass {
    /// Взвод: шумодав уже живёт (прошлый взвод или кадр показа) и слой включён — близнецы строятся сразу.
    pub(in crate::vulkan_backend::camera) fn prebuild_levels(
        &mut self,
        channel: &mut crate::vulkan_backend::camera::pipelines::front_levels::FrontLevelsChannel,
    ) {
        if let Some(live) = self.live.as_mut() {
            channel.prebuild(FrontLevelsRoute::DenoisePack, &mut live.denoiser);
        }
    }

    /// Сводка уровней слота после fence в `readout`. Читать нечего, если живого шумодава нет (его заменили или сняли)
    /// или у живого нет близнецов (он создан позже кадра, записавшего сводку: тот кадр ушёл вместе с прежним
    /// шумодавом, и потеря сводки — не отказ чтения).
    pub(in crate::vulkan_backend::camera) fn collect_levels(
        &mut self,
        slot: usize,
        readout: &mut SummaryReadout,
    ) -> Result<FrontLevelsCollect, isp_vulkan::quality::QualityError> {
        match self.live.as_mut() {
            Some(live) if live.denoiser.has_raw_levels_summary() => {
                live.denoiser.collect_raw_levels_summary(slot, readout)
            }
            Some(_) | None => Ok(FrontLevelsCollect::NothingPending),
        }
    }

    /// Тестовый шов: снимает живой шумодав, как это делают смена размера кадра и снятие видеопамяти политикой; следующий
    /// кадр создаст новый, без близнецов со сводкой.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend::camera) fn retire_live_for_tests(&mut self) {
        self.retire_live();
    }
}
