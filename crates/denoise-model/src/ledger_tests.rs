use std::time::Duration;

use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::ids::CameraId;
use camera_motion::{GyroUnavailable, ImageVerdict, StreamEpoch, TargetToReference};
use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

use super::*;
use crate::plane::PlaneOrigin;

/// Факты кадра, которыми тест управляет по полям.
struct Frame {
    stream: StreamKey,
    sequence: u64,
    noise: NoiseThresholds,
    alignment: FrameAlignment,
    exposure: FrameExposure,
}

fn stream(camera: &str, epoch: u64) -> StreamKey {
    StreamKey {
        camera: CameraId::new(camera).unwrap(),
        epoch: StreamEpoch(epoch),
    }
}

fn noise_ready() -> NoiseThresholds {
    let model = NoiseModel::from_channels([ChannelNoise { shot: 4e-3, read: 1e-5 }; 4]).unwrap();
    NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model,
        provenance: NoiseModelProvenance::PhoneProfile,
    })
}

fn exposure(millis: u64, iso: u32) -> FrameExposure {
    FrameExposure::Known(ExposureProduct::from_result(Duration::from_millis(millis), iso).unwrap())
}

fn frame(sequence: u64) -> Frame {
    Frame {
        stream: stream("0", 1),
        sequence,
        noise: noise_ready(),
        alignment: FrameAlignment::AssumedStatic,
        exposure: exposure(10, 100),
    }
}

fn decide(ledger: &mut MemoryLedger, frame: &Frame) -> FrameDecision {
    decide_with_tolerance(ledger, frame, AlignmentTolerance::DEFAULT)
}

fn decide_with_tolerance(ledger: &mut MemoryLedger, frame: &Frame, tolerance: AlignmentTolerance) -> FrameDecision {
    ledger.decide(
        &FrameFacts {
            stream: &frame.stream,
            sequence: FrameSequence(frame.sequence),
            noise: &frame.noise,
            alignment: &frame.alignment,
            exposure: frame.exposure,
        },
        tolerance,
    )
}

fn fold_plan(decision: FrameDecision) -> FoldPlan {
    match decision {
        FrameDecision::Fold(plan) => plan,
        FrameDecision::Restart(reason) => panic!("ждали сложение, получено начало заново: {reason:?}"),
    }
}

/// Учёт после первого кадра (память есть).
fn started() -> MemoryLedger {
    let mut ledger = MemoryLedger::new();
    assert_eq!(
        decide(&mut ledger, &frame(0)),
        FrameDecision::Restart(RestartReason::FirstFrame)
    );
    ledger
}

#[test]
fn first_frame_restarts_then_next_frame_folds() {
    let mut ledger = started();
    assert_eq!(ledger.frames_held(), 1);
    let plan = fold_plan(decide(&mut ledger, &frame(1)));
    assert_eq!(plan.exposure_ratio, ExposureRatio::UNITY);
    assert_eq!(plan.alignment, FoldAlignment::AssumedStatic);
    assert_eq!(plan.skipped_frames, 0);
    assert_eq!(ledger.frames_held(), 2);
}

#[test]
fn reset_before_any_frame_reports_first_frame() {
    let mut ledger = MemoryLedger::new();
    ledger.request_reset(MemoryResetCause::Seek);
    assert_eq!(
        decide(&mut ledger, &frame(0)),
        FrameDecision::Restart(RestartReason::FirstFrame)
    );
    assert_eq!(ledger.accounting().reset_requests(), 1);
}

#[test]
fn stream_change_restarts_even_with_the_next_sequence() {
    for other in [stream("0", 2), stream("2", 1)] {
        let mut ledger = started();
        let changed = Frame {
            stream: other,
            ..frame(1)
        };
        assert_eq!(
            decide(&mut ledger, &changed),
            FrameDecision::Restart(RestartReason::StreamChanged)
        );
    }
}

#[test]
fn each_reset_cause_is_its_own_reason_and_counter() {
    let causes = [
        MemoryResetCause::Seek,
        MemoryResetCause::Reenabled,
        MemoryResetCause::LensChanged,
        MemoryResetCause::ModeChanged,
        MemoryResetCause::StreamRestarted,
        MemoryResetCause::ReturnedFromBackground,
        MemoryResetCause::SurfaceLost,
        MemoryResetCause::ProcessingFailed,
        MemoryResetCause::Explicit,
        MemoryResetCause::SceneStart,
    ];
    let mut ledger = started();
    for (index, cause) in causes.into_iter().enumerate() {
        ledger.request_reset(cause);
        // Память недействительна сразу после просьбы, не только на следующем кадре.
        assert_eq!(ledger.frames_held(), 0);
        let decision = decide(&mut ledger, &frame(index as u64 + 1));
        assert_eq!(decision, FrameDecision::Restart(RestartReason::Requested(cause)));
    }
    for cause in causes {
        assert_eq!(
            ledger.accounting().restarts_of(RestartKind::Requested(cause)),
            1,
            "{cause:?}"
        );
    }
}

#[test]
fn scene_start_wipes_a_long_history_so_the_first_scene_frame_starts_fresh() {
    // Длинная история: кадры 1..=5 сложены, в памяти шесть кадров.
    let mut ledger = started();
    for sequence in 1..=5 {
        assert!(matches!(decide(&mut ledger, &frame(sequence)), FrameDecision::Fold(_)));
    }
    assert_eq!(ledger.frames_held(), 6);

    ledger.request_reset(MemoryResetCause::SceneStart);

    // Память пуста сразу, а первый кадр сцены — начало памяти с причиной «начало сцены», не сложение.
    assert_eq!(ledger.frames_held(), 0);
    assert_eq!(
        decide(&mut ledger, &frame(6)),
        FrameDecision::Restart(RestartReason::Requested(MemoryResetCause::SceneStart))
    );
    assert_eq!(ledger.frames_held(), 1);
    // Следующий кадр сцены снова складывается: сброс исполнен ровно один раз.
    assert!(matches!(decide(&mut ledger, &frame(7)), FrameDecision::Fold(_)));
    assert_eq!(
        ledger
            .accounting()
            .restarts_of(RestartKind::Requested(MemoryResetCause::SceneStart)),
        1
    );
}

#[test]
fn first_of_several_reset_requests_is_the_reason() {
    let mut ledger = started();
    ledger.request_reset(MemoryResetCause::Seek);
    ledger.request_reset(MemoryResetCause::Explicit);
    assert_eq!(
        decide(&mut ledger, &frame(1)),
        FrameDecision::Restart(RestartReason::Requested(MemoryResetCause::Seek))
    );
    assert_eq!(ledger.accounting().reset_requests(), 2);
    // Просьба исполнена один раз: следующий кадр складывается.
    assert!(matches!(decide(&mut ledger, &frame(2)), FrameDecision::Fold(_)));
}

#[test]
fn missing_noise_model_never_folds_and_keeps_the_reason() {
    let reason = NoModelReason::CameraNotInTable;
    let mut ledger = started();
    for sequence in 1..5 {
        let no_model = Frame {
            noise: NoiseThresholds::Unavailable(reason),
            ..frame(sequence)
        };
        assert_eq!(
            decide(&mut ledger, &no_model),
            FrameDecision::Restart(RestartReason::NoNoiseModel(reason))
        );
        assert_eq!(ledger.frames_held(), 1);
    }
    assert_eq!(ledger.accounting().folds(), 0);
    assert_eq!(ledger.accounting().restarts_of(RestartKind::NoNoiseModel), 4);
}

#[test]
fn every_motion_unavailable_reason_restarts_with_that_reason() {
    let reasons = [
        NoMotionReason::DifferentStream,
        NoMotionReason::TargetNotAfterReference,
        NoMotionReason::TooLarge {
            center_shift: PixelDistance(300.0),
        },
        NoMotionReason::ExcessiveMotionBlur {
            blur_px: PixelDistance(35.0),
        },
        NoMotionReason::NoEvidence {
            gyro: GyroUnavailable::NoSamples,
            image: ImageVerdict::NotProvided,
        },
    ];
    for reason in reasons {
        let mut ledger = started();
        let unaligned = Frame {
            alignment: FrameAlignment::Unavailable(reason.clone()),
            ..frame(1)
        };
        assert_eq!(
            decide(&mut ledger, &unaligned),
            FrameDecision::Restart(RestartReason::MotionUnavailable(reason))
        );
    }
}

#[test]
fn gap_with_motion_folds_and_is_named_gap_without_motion_restarts() {
    let mut ledger = started();
    let transform = PlaneTransform::from_buffer(
        &TargetToReference::translation(1.5, -0.5),
        PlaneOrigin { left: 0, top: 0 },
    );
    let across_gap = Frame {
        alignment: FrameAlignment::Aligned {
            transform,
            expected_error: PixelDistance(0.3),
        },
        ..frame(4)
    };
    let plan = fold_plan(decide(&mut ledger, &across_gap));
    assert_eq!(plan.skipped_frames, 3);
    assert_eq!(
        plan.alignment,
        FoldAlignment::Motion {
            transform,
            expected_error: PixelDistance(0.3)
        }
    );
    assert_eq!(ledger.accounting().folds_across_gap(), 1);

    let gap_without_motion = Frame {
        alignment: FrameAlignment::Unavailable(NoMotionReason::NoEvidence {
            gyro: GyroUnavailable::NoSamples,
            image: ImageVerdict::NotProvided,
        }),
        ..frame(9)
    };
    assert!(matches!(
        decide(&mut ledger, &gap_without_motion),
        FrameDecision::Restart(RestartReason::MotionUnavailable(_))
    ));
}

#[test]
fn exposure_change_folds_with_ratio_to_the_memory_reference() {
    let mut ledger = started();
    // Опорная — кадр начала памяти: 10 мс, ISO 100. Кадр 1: ×2 по ISO; кадр 2: ×2 по выдержке и ×2 по ISO.
    let brighter = Frame {
        exposure: exposure(10, 200),
        ..frame(1)
    };
    let ratio = fold_plan(decide(&mut ledger, &brighter)).exposure_ratio.value();
    assert!((ratio - 2.0).abs() < 1e-12, "{ratio}");
    let brightest = Frame {
        exposure: exposure(20, 200),
        ..frame(2)
    };
    let ratio = fold_plan(decide(&mut ledger, &brightest)).exposure_ratio.value();
    assert!(
        (ratio - 4.0).abs() < 1e-12,
        "опорная не должна сдвигаться при сложении: {ratio}"
    );
    assert_eq!(ledger.accounting().total_restarts(), 1);
}

#[test]
fn unreported_exposure_restarts_and_the_next_frame_still_cannot_fold() {
    let mut ledger = started();
    let unreported = Frame {
        exposure: FrameExposure::Unreported,
        ..frame(1)
    };
    assert_eq!(
        decide(&mut ledger, &unreported),
        FrameDecision::Restart(RestartReason::ExposureUnreported)
    );
    // Память начата кадром без экспозиции: пересчитать её в единицы следующего кадра нечем.
    assert_eq!(
        decide(&mut ledger, &frame(2)),
        FrameDecision::Restart(RestartReason::ExposureUnreported)
    );
    assert!(matches!(decide(&mut ledger, &frame(3)), FrameDecision::Fold(_)));
}

#[test]
fn repeated_or_earlier_sequence_restarts_even_when_static() {
    let mut ledger = started();
    assert!(matches!(decide(&mut ledger, &frame(5)), FrameDecision::Fold(_)));
    assert_eq!(
        decide(&mut ledger, &frame(2)),
        FrameDecision::Restart(RestartReason::OutOfOrder {
            memory: FrameSequence(5),
            frame: FrameSequence(2)
        })
    );
    // Тот же номер, что у памяти (повтор кадра), — тоже не «после памяти».
    assert_eq!(
        decide(&mut ledger, &frame(2)),
        FrameDecision::Restart(RestartReason::OutOfOrder {
            memory: FrameSequence(2),
            frame: FrameSequence(2)
        })
    );
}

#[test]
fn priority_when_several_causes_coincide() {
    // Просьба о сбросе сильнее смены потока, смена потока — отсутствия модели и движения.
    let everything_wrong = |sequence| Frame {
        stream: stream("2", 7),
        noise: NoiseThresholds::Unavailable(NoModelReason::ProfileAbsent),
        alignment: FrameAlignment::Unavailable(NoMotionReason::DifferentStream),
        exposure: FrameExposure::Unreported,
        ..frame(sequence)
    };
    let mut ledger = started();
    ledger.request_reset(MemoryResetCause::LensChanged);
    assert_eq!(
        decide(&mut ledger, &everything_wrong(1)),
        FrameDecision::Restart(RestartReason::Requested(MemoryResetCause::LensChanged))
    );
    let mut ledger = started();
    assert_eq!(
        decide(&mut ledger, &everything_wrong(1)),
        FrameDecision::Restart(RestartReason::StreamChanged)
    );
    // Модель шума проверяется раньше экспозиции и движения.
    let mut ledger = started();
    let no_model = Frame {
        stream: stream("0", 1),
        ..everything_wrong(1)
    };
    assert_eq!(
        decide(&mut ledger, &no_model),
        FrameDecision::Restart(RestartReason::NoNoiseModel(NoModelReason::ProfileAbsent))
    );
}

#[test]
fn counters_add_up_to_frames_and_name_the_last_restart() {
    let mut ledger = started();
    decide(&mut ledger, &frame(1));
    decide(&mut ledger, &frame(2));
    ledger.request_reset(MemoryResetCause::Seek);
    decide(&mut ledger, &frame(3));
    decide(&mut ledger, &frame(4));
    let no_model = Frame {
        noise: NoiseThresholds::Unavailable(NoModelReason::ProfileAbsent),
        ..frame(5)
    };
    decide(&mut ledger, &no_model);
    let accounting = ledger.accounting();
    assert_eq!(accounting.total_restarts() + accounting.folds(), 6);
    assert_eq!(accounting.folds(), 3);
    assert_eq!(accounting.restarts_of(RestartKind::FirstFrame), 1);
    assert_eq!(
        accounting.restarts_of(RestartKind::Requested(MemoryResetCause::Seek)),
        1
    );
    assert_eq!(
        accounting.restarts_of(RestartKind::Requested(MemoryResetCause::Reenabled)),
        0
    );
    assert_eq!(accounting.restarts_of(RestartKind::NoNoiseModel), 1);
    assert_eq!(
        accounting.last_restart(),
        Some(&RestartReason::NoNoiseModel(NoModelReason::ProfileAbsent))
    );
}

#[test]
fn reset_request_does_not_count_a_restart_before_a_frame_arrives() {
    let mut ledger = started();
    let before = ledger.accounting().clone();
    ledger.request_reset(MemoryResetCause::Explicit);
    // Счётчики начал памяти и сложений принадлежат решениям по кадрам, а не просьбам.
    assert_eq!(ledger.accounting().total_restarts(), before.total_restarts());
    assert_eq!(ledger.accounting().folds(), before.folds());
    assert_eq!(ledger.accounting().last_restart(), before.last_restart());
}

#[test]
fn snapshot_and_restore_rollback_unsubmitted_restart_and_fold() {
    // 1. Откат первого кадра: следующий кадр всё ещё должен получить FirstFrame.
    let mut fresh = MemoryLedger::new();
    let before_first = fresh.snapshot();
    assert_eq!(
        decide(&mut fresh, &frame(0)),
        FrameDecision::Restart(RestartReason::FirstFrame)
    );
    assert_eq!(fresh.frames_held(), 1);
    fresh.restore(before_first);
    assert_eq!(fresh.frames_held(), 0);
    assert_eq!(fresh.accounting().total_restarts(), 0);
    assert_eq!(
        decide(&mut fresh, &frame(0)),
        FrameDecision::Restart(RestartReason::FirstFrame)
    );

    // 2. Откат сложения (в том числе через пропуск) и откат запрошенного сброса.
    let mut ledger = started();
    let _ = fold_plan(decide(&mut ledger, &frame(1)));
    let before_fold = ledger.snapshot();
    let aborted_plan = fold_plan(decide(&mut ledger, &frame(5)));
    assert_eq!(aborted_plan.skipped_frames, 3);
    assert_eq!(ledger.frames_held(), 3);
    assert_eq!(ledger.accounting().folds(), 2);
    assert_eq!(ledger.accounting().folds_across_gap(), 1);

    ledger.restore(before_fold);
    assert_eq!(ledger.frames_held(), 2);
    assert_eq!(ledger.accounting().folds(), 1);
    assert_eq!(ledger.accounting().folds_across_gap(), 0);

    // Повторный кадр № 2 после отката кадра № 5 не считается OutOfOrder и складывается с № 1.
    let next_plan = fold_plan(decide(&mut ledger, &frame(2)));
    assert_eq!(next_plan.skipped_frames, 0);
    assert_eq!(ledger.frames_held(), 3);

    // 3. Откат запрошенного сброса сохраняет pending_reset для следующего кадра.
    ledger.request_reset(MemoryResetCause::Explicit);
    let before_reset_frame = ledger.snapshot();
    assert_eq!(
        decide(&mut ledger, &frame(3)),
        FrameDecision::Restart(RestartReason::Requested(MemoryResetCause::Explicit))
    );
    ledger.restore(before_reset_frame);
    assert_eq!(ledger.frames_held(), 0);
    assert_eq!(
        decide(&mut ledger, &frame(3)),
        FrameDecision::Restart(RestartReason::Requested(MemoryResetCause::Explicit))
    );
}

mod motion_reliability {
    //! Допуск совмещения: неуверенный ответ модуля движения начинает память заново со своей причиной.

    use super::*;

    fn aligned(sequence: u64, expected_error: f64) -> Frame {
        Frame {
            alignment: FrameAlignment::Aligned {
                transform: PlaneTransform::from_buffer(
                    &TargetToReference::translation(2.0, 1.0),
                    PlaneOrigin { left: 0, top: 0 },
                ),
                expected_error: PixelDistance(expected_error),
            },
            ..frame(sequence)
        }
    }

    fn tolerance(pixels: f64) -> AlignmentTolerance {
        AlignmentTolerance::new(pixels).unwrap()
    }

    #[test]
    fn error_above_tolerance_restarts_with_the_error_and_the_tolerance() {
        let mut ledger = started();
        assert_eq!(
            decide_with_tolerance(&mut ledger, &aligned(1, 2.5), tolerance(0.5)),
            FrameDecision::Restart(RestartReason::MotionUnreliable {
                expected_error: PixelDistance(2.5),
                tolerance: tolerance(0.5),
            })
        );
        // Память начата заново этим кадром, а не продолжена.
        assert_eq!(ledger.frames_held(), 1);
        assert_eq!(ledger.accounting().restarts_of(RestartKind::MotionUnreliable), 1);
        assert_eq!(ledger.accounting().restarts_of(RestartKind::MotionUnavailable), 0);
        assert_eq!(ledger.accounting().folds(), 0);
        assert!(matches!(
            ledger.accounting().last_restart(),
            Some(RestartReason::MotionUnreliable { expected_error, .. }) if *expected_error == PixelDistance(2.5)
        ));
    }

    #[test]
    fn error_at_or_below_tolerance_folds_with_that_error() {
        for error in [0.5, 0.1] {
            let mut ledger = started();
            let plan = fold_plan(decide_with_tolerance(&mut ledger, &aligned(1, error), tolerance(0.5)));
            assert!(
                matches!(plan.alignment, FoldAlignment::Motion { expected_error, .. } if expected_error == PixelDistance(error)),
                "{error}: {plan:?}"
            );
            assert_eq!(ledger.frames_held(), 2);
        }
    }

    #[test]
    fn the_same_error_folds_or_restarts_by_the_tolerance_given_for_that_frame() {
        let mut ledger = started();
        fold_plan(decide_with_tolerance(&mut ledger, &aligned(1, 1.0), tolerance(2.0)));
        assert!(matches!(
            decide_with_tolerance(&mut ledger, &aligned(2, 1.0), tolerance(0.5)),
            FrameDecision::Restart(RestartReason::MotionUnreliable { .. })
        ));
    }

    #[test]
    fn non_numeric_error_restarts_instead_of_folding() {
        let mut ledger = started();
        assert!(matches!(
            decide_with_tolerance(&mut ledger, &aligned(1, f64::NAN), tolerance(4.0)),
            FrameDecision::Restart(RestartReason::MotionUnreliable { expected_error, .. }) if expected_error.pixels().is_nan()
        ));
    }

    #[test]
    fn tripod_assumption_folds_whatever_the_tolerance() {
        let mut ledger = started();
        let plan = fold_plan(decide_with_tolerance(&mut ledger, &frame(1), tolerance(0.001)));
        assert_eq!(plan.alignment, FoldAlignment::AssumedStatic);
        assert_eq!(ledger.accounting().restarts_of(RestartKind::MotionUnreliable), 0);
    }

    #[test]
    fn earlier_checks_win_over_unreliable_motion() {
        let mut ledger = started();
        let other_stream = Frame {
            stream: stream("2", 1),
            ..aligned(1, 9.0)
        };
        assert_eq!(
            decide_with_tolerance(&mut ledger, &other_stream, tolerance(0.5)),
            FrameDecision::Restart(RestartReason::StreamChanged)
        );
    }
}
