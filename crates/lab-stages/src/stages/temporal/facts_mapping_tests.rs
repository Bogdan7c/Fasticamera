//! Перевод фактов кадра стенда в факты слоя: шум, экспозиция, совмещение (с углом плоскости), пробелы.

use std::time::Duration;

use camera_contract::frame_passport::FrameSequence;
use camera_contract::ids::CameraId;
use camera_motion::{
    FrameMotion, ImageCheck, MotionAnswer, MotionProvenance, PixelDistance, StreamEpoch, StreamKey, TargetToReference,
};
use denoise_model::{FrameAlignment, FrameExposure, NoiseThresholds, PlaneOrigin, PlanePoint};
use noise_model::{ChannelNoise, NoModelReason, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

use super::*;
use crate::facts::{MotionReply, PassportExposure, StageMotion, StageNoise};

fn stream() -> StreamKey {
    StreamKey {
        camera: CameraId::new("2").unwrap(),
        epoch: StreamEpoch(7),
    }
}

fn ready_noise() -> NoiseModelOutcome {
    let channel = ChannelNoise {
        shot: 1.0e-4,
        read: 1.0e-6,
    };
    NoiseModelOutcome::Ready {
        model: NoiseModel::from_channels([channel; 4]).unwrap(),
        provenance: NoiseModelProvenance::PhoneProfile,
    }
}

/// Ответ модуля: точка буфера `p` была в опорном в `2·p` (масштаб — не чистый сдвиг, поэтому угол плоскости
/// меняет перенос в плоскости; чистый сдвиг этого бы не поймал).
fn doubling_answer() -> MotionAnswer {
    MotionAnswer::Ready(FrameMotion {
        transform: TargetToReference {
            matrix: [[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 1.0]],
        },
        provenance: MotionProvenance::Gyro,
        expected_error: PixelDistance(0.5),
        image: ImageCheck::NotProvided,
        gyro_disagreement: None,
    })
}

fn facts<'a>(stream: &'a StreamKey, noise: StageNoise<'a>, motion: StageMotion<'a>) -> StageFrameFacts<'a> {
    StageFrameFacts {
        stream,
        sequence: FrameSequence(41),
        exposure: PassportExposure {
            exposure_time: Some(Duration::from_millis(10)),
            iso: Some(800),
        },
        noise,
        motion,
        plane_origin: PlaneOrigin { left: 100, top: 50 },
    }
}

#[test]
fn stream_sequence_noise_and_exposure_pass_through() {
    let stream = stream();
    let mapped = map_frame_facts(
        &facts(&stream, StageNoise::Resolved(ready_noise()), StageMotion::NOT_REQUESTED),
        AlignmentChoice::Tripod,
        MemoryForm::FrameFollowing,
    );
    assert_eq!(mapped.gap, None);
    assert_eq!(mapped.facts.stream, stream);
    assert_eq!(mapped.facts.sequence, FrameSequence(41));
    assert!(matches!(mapped.facts.noise, NoiseThresholds::Ready(_)));
    assert_eq!(
        mapped.facts.exposure,
        FrameExposure::from_result(Duration::from_millis(10), 800)
    );
    assert!(matches!(mapped.facts.exposure, FrameExposure::Known(_)));
    // Допущение «штатив» не спрашивает движение и не делает из этого пробела.
    assert_eq!(mapped.facts.alignment, FrameAlignment::AssumedStatic);
}

#[test]
fn iso_outside_the_table_stays_a_distinguishable_reason_not_a_gap() {
    let stream = stream();
    let outside = NoiseModelOutcome::Unavailable(NoModelReason::IsoOutsideTable { min: 100, max: 6400 });
    let mapped = map_frame_facts(
        &facts(&stream, StageNoise::Resolved(outside), StageMotion::NOT_REQUESTED),
        AlignmentChoice::Tripod,
        MemoryForm::FrameFollowing,
    );
    assert_eq!(mapped.gap, None);
    assert_eq!(
        mapped.facts.noise,
        NoiseThresholds::Unavailable(NoModelReason::IsoOutsideTable { min: 100, max: 6400 })
    );
}

#[test]
fn missing_noise_source_is_a_gap_with_words_and_never_a_ready_model() {
    let stream = stream();
    let mapped = map_frame_facts(
        &facts(
            &stream,
            StageNoise::SourceUnavailable("таблица шума не загрузилась"),
            StageMotion::NOT_REQUESTED,
        ),
        AlignmentChoice::Tripod,
        MemoryForm::FrameFollowing,
    );
    assert_eq!(
        mapped.gap,
        Some(FactsGap::NoiseSourceUnavailable(
            "таблица шума не загрузилась".to_owned()
        ))
    );
    assert!(matches!(mapped.facts.noise, NoiseThresholds::Unavailable(_)));
}

#[test]
fn missing_exposure_field_is_unreported() {
    let stream = stream();
    let mut frame = facts(&stream, StageNoise::Resolved(ready_noise()), StageMotion::NOT_REQUESTED);
    frame.exposure.iso = None;
    assert_eq!(
        map_frame_facts(&frame, AlignmentChoice::Tripod, MemoryForm::FrameFollowing)
            .facts
            .exposure,
        FrameExposure::Unreported
    );
}

#[test]
fn motion_answer_is_conjugated_by_the_plane_origin_and_the_demanded_reply_is_used() {
    let stream = stream();
    let gyro = doubling_answer();
    // Ответ «гироскоп + картинка» другой: стадия с ручкой «гироскоп» обязана взять свой.
    let refined = MotionAnswer::Unavailable(camera_motion::NoMotionReason::DifferentStream);
    let motion = StageMotion {
        gyro: MotionReply::Answered(&gyro),
        gyro_and_image: MotionReply::Answered(&refined),
        anchor_gyro: MotionReply::Answered(&gyro),
        anchor_gyro_and_image: MotionReply::Answered(&refined),
    };
    let mapped = map_frame_facts(
        &facts(&stream, StageNoise::Resolved(ready_noise()), motion),
        AlignmentChoice::Gyro,
        MemoryForm::FrameFollowing,
    );
    assert_eq!(mapped.gap, None);
    assert_eq!(mapped.facts.alignment_reference, AlignmentReference::PreviousFrame);
    let FrameAlignment::Aligned {
        transform,
        expected_error,
    } = mapped.facts.alignment
    else {
        panic!("ждали совмещение, получили {:?}", mapped.facts.alignment);
    };
    assert_eq!(expected_error, PixelDistance(0.5));
    // Точка плоскости q → буфер q + o → опорный 2(q + o) → плоскость 2(q + o) − o = 2q + o.
    let mapped_point = transform.map(PlanePoint { x: 10.0, y: 20.0 }).unwrap();
    assert!((mapped_point.x - 120.0).abs() < 1e-9, "{mapped_point:?}");
    assert!((mapped_point.y - 90.0).abs() < 1e-9, "{mapped_point:?}");
    // А «гироскоп + картинка» берёт свой ответ: здесь — «нет ответа» с причиной модуля, это не пробел.
    let refined_mapped = map_frame_facts(
        &facts(&stream, StageNoise::Resolved(ready_noise()), motion),
        AlignmentChoice::GyroAndImage,
        MemoryForm::Anchored,
    );
    assert_eq!(refined_mapped.gap, None);
    assert_eq!(
        refined_mapped.facts.alignment_reference,
        AlignmentReference::AnchorFrame
    );
    assert_eq!(
        refined_mapped.facts.alignment,
        FrameAlignment::Unavailable(camera_motion::NoMotionReason::DifferentStream)
    );
}

#[test]
fn motion_that_could_not_be_asked_is_a_gap_and_never_static() {
    let stream = stream();
    let unavailable = StageMotion {
        gyro: MotionReply::Unavailable("у серии нет профиля движения"),
        gyro_and_image: MotionReply::NotRequested,
        anchor_gyro: MotionReply::NotRequested,
        anchor_gyro_and_image: MotionReply::NotRequested,
    };
    let mapped = map_frame_facts(
        &facts(&stream, StageNoise::Resolved(ready_noise()), unavailable),
        AlignmentChoice::Gyro,
        MemoryForm::FrameFollowing,
    );
    assert_eq!(
        mapped.gap,
        Some(FactsGap::MotionNotAsked("у серии нет профиля движения".to_owned()))
    );
    assert!(matches!(mapped.facts.alignment, FrameAlignment::Unavailable(_)));
    // Не посчитанный ответ, который стадия просила, — тоже пробел (дефект владельца назван, а не спрятан).
    let mapped = map_frame_facts(
        &facts(&stream, StageNoise::Resolved(ready_noise()), unavailable),
        AlignmentChoice::GyroAndImage,
        MemoryForm::FrameFollowing,
    );
    assert!(matches!(mapped.gap, Some(FactsGap::MotionNotAsked(_))));
    assert!(matches!(mapped.facts.alignment, FrameAlignment::Unavailable(_)));
}

#[test]
fn noise_gap_is_reported_before_a_motion_gap() {
    let stream = stream();
    let unavailable = StageMotion {
        gyro: MotionReply::Unavailable("нет прошлого кадра"),
        gyro_and_image: MotionReply::NotRequested,
        anchor_gyro: MotionReply::NotRequested,
        anchor_gyro_and_image: MotionReply::NotRequested,
    };
    let mapped = map_frame_facts(
        &facts(&stream, StageNoise::SourceUnavailable("у кадра нет ISO"), unavailable),
        AlignmentChoice::Gyro,
        MemoryForm::FrameFollowing,
    );
    assert_eq!(
        mapped.gap,
        Some(FactsGap::NoiseSourceUnavailable("у кадра нет ISO".to_owned()))
    );
}
