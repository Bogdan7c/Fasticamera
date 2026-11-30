//! Тексты и сравнение снимка без окна (`--snapshot`): то же, что владелец увидел бы в окне, но строками для файла.
//! Чистые функции: берут снимок движка и пользуются теми же подписями, что и окно.

use crate::config::StartView;
use crate::engine::api::{Comparison, EngineSnapshot};

use super::alignment_format::alignment_text;
use super::comparison_mode::ComparisonMode;
use super::format::{frame_counter, frame_facts, gap_label, series_lines};

/// Положение шторки в снимке: посередине, как при запуске окна.
const SNAPSHOT_SHUTTER_SPLIT: f32 = 0.5;

/// Сравнение, которое окно выбрало бы для стартового вида.
pub fn snapshot_comparison(view: StartView) -> Comparison {
    ComparisonMode::from_start_view(view).comparison(SNAPSHOT_SHUTTER_SPLIT)
}

/// Текст снимка: серия, кадр, числа вкладки «Совмещение» (если вид показан), ошибка движка (если есть).
pub fn snapshot_text(snapshot: &EngineSnapshot) -> String {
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
    match &snapshot.alignment {
        Some(report) => {
            let text = alignment_text(report);
            lines.push(String::new());
            lines.push(format!("Совмещение: {}", text.status));
            lines.extend(text.rows.iter().map(|row| format!("{}: {}", row.label, row.value)));
        }
        None => lines.push("Совмещение: вид не показан".to_owned()),
    }
    if let Some(error) = &snapshot.error {
        lines.push(format!("ОШИБКА: {error}"));
    }
    lines.join("\n") + "\n"
}
