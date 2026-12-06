//! Адаптивная политика шумодава (`denoise` 10c, `DN111`, `DN113`, `DN118`–`DN121`).
//!
//! Чистый модуль без GPU, UI и привязки к Android: решает, какие слои шумодава активны на кадре
//! (`HotPixels`, `Anchored CR5`, `Image alignment`, `Spatial`), опираясь на:
//! * контекст кадра (`Viewfinder`, `StillSingle`, `StillBurst`, `Video1080p`, `Video4k30`, `Video4k60`);
//! * политику пользователя (`Auto` с пресетом `Balanced / Quality / Eco` или `Manual` с 4 независимыми слоями);
//! * чувствительность `ISO`, сводку глубоких теней гистограммы AE и время удержания (`dwell time`).
//!
//! # Ключевые инварианты
//! 1. **Одиночный снимок (`StillSingle`) всегда получает полный шумодав (`DN118`):** даже на ярком свету
//!    при `ISO 100` дневной bypass видоискателя на него не распространяется.
//! 2. **Временной слой `Temporal` в `Auto` не дёргается по движению камеры (`10b` / `DN118`):** после `10b`
//!    скользящий keyframe, `SoftRebase` и одноцикловый `Smart Chroma` чисто отрабатывают проводки.
//! 3. **Дневной bypass видоискателя — только целиком (`dp_split`):** на `CPH2447` (`Adreno 740`) даже
//!    `Temporal-only + Align` удерживает GPU выше нижней ступени напряжения (`~950 мА`), поэтому экономию
//!    `~335 мА` даёт только полный пропуск проходов шумодава (`5,0 мс` / `~620 мА`).
//! 4. **VRAM сохраняется на границе (`KeepAllocated`):** при входе в дневной или burst-bypass буферы
//!    `FusedDenoiser` (~`60 МиБ`) не освобождаются мгновенно, чтобы избежать фризов переаллокации;
//!    освобождение (`Release`) происходит только при явном ручном `Off` или после долгого простоя в bypass.

pub mod config;
pub mod tracker;

#[cfg(test)]
mod tests;

pub use config::{AutoPolicyPreset, AutoPresetThresholds, DenoisePolicyConfig, PolicyConfigError};
pub use tracker::{
    ActiveDenoiseLayers, DenoiseContext, DenoisePolicyMode, LayerState, ManualDenoiseLayers, PolicyFrameFacts,
    ShadowHistogramSummary, ShadowObservation, ViewfinderPolicyDecision, ViewfinderPolicyState,
    ViewfinderPolicyTracker, VramRetention, resolve_context_layers,
};
