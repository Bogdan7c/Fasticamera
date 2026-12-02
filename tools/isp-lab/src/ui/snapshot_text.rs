//! Тексты и сравнение снимка без окна (`--snapshot`): то же, что владелец увидел бы в окне, но строками для файла.
//! Чистые функции: берут снимок движка и пользуются теми же подписями, что и окно.

use denoise_metrics::Zone;

use crate::config::StartView;
use crate::engine::api::{Comparison, EngineSnapshot};
use crate::engine::measure_api::MeasuresState;

use super::alignment_format::alignment_text;
use super::comparison_mode::ComparisonMode;
use super::format::{decimal, frame_counter, frame_facts, gap_label, series_lines, timing_line};
use super::measures_format::{measure_lines, zone_title};
use super::stage_outcome_format::{COUNT_MAP_LEGEND, builtin_stage_title, stage_report_lines};

/// Положение шторки в снимке: посередине, как при запуске окна.
const SNAPSHOT_SHUTTER_SPLIT: f32 = 0.5;

/// Сравнение, которое окно выбрало бы для стартового вида.
pub fn snapshot_comparison(view: StartView) -> Comparison {
    ComparisonMode::from_start_view(view).comparison(SNAPSHOT_SHUTTER_SPLIT)
}

/// Сколько кадров движок обработал за снимок и за какое время (разбег памяти стадий + показанный кадр).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcessingSpeed {
    /// Кадров обработано (разбег и показанный).
    pub frames: u64,
    /// Секунд от просьбы кадра до готовой картинки.
    pub seconds: f64,
}

impl ProcessingSpeed {
    /// Кадров в секунду (`None` — время нулевое).
    pub fn frames_per_second(&self) -> Option<f64> {
        (self.seconds > 0.0).then(|| self.frames as f64 / self.seconds)
    }
}

/// Что было снято, кроме снимка движка: сравнение и скорость обработки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapshotRun {
    /// Сравнение (вид) снимка.
    pub comparison: Comparison,
    /// Скорость обработки кадров снимка (`None` — не мерили).
    pub speed: Option<ProcessingSpeed>,
}

/// Текст снимка: серия, кадр, стадии наборов (исходы, память), скорость, время сторон, числа вкладки «Совмещение»
/// (если вид показан), ошибка движка (если есть).
pub fn snapshot_text(snapshot: &EngineSnapshot, run: &SnapshotRun) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(series) = &snapshot.series {
        lines.extend(series_lines(series));
        if let Some(frame) = &snapshot.frame {
            lines.push(format!(
                "{} · {}",
                frame_counter(frame.index, series.frames_written),
                frame_facts(frame)
            ));
            if let Some(gap) = &frame.gap_before {
                lines.push(gap_label(gap));
            }
        }
    }
    let stage_lines = stage_report_lines(snapshot, builtin_stage_title);
    if !stage_lines.is_empty() {
        lines.push(String::new());
        lines.extend(stage_lines);
    }
    let shows_count_map = [run.comparison.left, run.comparison.right]
        .iter()
        .any(|source| source.count_map_slot().is_some());
    if shows_count_map {
        lines.push(COUNT_MAP_LEGEND.to_owned());
    }
    if let Some(speed) = run.speed {
        let rate = speed
            .frames_per_second()
            .map_or_else(|| "—".to_owned(), |rate| super::format::decimal(rate, 1));
        lines.push(format!(
            "Обработка: {} {} за {} с — {rate} к/с (разбег памяти и показанный кадр, с чтением с диска)",
            speed.frames,
            super::format::plural(speed.frames, "кадр", "кадра", "кадров"),
            super::format::decimal(speed.seconds, 2)
        ));
    }
    if !snapshot.timings.is_empty() {
        lines.push(String::new());
        lines.extend(snapshot.timings.iter().map(timing_line));
    }
    match &snapshot.alignment {
        Some(report) => {
            let text = alignment_text(report);
            lines.push(String::new());
            lines.push(format!("Совмещение: {}", text.status));
            lines.extend(text.rows.iter().map(|row| format!("{}: {}", row.label, row.value)));
        }
        None => lines.push("Совмещение: вид не показан".to_owned()),
    }
    match &snapshot.measures {
        MeasuresState::Finished(table) => {
            lines.push(String::new());
            lines.push(format!(
                "Меры шумодава (кадров {}, эталон {}, мс/кадр {}) · {}",
                table.measured_frames,
                table.reference_frames,
                decimal(table.milliseconds_per_measured_frame, 1),
                Zone::ALL.map(zone_title).join(" | ")
            ));
            for row in measure_lines(table) {
                lines.push(format!("{}: {}", row.label, row.cells.join(" | ")));
            }
        }
        MeasuresState::Failed(reason) => {
            lines.push(format!("Меры шумодава: ошибка — {reason}"));
        }
        MeasuresState::Idle | MeasuresState::Running(_) | MeasuresState::Interrupted(_) => {}
    }
    if let Some(error) = &snapshot.error {
        lines.push(format!("ОШИБКА: {error}"));
    }
    lines.join("\n") + "\n"
}
