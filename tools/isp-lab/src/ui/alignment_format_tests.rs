//! Тесты текстов вида «Совмещение»: числа доходят до строк, а причины читаются по-русски.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение"
)]

use crate::engine::alignment_api::AlignmentUnavailable;
use camera_motion::{GyroUnavailable, ImageFailure, ImageVerdict, MotionProvenance, NoMotionReason, PixelDistance};
use shell_contract::clock::BoottimeNanos;

use super::*;
use crate::engine::alignment_api::{DifferenceMeans, PreviousFrame, TileCounts};
use crate::engine::api::GapNote;

fn report_with(outcome: AlignmentOutcome) -> AlignmentReport {
    AlignmentReport {
        frame_index: 5,
        previous: Some(PreviousFrame {
            index: 4,
            origin: PreviousFrameOrigin::KeptFromPlayback,
        }),
        gap_before: None,
        gyro_problem: None,
        outcome,
    }
}

fn numbers() -> AlignmentNumbers {
    AlignmentNumbers {
        provenance: MotionProvenance::GyroRefinedByImage,
        expected_error_px: 0.31,
        tiles: Some(TileCounts {
            inliers: 18,
            usable: 22,
            total: 24,
        }),
        residual_px: Some(0.21),
        image_rejected: None,
        gyro_center_shift: Some(PixelShift { dx: 2.9, dy: -1.0 }),
        final_center_shift: PixelShift { dx: 0.3, dy: -0.2 },
        difference: DifferenceMeans {
            aligned_percent: 0.8,
            unaligned_percent: 3.5,
            compared_pixels: 12_345,
        },
    }
}

fn row<'a>(text: &'a AlignmentText, label: &str) -> &'a str {
    &text
        .rows
        .iter()
        .find(|row| row.label == label)
        .unwrap_or_else(|| panic!("нет строки «{label}»: {:?}", text.rows))
        .value
}

#[test]
fn a_measured_answer_shows_every_number_the_owner_asked_for() {
    let text = alignment_text(&report_with(AlignmentOutcome::Measured(Box::new(numbers()))));
    assert_eq!(text.tone, StatusTone::Fine);
    assert_eq!(text.status, "Ответ получен: гироскоп, уточнённый картинкой");
    assert_eq!(row(&text, "Кадры"), "5 и прошлый 4 (кадры шли подряд)");
    assert_eq!(row(&text, "Ожидаемая ошибка"), "0,31 px");
    assert_eq!(
        row(&text, "Плитки"),
        "согласных 18 из годных 22 (всего 24); остаток 0,21 px"
    );
    assert_eq!(row(&text, "Сдвиг у оси: гироскоп"), "3,1 px (x +2,9; y -1,0)");
    assert_eq!(row(&text, "Сдвиг у оси: итог"), "0,4 px (x +0,3; y -0,2)");
    assert_eq!(
        row(&text, "Средняя |разность|"),
        "с совмещением 0,80 %, без 3,50 % белого; в 4,4 раза меньше (сравнено 12345 пикселей уровня 0)"
    );
}

#[test]
fn a_worse_alignment_is_said_plainly_and_a_missing_gyro_is_named() {
    let mut worse = numbers();
    worse.difference.aligned_percent = 4.0;
    worse.gyro_center_shift = None;
    worse.tiles = None;
    worse.residual_px = None;
    let text = alignment_text(&report_with(AlignmentOutcome::Measured(Box::new(worse))));
    assert!(row(&text, "Средняя |разность|").contains("совмещение сделало хуже"));
    assert_eq!(row(&text, "Сдвиг у оси: гироскоп"), "гироскоп ответа не дал");
    assert!(text.rows.iter().all(|row| row.label != "Плитки"));
}

#[test]
fn every_way_to_have_no_answer_names_its_reason_in_russian() {
    let no_previous = alignment_text(&AlignmentReport {
        previous: None,
        ..report_with(AlignmentOutcome::NoPreviousFrame(NoPreviousReason::FirstFrameOfSeries))
    });
    assert_eq!(no_previous.tone, StatusTone::Neutral);
    assert!(
        no_previous.status.contains("первый кадр серии"),
        "{}",
        no_previous.status
    );
    assert_eq!(row(&no_previous, "Кадры"), "5, прошлого нет");

    let after_seek = alignment_text(&report_with(AlignmentOutcome::NoPreviousFrame(
        NoPreviousReason::AfterSeek,
    )));
    assert!(after_seek.status.contains("после перемотки"));

    let unavailable = [
        (
            AlignmentUnavailable::ProfileNotLoaded("файл не найден".to_owned()),
            "Нет профиля движения: файл не найден",
        ),
        (
            AlignmentUnavailable::CameraNotInProfile("7".to_owned()),
            "Камеры 7 нет в профиле движения",
        ),
        (
            AlignmentUnavailable::TimingIncomplete(camera_motion::TimingError::ReadoutSkewMissing),
            "в паспорте кадра нет перекоса затвора",
        ),
        (
            AlignmentUnavailable::Pyramid(ImageFailure::FrameTooSmall),
            "мал для пирамиды",
        ),
        (
            AlignmentUnavailable::UnsupportedLayout("вырезка".to_owned()),
            "Серия не годится для совмещения: вырезка",
        ),
    ];
    for (reason, expected) in unavailable {
        let text = alignment_text(&report_with(AlignmentOutcome::Unavailable(reason)));
        assert_eq!(text.tone, StatusTone::Problem);
        assert!(text.status.contains(expected), "«{}» без «{expected}»", text.status);
    }

    let evidence = NoMotionReason::NoEvidence {
        gyro: GyroUnavailable::Gap {
            missing_from: BoottimeNanos::from_nanos(1_000_000_000),
            missing_to: BoottimeNanos::from_nanos(1_025_000_000),
        },
        image: ImageVerdict::Unreliable(ImageFailure::TooFewInliers {
            inliers: 2,
            usable: 9,
            total: 24,
        }),
    };
    let text = alignment_text(&report_with(AlignmentOutcome::NoMotion(evidence)));
    assert!(text.status.contains("дыра в показаниях 25,0 мс"), "{}", text.status);
    assert!(
        text.status.contains("согласных плиток 2 из 9 годных (всего 24)"),
        "{}",
        text.status
    );

    let too_large = alignment_text(&report_with(AlignmentOutcome::NoMotion(NoMotionReason::TooLarge {
        center_shift: PixelDistance(312.0),
    })));
    assert!(too_large.status.contains("312,0 px"), "{}", too_large.status);

    let blurred = alignment_text(&report_with(AlignmentOutcome::NoMotion(
        NoMotionReason::ExcessiveMotionBlur {
            blur_px: PixelDistance(42.5),
        },
    )));
    assert!(blurred.status.contains("42,5 px"), "{}", blurred.status);
}

#[test]
fn gaps_and_gyro_problems_get_their_own_rows_and_a_disk_read_is_named() {
    let mut report = report_with(AlignmentOutcome::Measured(Box::new(numbers())));
    report.gap_before = Some(GapNote {
        missing_frames: 2,
        reasons: vec!["QueueOverflow".to_owned()],
    });
    report.gyro_problem = Some("файл не читается".to_owned());
    report.previous = Some(PreviousFrame {
        index: 4,
        origin: PreviousFrameOrigin::ReadFromDisk,
    });
    let text = alignment_text(&report);
    assert!(row(&text, "Пропуск записи").contains("пропущено 2 кадра: QueueOverflow"));
    assert_eq!(row(&text, "Гироскоп"), "не прочитан: файл не читается");
    assert!(row(&text, "Кадры").contains("прочитан с диска"));
}

#[test]
fn a_rejected_picture_is_named_with_its_reason() {
    let mut rejected = numbers();
    rejected.provenance = MotionProvenance::Gyro;
    rejected.tiles = None;
    rejected.residual_px = None;
    rejected.image_rejected = Some(ImageFailure::TooFewInliers {
        inliers: 2,
        usable: 5,
        total: 24,
    });
    let text = alignment_text(&report_with(AlignmentOutcome::Measured(Box::new(rejected))));
    assert_eq!(text.status, "Ответ получен: только гироскоп");
    assert!(row(&text, "Картинка").starts_with("отвергнута: "), "{:?}", text.rows);
    // Без отказа строки «Картинка» нет вовсе.
    let accepted = alignment_text(&report_with(AlignmentOutcome::Measured(Box::new(numbers()))));
    assert!(accepted.rows.iter().all(|row| row.label != "Картинка"));
}
