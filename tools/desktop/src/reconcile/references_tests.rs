//! Полнота сверки эталонов: настоящие файлы эталонов в двух папках, без видеокарты.

use std::path::Path;

use raw_series::reference::{
    ReferenceFrameInfo, ReferenceGamut, ReferenceKey, ReferencePixelFormat, ReferenceSkipReason, ReferenceTransfer,
    ReferenceWriter,
};

use super::*;
use crate::reconcile::Tolerances;
use crate::reconcile::tolerances::TOLERANCES_FILE_NAME;
use crate::test_dirs::ScratchDir;

fn key(frame: usize) -> ReferenceKey {
    ReferenceKey {
        sequence: frame as u64,
        sensor_ns: 1000 + frame as i64,
    }
}

fn write(directory: &Path, frames: &[usize], skipped: &[usize]) {
    std::fs::create_dir_all(directory).expect("папка");
    let mut writer = ReferenceWriter::create(directory, u64::MAX).expect("эталоны");
    for frame in frames {
        let info = ReferenceFrameInfo {
            key: key(*frame),
            width: 2,
            height: 1,
            format: ReferencePixelFormat::A2b10g10r10Unorm,
            gamut: ReferenceGamut::Srgb,
            transfer: ReferenceTransfer::Sdr,
        };
        writer.write_frame(info, &[7; 8]).expect("кадр");
    }
    for frame in skipped {
        writer
            .record_skip(key(*frame), ReferenceSkipReason::BuffersBusy)
            .expect("пропуск");
    }
}

/// Сверка сцены с эталонами `phone` и прогона с кадрами `port` (`None` — прогон эталонов не снимал). Разгон — 2 кадра.
fn run(phone: &[usize], port: Option<&[usize]>) -> ReferencesReport {
    run_with_skip(phone, &[], port)
}

/// То же, где кадры `skipped` телефон не сохранил.
fn run_with_skip(phone: &[usize], skipped: &[usize], port: Option<&[usize]>) -> ReferencesReport {
    run_judged(phone, skipped, port, &[])
}

/// То же, где кадры `consequences` — «следствие разной модели».
fn run_judged(phone: &[usize], skipped: &[usize], port: Option<&[usize]>, consequences: &[usize]) -> ReferencesReport {
    let scratch = ScratchDir::new("references").expect("папка");
    let (scene, run_dir) = (scratch.path().join("scene"), scratch.path().join("run"));
    write(&scene, phone, skipped);
    std::fs::create_dir_all(&run_dir).expect("папка");
    if let Some(port) = port {
        write(&run_dir, port, &[]);
    }
    let sensor_ns: Vec<i64> = (0..30).map(|frame| key(frame).sensor_ns).collect();
    let tolerances = Tolerances::load(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("config")
            .join(TOLERANCES_FILE_NAME),
    )
    .expect("допуски репозитория");
    compare_reference_frames(
        &scene,
        &run_dir,
        &ComparableFrames {
            sensor_ns: &sensor_ns,
            first_useful: Some(2),
            hole_from: None,
            model_consequences: &consequences.iter().copied().collect(),
        },
        &tolerances.reference_frames,
    )
}

#[test]
fn one_pair_out_of_nineteen_references_is_partial() {
    let phone: Vec<usize> = (2..21).collect();
    let report = run(&phone, Some(&[2]));
    assert!(
        matches!(report.verdict, ReferencesVerdict::Partial { .. }),
        "{report:?}"
    );
    assert_eq!((report.compared, report.port_missing, report.phone_skipped), (1, 18, 0));
}

#[test]
fn a_run_without_references_is_partial_when_the_scene_has_them() {
    let report = run(&[0, 4, 5], None);
    assert!(
        matches!(report.verdict, ReferencesVerdict::Partial { .. }),
        "{report:?}"
    );
    // Кадр 0 — разгон: пары от него никто не ждал.
    assert_eq!((report.compared, report.port_missing), (0, 2));
}

#[test]
fn a_scene_without_references_has_nothing_to_compare() {
    let report = run(&[], None);
    assert!(
        matches!(report.verdict, ReferencesVerdict::NothingToCompare { .. }),
        "{report:?}"
    );
}

#[test]
fn a_reference_the_phone_skipped_is_counted_apart_and_keeps_the_verdict() {
    let report = run_with_skip(&[4, 5], &[6], Some(&[4, 5]));
    assert_eq!(report.verdict, ReferencesVerdict::Matched, "{report:?}");
    assert_eq!((report.compared, report.port_missing, report.phone_skipped), (2, 0, 1));
}

#[test]
fn a_reference_on_a_consequence_frame_is_shown_apart_from_the_verdict() {
    let report = run_judged(&[4, 5], &[], Some(&[4, 5]), &[5]);
    assert_eq!((report.compared, report.model_consequences), (1, 1), "{report:?}");
    assert!(
        matches!(report.frames[1].status, ReferenceStatus::ModelConsequence { .. }),
        "{report:?}"
    );
}
