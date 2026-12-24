//! Разбор списков выгрузки и перевод их в номера кадров материала.

use replay_camera::PhoneQueue;
use replay_camera::playback::playlist::Shot;

use super::*;

/// Материал из кадров, снятых через 10, 10, 50 и 10 мс (с дырой посередине).
fn playlist() -> Playlist {
    let shots = [1_000, 1_010, 1_020, 1_070, 1_080]
        .into_iter()
        .map(|milliseconds| Shot {
            run: 0,
            item: 0,
            scene_ns: milliseconds * 1_000_000,
            recorded_frame_number: None,
            gaps_before: Vec::new(),
            phone_queue: PhoneQueue::Kept,
        })
        .collect();
    Playlist {
        shots,
        ..Playlist::default()
    }
}

fn resolve(frames: &str, times: &str) -> Result<ExportSelection, SelectionError> {
    let mut picks = Vec::new();
    if !frames.is_empty() {
        picks.extend(parse_frame_list(frames).unwrap());
    }
    if !times.is_empty() {
        picks.extend(parse_time_list(times).unwrap());
    }
    ExportSelection::resolve(&picks, &playlist())
}

fn listed(numbers: &[u64]) -> ExportSelection {
    ExportSelection::Listed(numbers.iter().copied().collect())
}

#[test]
fn numbers_ranges_and_moments_become_frame_numbers_without_repeats() {
    assert_eq!(resolve("3,0..1,1", ""), Ok(listed(&[0, 1, 3])));
    // 14 мс ближе к кадру 1 (10 мс), 16 мс — к кадру 2 (20 мс); в дыре — ближайший по времени.
    assert_eq!(resolve("", "0.014"), Ok(listed(&[1])));
    assert_eq!(resolve("", "0.016"), Ok(listed(&[2])));
    assert_eq!(resolve("", "0.050"), Ok(listed(&[3])));
    // Отрезок как у `--time`: начало входит, конец нет.
    assert_eq!(resolve("", "0.01..0.07"), Ok(listed(&[1, 2])));
    assert_eq!(resolve("4", "0"), Ok(listed(&[0, 4])));
    assert_eq!(resolve("1,all", ""), Ok(ExportSelection::All));
}

#[test]
fn what_the_material_does_not_have_is_refused_by_name() {
    assert_eq!(
        resolve("2..9", ""),
        Err(SelectionError::NoSuchFrame { frame: 5, frames: 5 })
    );
    assert!(matches!(resolve("", "3"), Err(SelectionError::NoSuchMoment { .. })));
    assert!(matches!(
        resolve("", "0.03..0.06"),
        Err(SelectionError::EmptySpan { .. })
    ));
}

#[test]
fn broken_lists_are_not_parsed() {
    for text in ["", "1,", "5..2", "x", "-1", "1..", "All"] {
        assert_eq!(parse_frame_list(text), None, "{text}");
    }
    for text in ["", "2..1", "1..1", "-1", "x", "1,,2"] {
        assert_eq!(parse_time_list(text), None, "{text}");
    }
}
