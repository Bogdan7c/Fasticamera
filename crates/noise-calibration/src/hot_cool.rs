//! Сравнение закрытого объектива на горячем телефоне (`lens_covered_hot`) с холодным (`lens_covered`)
//! того же ISO и области: горячие пиксели на мегапиксель, сдвиг чёрного, тёмный хвост.
//!
//! Это описание, а не модель: серии на горячем телефоне в модель шума, в карты дефектов и в ворота не идут.

use serde::Serialize;

use crate::report::{RegionReport, SeriesReport};

/// Тёмные показатели области.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DarkSummary {
    /// Тепловой статус платформы на старте серии.
    pub thermal_status_known: bool,
    /// Пикселей выше медианы позиции хотя бы на +5 DN, на мегапиксель.
    pub above_5_dn_per_megapixel: Option<f64>,
    /// То же для +20 DN.
    pub above_20_dn_per_megapixel: Option<f64>,
    /// Горячих по порогу `k·σ_темн` на мегапиксель.
    pub hot_per_megapixel: f64,
    /// Средний по позициям сдвиг медианы чёрного против статического паспорта, DN.
    pub black_shift_dn: f64,
    /// σ шума тёмного пикселя, DN (среднее по позициям).
    pub dark_sigma_dn: f64,
    /// Доля тёмного хвоста.
    pub tail_fraction: f64,
    /// Отношение дисперсии хвоста к остальным.
    pub tail_to_bulk_variance: Option<f64>,
}

/// Пара «горячая серия против холодной» одной области.
#[derive(Debug, Clone, Serialize)]
pub struct HotCoolComparison {
    /// Камера.
    pub camera: String,
    /// ISO.
    pub iso: u32,
    /// Область.
    pub region: String,
    /// Горячая серия.
    pub hot_series: String,
    /// Тепловой статус горячей серии.
    pub hot_thermal: Option<String>,
    /// Холодная серия.
    pub cool_series: String,
    /// Тепловой статус холодной серии.
    pub cool_thermal: Option<String>,
    /// Показатели на жаре.
    pub hot: DarkSummary,
    /// Показатели на холоде.
    pub cool: DarkSummary,
}

fn summary(series: &SeriesReport, region: &RegionReport) -> Option<DarkSummary> {
    let dark = region.dark.as_ref()?;
    let per_mpix = |level: f64| {
        let megapixels = region.geometry.sample_count() as f64 / 1e6;
        dark.defects
            .excess_counts
            .iter()
            .find(|count| (count.level_dn - level).abs() < 1e-9)
            .map(|count| count.pixels as f64 / megapixels)
    };
    if dark.black.is_empty() {
        return None;
    }
    let positions = dark.black.len() as f64;
    Some(DarkSummary {
        thermal_status_known: series.thermal_status.is_some(),
        above_5_dn_per_megapixel: per_mpix(5.0),
        above_20_dn_per_megapixel: per_mpix(20.0),
        hot_per_megapixel: dark.defects.hot_per_megapixel,
        black_shift_dn: dark.black.iter().map(|c| c.median_minus_static_dn).sum::<f64>() / positions,
        dark_sigma_dn: dark.black.iter().map(|c| c.dark_sigma_dn).sum::<f64>() / positions,
        tail_fraction: dark.tail.tail_fraction,
        tail_to_bulk_variance: dark.tail.tail_to_bulk_variance,
    })
}

/// Сравнивает каждую горячую серию с холодной серией той же камеры и ISO (по областям с одним именем).
/// Если у холодной серии той же камеры и ISO несколько повторов, берётся первая по номеру серии.
pub fn compare_hot_and_cool(series: &[SeriesReport]) -> Vec<HotCoolComparison> {
    let mut comparisons = Vec::new();
    for hot in series.iter().filter(|s| s.scene == "lens_covered_hot") {
        for hot_region in &hot.regions {
            // Холодная серия той же камеры и ISO, у которой есть область с таким именем (вырезки и весь кадр снимались
            // отдельными сериями); из подходящих — первая по номеру серии.
            let cool = series
                .iter()
                .filter(|s| s.scene == "lens_covered" && s.camera == hot.camera && s.iso == hot.iso)
                // Холодная серия обязана иметь тёмные показатели этой области (фильтр ДО выбора первой).
                .filter(|s| s.regions.iter().any(|r| r.name == hot_region.name && r.dark.is_some()))
                .min_by(|a, b| a.series_id.cmp(&b.series_id));
            let Some(cool) = cool else { continue };
            let Some(cool_region) = cool.regions.iter().find(|r| r.name == hot_region.name) else {
                continue;
            };
            if let (Some(hot_summary), Some(cool_summary)) = (summary(hot, hot_region), summary(cool, cool_region)) {
                comparisons.push(HotCoolComparison {
                    camera: hot.camera.clone(),
                    iso: hot.iso,
                    region: hot_region.name.clone(),
                    hot_series: hot.series_id.clone(),
                    hot_thermal: hot.thermal_status.clone(),
                    cool_series: cool.series_id.clone(),
                    cool_thermal: cool.thermal_status.clone(),
                    hot: hot_summary,
                    cool: cool_summary,
                });
            }
        }
    }
    comparisons
}
