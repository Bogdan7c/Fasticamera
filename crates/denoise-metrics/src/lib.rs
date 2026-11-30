//! Меры качества шумодава в линейных значениях мозаики (план denoise, сессия 03).
//!
//! Требование владельца «шумодав не убивает детали и тени» должно быть цифрой, а не мнением.
//! Эталон «чистого кадра» — среднее N кадров неподвижной серии; «до» — кадр без обработки;
//! «после» — кадр после стадии шумодава. Всё считается до демозаика, тона и вида.
//!
//! Устройство:
//! - `plane` — мозаика и разбор на квадраты 2×2 (яркость и два цветоразностных значения);
//! - `reference` — накопление эталона и оценка его собственного остаточного шума;
//! - `zones` — зоны яркости (глубокие тени, тени, середина, света) и их границы;
//! - `meter` — измеритель пары «до/после»: остаточный шум, фактура, цветные пятна, сдвиг среднего;
//! - `flicker` — мерцание по серии кадров;
//! - `integral` — размытие через префиксные суммы (внутренняя часть).
//!
//! Crate — лист: только `std` и `thiserror`, чтобы стенд на ПК и будущие проверки продукта
//! звали одну и ту же математику.

mod error;
mod flicker;
mod integral;
mod measurement;
mod measures;
mod meter;
mod plane;
mod reference;
mod settings;
mod zone_sums;
mod zones;

#[cfg(test)]
mod synthetic;

pub use error::MetricsError;
pub use flicker::{FlickerAccumulator, FlickerReport, ZoneFlicker};
pub use measurement::{Measurement, Unavailable};
pub use measures::{ChannelShift, ColorBlotches, FrameMeasures, MeanShift, ResidualNoise, ZoneMeasures};
pub use meter::FrameMeter;
pub use plane::{CfaChannel, CfaLayout, MosaicPlane, PlaneShape, QuadPlanes};
pub use reference::{CleanReference, ReferenceBuilder};
pub use settings::{
    DEFAULT_COLOR_BLOTCH_RADIUS, DEFAULT_FLAT_HIGH_PASS_RMS_LIMIT, DEFAULT_FLATNESS_RADIUS,
    DEFAULT_MIN_ZONE_MEAN_FOR_RELATIVE, DEFAULT_TEXTURE_RADIUS, MeasureSettings, QuadRadius,
};
pub use zones::{
    DEFAULT_DEEP_SHADOWS_UPPER, DEFAULT_MIDTONES_UPPER, DEFAULT_SHADOWS_UPPER, ZONE_COUNT, Zone, ZoneMap,
    ZoneThresholds,
};
