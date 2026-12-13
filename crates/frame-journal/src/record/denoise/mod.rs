//! Записи слоя «Denoise & Motion» (сессия 04, FR32, FR33): решение шумодава по кадру и итог совмещения на GPU.
//!
//! Обе записи — значения фиксированного размера без кучи (`Copy`): они едут по полосе `processing` приёмника без
//! аллокации. Базовые события шумодава (`denoise_reset`, `denoise_gpu_reset`) живут в основе (`EventRecord`), а не
//! здесь: они пишутся при любом наборе слоёв.
//!
//! Карта файлов: `vocab` — закрытые словари; `frame` — `denoise_frame`; `align` — `denoise_align`.

mod align;
mod frame;
mod vocab;

use serde::Serialize;

pub use align::{DENOISE_ALIGN_TILE_CAPACITY, DenoiseAlignRecord, DenoiseAlignTile, DenoiseAlignTiles};
pub use frame::{
    DenoiseFold, DenoiseFrameRecord, DenoiseHistory, DenoiseKnobs, DenoiseLayersOn, DenoiseNoise, DenoisePolicy,
    DenoiseRestart, DenoiseSpatialKnobs, DenoiseTemporalKnobs,
};
pub use vocab::{
    DenoiseAlignModel, DenoiseAlignStatus, DenoiseAnchorMissing, DenoiseContext, DenoiseFoldAlignment,
    DenoiseNoiseSource, DenoiseOutcome, DenoisePlannedGpuMode, DenoisePolicyState, DenoiseResetCause,
    DenoiseRestartReason, DenoiseSpatialMode, DenoiseStrength, DenoiseTileStatus,
};

/// Запись слоя `denoise`. Вид записи — внутренний тег `k`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "запись горячего пути обязана быть значением без кучи: вынос в Box добавил бы аллокацию на каждую отдачу"
)]
pub enum DenoiseRecord {
    DenoiseFrame(DenoiseFrameRecord),
    DenoiseAlign(DenoiseAlignRecord),
}

impl DenoiseRecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::DenoiseFrame(_) => "denoise_frame",
            Self::DenoiseAlign(_) => "denoise_align",
        }
    }
}
