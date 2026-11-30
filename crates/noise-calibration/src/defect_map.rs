//! Карты дефектных пикселей: откуда берётся список горячих и «застрявших» пикселей для исключения из корзин.
//!
//! Модель шума описывает НОРМАЛЬНЫЕ пиксели; дефекты убирает отдельная стадия. Карту строит закрытый
//! объектив: чем дефект виден только в темноте (горячие пиксели), тем он и найден. Правило выбора карты для
//! серии камеры `C`, ISO `I` и области `R`:
//! 1. серия закрытого объектива сама берёт карту из себя ([`DefectMapSource::OwnSeries`]);
//! 2. иначе — тёмная серия той же камеры, того же ISO и области с тем же именем
//!    ([`DefectMapSource::SameIso`]);
//! 3. иначе — тёмная серия той же камеры с ближайшим по логарифму ISO (при равенстве — выше: горячих с ISO
//!    становится больше, лучше исключить лишнее, чем оставить дефект) ([`DefectMapSource::NearestIso`]);
//! 4. иначе карты нет ([`DefectMapSource::NoMap`]): явный исход, пиксели не исключаются.
//!
//! Область тёмной серии с тем же именем, но другим прямоугольником — ошибка
//! ([`crate::error::CalibrationError::DefectMapGeometry`]): координаты карты к такому кадру не относятся.

use serde::Serialize;

use crate::dark::defect_flags;
use crate::error::CalibrationError;
use crate::geometry::PlaneGeometry;
use crate::loader::LoadedSeries;
use crate::settings::AnalysisSettings;
use crate::temporal::SplitAccumulators;

/// Откуда взята карта дефектов области.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum DefectMapSource {
    /// Серия закрытого объектива: карта из неё самой.
    OwnSeries,
    /// Тёмная серия того же ISO.
    SameIso {
        /// Серия-источник.
        from_series: String,
    },
    /// Тёмная серия ближайшего ISO.
    NearestIso {
        /// ISO серии-источника.
        iso: u32,
        /// Серия-источник.
        from_series: String,
    },
    /// Подходящей тёмной серии нет; пиксели не исключались.
    NoMap,
    /// Исключение выключено настройкой.
    Disabled,
}

/// Что ближе к `target` по логарифму ISO: `a` или `b`. Сравнение точное, в целых числах: расстояние по
/// логарифму — это отношение большего к меньшему, и отношения сравниваются перекрёстным умножением.
/// Через `f64::ln` ничья 100 и 400 вокруг 200 расходилась бы на ULP, и правило «при равенстве — выше»
/// не гарантировалось бы.
fn log_distance_order(a: u32, b: u32, target: u32) -> std::cmp::Ordering {
    let ratio = |iso: u32| {
        let (iso, target) = (u64::from(iso.max(1)), u64::from(target.max(1)));
        (iso.max(target), iso.min(target))
    };
    let ((hi_a, lo_a), (hi_b, lo_b)) = (ratio(a), ratio(b));
    (hi_a * lo_b).cmp(&(hi_b * lo_a))
}

/// Карта дефектов одной области тёмной серии.
#[derive(Debug, Clone)]
pub struct DefectMapEntry {
    camera: String,
    iso: u32,
    series_id: String,
    region_name: String,
    geometry: PlaneGeometry,
    flags: Vec<bool>,
}

/// Найденная карта: флаги дефектов и происхождение.
#[derive(Debug, Clone)]
pub struct FoundDefectMap<'a> {
    /// `true` — пиксель дефектный.
    pub flags: &'a [bool],
    /// Откуда карта.
    pub source: DefectMapSource,
}

/// Все карты дефектов набора серий.
#[derive(Debug, Clone, Default)]
pub struct DefectMaps {
    entries: Vec<DefectMapEntry>,
}

impl DefectMaps {
    /// Карты областей загруженной серии закрытого объектива.
    pub fn add_dark_series(&mut self, loaded: &LoadedSeries, iso: u32, settings: &AnalysisSettings) {
        let white = loaded.facts.levels.white.round().clamp(0.0, f64::from(u16::MAX)) as u16;
        for region in &loaded.regions {
            let stats = SplitAccumulators::accumulate(region.geometry, &region.frames, white, |_| None)
                .all()
                .finish();
            self.entries.push(DefectMapEntry {
                camera: loaded.entry.camera.clone(),
                iso,
                series_id: loaded.entry.series_id.clone(),
                region_name: region.name.clone(),
                geometry: region.geometry,
                flags: defect_flags(&stats, settings),
            });
        }
    }

    /// Карта для области `region_name` с геометрией `geometry` серии `series_id` камеры `camera`, ISO `iso`.
    pub fn lookup(
        &self,
        camera: &str,
        iso: u32,
        series_id: &str,
        region_name: &str,
        geometry: PlaneGeometry,
    ) -> Result<Option<FoundDefectMap<'_>>, CalibrationError> {
        let candidates = self
            .entries
            .iter()
            .filter(|entry| entry.camera == camera && entry.region_name == region_name);
        // Ближайший ISO по логарифму; при равенстве — выше. Своя серия выигрывает у любой другой с тем же ISO.
        let best = candidates.min_by(|a, b| {
            log_distance_order(a.iso, b.iso, iso)
                .then_with(|| (a.series_id != series_id).cmp(&(b.series_id != series_id)))
                .then_with(|| b.iso.cmp(&a.iso))
        });
        let Some(entry) = best else { return Ok(None) };
        if entry.geometry != geometry {
            return Err(CalibrationError::DefectMapGeometry {
                series_id: series_id.to_owned(),
                region: region_name.to_owned(),
                map_series: entry.series_id.clone(),
            });
        }
        let source = if entry.series_id == series_id {
            DefectMapSource::OwnSeries
        } else if entry.iso == iso {
            DefectMapSource::SameIso {
                from_series: entry.series_id.clone(),
            }
        } else {
            DefectMapSource::NearestIso {
                iso: entry.iso,
                from_series: entry.series_id.clone(),
            }
        };
        Ok(Some(FoundDefectMap {
            flags: &entry.flags,
            source,
        }))
    }
}

#[cfg(test)]
#[path = "defect_map_tests.rs"]
mod tests;
