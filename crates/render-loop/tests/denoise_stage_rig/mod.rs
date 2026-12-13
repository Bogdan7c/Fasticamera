//! Стенд сводок стадий шумодава (flight-recorder 04, пакет P4): журнал со слоем «Denoise & Motion», сцены с известным
//! движением и разбор записей `shader_summary` по зонам.

#![allow(
    dead_code,
    clippy::expect_used,
    clippy::panic,
    reason = "общий стенд интеграционных тестов: каждый тест берёт своё подмножество помощников"
)]

pub mod scenes;

use std::collections::BTreeMap;

use frame_journal::{JournalConfig, JournalDesired, JournalLayer, JournalSummaryGrid, LayerSet, SummaryGridSide};

use crate::flight_journal_rig::{JournalFile, JournalProbe};
use crate::flight_summary_rig::{Summary, summaries_of_stage};

/// Имена стадий шумодава в журнале.
pub const STAGES: [&str; 4] = ["denoise_hot", "denoise_temporal", "denoise_readout", "denoise_spatial"];

/// Журнал со слоями `layers` и сеткой зон `grid_side`: очереди с запасом под ~10 записей на кадр (потерь быть не должно,
/// тест проверяет `records_lost == 0`).
pub fn probe(label: &str, layers: LayerSet, grid_side: u32) -> JournalProbe {
    let side = SummaryGridSide::new(grid_side).expect("сторона сетки в пределах журнала");
    JournalProbe::recording_with(
        label,
        JournalDesired::enabled(layers).with_summary_grid(JournalSummaryGrid::square(side)),
        JournalConfig {
            processing_queue_capacity: 4096,
            summary_queue_capacity: 512,
            ..JournalProbe::quick_config()
        },
    )
}

/// Только слой шумодава.
pub fn denoise_only() -> LayerSet {
    LayerSet::empty().with(JournalLayer::Denoise)
}

/// Слой шумодава и соседний слой «Обработка и зум» (вместе с ним идут `zoom_plan`, `processing_params`, уровни).
pub fn denoise_and_processing() -> LayerSet {
    denoise_only().with(JournalLayer::ProcessingZoom)
}

/// Сводки стадии по номеру кадра.
pub fn by_seq(file: &JournalFile, stage: &str) -> BTreeMap<u64, Summary> {
    let mut result = BTreeMap::new();
    for summary in summaries_of_stage(file, stage) {
        let seq = summary.seq;
        assert!(
            result.insert(seq, summary).is_none(),
            "две сводки стадии {stage} на кадре {seq}"
        );
    }
    result
}

/// Доля поля `numerator` от числа ячеек зоны, по зонам (строка за строкой).
pub fn zone_shares(summary: &Summary, numerator: &str) -> Vec<f64> {
    let values = summary.field(numerator);
    let mut shares = Vec::with_capacity(values.len());
    for row in 0..summary.rows {
        for column in 0..summary.columns {
            let index = usize::try_from(row * summary.columns + column).expect("зона");
            let cells = summary.zone_pixels(column, row).max(1);
            shares.push(values[index] as f64 / cells as f64);
        }
    }
    shares
}

/// Сумма поля по всем зонам.
pub fn total(summary: &Summary, field: &str) -> u64 {
    summary.field(field).iter().sum()
}

/// Запись `kind` кадра `seq` (первая).
pub fn record_of<'a>(file: &'a JournalFile, kind: &str, seq: u64) -> &'a serde_json::Value {
    file.of_kind(kind)
        .into_iter()
        .find(|record| record["seq"].as_u64() == Some(seq))
        .unwrap_or_else(|| panic!("записи `{kind}` кадра {seq} нет"))
}

/// Прямоугольник сенсора `rect` (`[x0, y0, x1, y1)`) в ячейках выхода: `crop` — окно чтения на сенсоре
/// (`zoom_plan.crop`: `[x, y, w, h]`), `output_cells` — размер выхода в ячейках. Выход шумодава лежит в ориентации
/// сенсора (поворот делает ISP позже), поэтому перевод — масштаб и сдвиг.
pub fn cells_of_sensor_rect(crop: [f64; 4], output_cells: [f64; 2], rect: [f64; 4]) -> [f64; 4] {
    let (scale_x, scale_y) = (output_cells[0] / crop[2], output_cells[1] / crop[3]);
    [
        (rect[0] - crop[0]) * scale_x,
        (rect[1] - crop[1]) * scale_y,
        (rect[2] - crop[0]) * scale_x,
        (rect[3] - crop[1]) * scale_y,
    ]
}

/// Какая доля зоны `zone` (`[x0, y0, x1, y1)` в ячейках) лежит внутри прямоугольника `rect` (в ячейках).
pub fn coverage_of_zone(zone: [u64; 4], rect: [f64; 4]) -> f64 {
    let zone = zone.map(|value| value as f64);
    let width = (zone[2].min(rect[2]) - zone[0].max(rect[0])).max(0.0);
    let height = (zone[3].min(rect[3]) - zone[1].max(rect[1])).max(0.0);
    let area = (zone[2] - zone[0]) * (zone[3] - zone[1]);
    if area <= 0.0 { 0.0 } else { width * height / area }
}

/// Окно чтения (`zoom_plan.crop`) и размер выхода в ячейках кадра `seq`.
pub fn plan_of(file: &JournalFile, seq: u64) -> ([f64; 4], [f64; 2]) {
    let plan = record_of(file, "zoom_plan", seq);
    let numbers = |name: &str| -> Vec<f64> {
        plan[name]
            .as_array()
            .unwrap_or_else(|| panic!("`{name}` не массив в {plan}"))
            .iter()
            .map(|value| value.as_f64().expect("число"))
            .collect()
    };
    let crop = numbers("crop");
    let cells = numbers("output_cells");
    ([crop[0], crop[1], crop[2], crop[3]], [cells[0], cells[1]])
}
