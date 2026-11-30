#![allow(clippy::panic, reason = "тест проверяет как раз упавшие рабочие потоки")]

use super::*;

fn entry(series_id: &str) -> SeriesEntry {
    SeriesEntry {
        series_id: series_id.to_owned(),
        scene: "handheld".to_owned(),
        camera: "2".to_owned(),
        kind: "full_frame".to_owned(),
        iso: None,
        exposure_ns: None,
    }
}

/// Серия «не годится»: исход серии, а не паника.
fn unusable(entry: &SeriesEntry) -> MeasureError {
    MeasureError::Unusable {
        series_id: entry.series_id.clone(),
        reason: "тест".to_owned(),
    }
}

#[test]
fn two_panicking_workers_are_a_named_error_not_a_panic_of_the_whole_run() {
    let entries: Vec<SeriesEntry> = ["a", "b", "c", "d"].iter().map(|id| entry(id)).collect();
    // Падают две серии в разных потоках: прежний ранний выход из join отдавал вторую панику scope.
    let outcome = measure_in_parallel(&entries, 4, |entry| {
        if entry.series_id == "a" || entry.series_id == "c" {
            panic!("серия {} упала", entry.series_id);
        }
        Err(unusable(entry))
    });
    match outcome {
        Err(MeasureError::WorkerPanicked { message }) => {
            assert!(message.starts_with("серия "), "{message}");
        }
        other => panic!("ожидалась ошибка упавшего потока, получено {other:?}"),
    }
}

#[test]
fn every_series_gets_its_own_outcome_in_its_own_place() {
    let entries: Vec<SeriesEntry> = ["a", "b", "c"].iter().map(|id| entry(id)).collect();
    let slots = measure_in_parallel(&entries, 2, |entry| Err(unusable(entry))).unwrap();
    let ids: Vec<String> = slots
        .into_iter()
        .map(|slot| match slot {
            Some(Err(MeasureError::Unusable { series_id, .. })) => series_id,
            other => panic!("исход серии потерян: {other:?}"),
        })
        .collect();
    assert_eq!(ids, vec!["a", "b", "c"]);
}

#[test]
fn a_broken_series_is_scoped_to_itself_and_a_profile_typo_to_the_whole_run() {
    assert_eq!(unusable(&entry("a")).scope(), ErrorScope::OneSeries);
    let missing_camera = MeasureError::CameraGeometry {
        series_id: "a".to_owned(),
        source: camera_motion::MotionProfileLookupError::CameraNotInProfile { camera: "9".to_owned() },
    };
    assert_eq!(missing_camera.scope(), ErrorScope::WholeRun);
}
