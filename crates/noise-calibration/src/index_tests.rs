//! Тесты разбора и отбора индекса серий.

use std::path::Path;

use super::*;

const SAMPLE: &str = "series_id\tscene\tcamera\tkind\tiso\texposure_ns\n\
a_cam2\tflat_field\t2\tcrops\t100\t16000000\n\
b_cam2\tlens_covered\t2\tcrops\t100\t16000000\n\
c_cam2\ttexture_shadows\t2\tcrops\t100\t16000000\n\
d_cam1\tflat_field_bright\t1\tfull_frame\t400\t4000000\n";

fn entries() -> Vec<SeriesEntry> {
    parse_index(SAMPLE, Path::new("INDEX.tsv")).unwrap()
}

#[test]
fn rows_are_parsed_into_typed_fields_and_header_is_skipped() {
    let parsed = entries();
    assert_eq!(parsed.len(), 4);
    assert_eq!(parsed[0].series_id, "a_cam2");
    assert_eq!(parsed[0].iso, Some(100));
    assert_eq!(parsed[0].exposure_ns, Some(16_000_000));
    assert_eq!(parsed[3].camera, "1");
    assert_eq!(parsed[3].scene_kind(), SceneKind::FlatField);
    assert_eq!(parsed[1].scene_kind(), SceneKind::ClosedLens);
    assert_eq!(parsed[2].scene_kind(), SceneKind::Other);
}

#[test]
fn auto_values_are_kept_as_unknown_not_as_zero() {
    let text = "a\ttexture_shadows\t2\tfull_frame\tauto\tauto\n";
    let parsed = parse_index(text, Path::new("x")).unwrap();
    assert_eq!(parsed[0].iso, None);
    assert_eq!(parsed[0].exposure_ns, None);
}

#[test]
fn broken_numbers_and_columns_report_the_line() {
    let wrong_iso = "a\tflat_field\t2\tcrops\tabc\t1\n";
    match parse_index(wrong_iso, Path::new("x")) {
        Err(CalibrationError::IndexSyntax { line, .. }) => assert_eq!(line, 1),
        other => panic!("ожидалась ошибка синтаксиса, получено {other:?}"),
    }
    let short = "series_id\tscene\tcamera\tkind\tiso\texposure_ns\na\tflat_field\n";
    match parse_index(short, Path::new("x")) {
        Err(CalibrationError::IndexSyntax { line, .. }) => assert_eq!(line, 2),
        other => panic!("ожидалась ошибка синтаксиса, получено {other:?}"),
    }
}

#[test]
fn scene_filter_picks_only_named_scenes_and_default_skips_unsupported_ones() {
    let by_scene = select_series(
        &entries(),
        &SeriesSelection {
            scenes: vec!["lens_covered".to_owned()],
            series_ids: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(
        by_scene.iter().map(|e| e.series_id.as_str()).collect::<Vec<_>>(),
        ["b_cam2"]
    );

    let by_default = select_series(&entries(), &SeriesSelection::default()).unwrap();
    assert_eq!(
        by_default.iter().map(|e| e.series_id.as_str()).collect::<Vec<_>>(),
        ["a_cam2", "b_cam2", "d_cam1"]
    );
}

#[test]
fn explicit_series_ids_win_over_scenes_and_unknown_ids_fail() {
    let chosen = select_series(
        &entries(),
        &SeriesSelection {
            scenes: vec!["lens_covered".to_owned()],
            series_ids: vec!["c_cam2".to_owned()],
        },
    )
    .unwrap();
    assert_eq!(chosen[0].series_id, "c_cam2");

    let missing = select_series(
        &entries(),
        &SeriesSelection {
            scenes: Vec::new(),
            series_ids: vec!["nope".to_owned()],
        },
    );
    assert!(matches!(missing, Err(CalibrationError::SeriesNotInIndex { .. })));
}
