//! Интеграционные тесты движка для 08d: живое переключение `LowLightPriority`,
//! пауза `ExposureTrackingPause` и защёлка гистерезиса через `note_applied_plan`.

use std::time::Duration;

use camera_contract::auto_exposure::{ExposureTrackingPause, ProductReach, ProposalConvergence};
use camera_contract::control::{ExposureTime, ManualControl};
use camera_contract::three_a::{LowLightPriority, ThreeAProfile};

use super::*;

#[test]
fn set_low_light_priority_switches_split_between_frame_rate_first_and_shutter_first() {
    let mut own = OwnRig::new();
    let frame = own.feed_repeating(None);
    // Умеренно темно (8 с·ISO): по умолчанию FrameRateFirst(800) держит 60 к/с (10 мс × 800).
    own.propose(frame, 8.0, ProposalConvergence::Settled);
    assert_eq!(own.sensor(), (Duration::from_millis(10), 800));

    // Переключение на ShutterFirst сразу перестраивает план в длинную выдержку (50 мс × 160).
    let outcome = own.rig.send(CameraCommand::SetLowLightPriority {
        priority: LowLightPriority::ShutterFirst,
    });
    assert_eq!(outcome, CommandOutcome::Accepted);
    assert_eq!(own.sensor(), (Duration::from_millis(50), 160));

    // Повтор то же значение -> AlreadyInState.
    assert_eq!(
        own.rig.send(CameraCommand::SetLowLightPriority {
            priority: LowLightPriority::ShutterFirst,
        }),
        CommandOutcome::AlreadyInState
    );
}

#[test]
fn set_exposure_pause_freezes_sensor_plan_and_publishes_directive_pause() {
    let mut own = OwnRig::new();
    let first = own.feed_repeating(None);
    own.propose(first, 1.0, ProposalConvergence::Settled);
    assert_eq!(own.sensor(), (Duration::from_millis(10), 100));
    assert_eq!(own.directive().1.pause, ExposureTrackingPause::Running);

    assert_eq!(
        own.rig.send(CameraCommand::SetExposurePause {
            pause: ExposureTrackingPause::Paused,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(own.directive().1.pause, ExposureTrackingPause::Paused);

    // Пока пауза активна, новое предложение не меняет выдержку/ISO.
    let paused_frame = own.feed_repeating(None);
    own.propose(paused_frame, 32.0, ProposalConvergence::Settled);
    assert_eq!(own.sensor(), (Duration::from_millis(10), 100));

    // Снятие паузы восстанавливает реакцию на предложения и публикует Running.
    assert_eq!(
        own.rig.send(CameraCommand::SetExposurePause {
            pause: ExposureTrackingPause::Running,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(own.directive().1.pause, ExposureTrackingPause::Running);
    let resumed_frame = own.feed_repeating(None);
    own.propose(resumed_frame, 32.0, ProposalConvergence::Settled);
    assert_eq!(own.sensor(), (Duration::from_millis(40), 800));
}

#[test]
fn note_applied_plan_latches_hysteresis_when_leaving_and_reentering_auto() {
    let mut own = OwnRig::new();
    let first = own.feed_repeating(None);
    // Заходим в ExtendedShutter: 20 с·ISO -> 20 мс × 1000.
    own.propose(first, 20.0, ProposalConvergence::Settled);
    assert_eq!(own.sensor(), (Duration::from_millis(20), 1_000));

    // Внутри гистерезиса [14,67; 17,45] остаёмся на 20 мс.
    own.propose(first + 1, 16.0, ProposalConvergence::Settled);
    assert_eq!(own.sensor(), (Duration::from_millis(20), 800));

    // Краткий уход в быструю ручную выдержку (4 мс <= 16,67 мс) сбрасывает защёлку в FastFrameRate.
    own.rig.send(CameraCommand::ApplyControls {
        controls: manual(100, 4),
    });
    assert_eq!(own.sensor(), (Duration::from_millis(4), 100));

    // Возврат в авто с той же сценой 16,0 (внутри полосы гистерезиса) остаётся на 60 к/с (10 мс × 1600).
    own.rig.send(CameraCommand::ApplyControls {
        controls: ManualControl::AUTOMATIC,
    });
    assert_eq!(own.sensor(), (Duration::from_millis(10), 1_600));
}

#[test]
fn set_photo_auto_max_shutter_expands_dark_reach_live_and_never_relaxes_video() {
    let mut own = OwnRig::new();
    let frame = own.feed_repeating(None);
    // При умолчании 50 мс сцена 160 с·ISO даёт 50 мс × 3200.
    own.propose(frame, 160.0, ProposalConvergence::Settled);
    assert_eq!(own.sensor(), (Duration::from_millis(50), 3_200));
    assert_eq!(
        own.rig.engine.status().three_a.photo_auto_max_shutter,
        Duration::from_millis(50)
    );

    // Расширяем авто-потолок фото до 200 мс (5 к/с) на лету: выдержка сразу тянется до 200 мс × 800.
    let ms_200 = ExposureTime::new(Duration::from_millis(200)).expect("200 ms");
    assert_eq!(
        own.rig
            .send(CameraCommand::SetPhotoAutoMaxShutter { max_shutter: ms_200 }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        own.rig
            .send(CameraCommand::SetPhotoAutoMaxShutter { max_shutter: ms_200 }),
        CommandOutcome::AlreadyInState
    );
    assert_eq!(own.sensor(), (Duration::from_millis(200), 800));
    assert_eq!(
        own.rig.engine.status().three_a.photo_auto_max_shutter,
        Duration::from_millis(200)
    );

    // В глубокой темноте (1000 с·ISO) потолок 200 мс × 6400 = 1280 с·ISO хватает цели целиком,
    // а отрезок достижимости в директиве растёт до 1280.
    own.propose(frame + 1, 1_000.0, ProposalConvergence::Searching);
    let applied = own.directive().1.applied.expect("applied");
    let ProductReach::Between { brightest, .. } = applied.reach else {
        panic!("ожидали Between");
    };
    assert!((brightest.seconds_iso() - 1_280.0).abs() < 1e-6, "{brightest:?}");
    assert!(
        !matches!(
            own.rig.engine.status().three_a.auto_exposure,
            Some(crate::three_a_status::AutoExposureProgress::LimitReached { .. })
        ),
        "1000 в пределах 1280"
    );

    // Снижение потолка обратно до 50 мс тут же укорачивает выдержку и поднимает ISO.
    own.propose(frame + 2, 160.0, ProposalConvergence::Settled);
    assert_eq!(own.sensor(), (Duration::from_millis(200), 800));
    assert_eq!(
        own.rig.send(CameraCommand::SetPhotoAutoMaxShutter {
            max_shutter: ExposureTime::new(Duration::from_millis(50)).expect("50 ms"),
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(own.sensor(), (Duration::from_millis(50), 3_200));

    // Видео-режим жёстко игнорирует расширенный фото-потолок и держит <= длительности кадра (10 мс при 50 Гц).
    own.rig
        .send(CameraCommand::SetPhotoAutoMaxShutter { max_shutter: ms_200 });
    own.rig.send(CameraCommand::SetThreeAProfile {
        profile: ThreeAProfile::Video,
    });
    assert_eq!(own.sensor(), (Duration::from_millis(10), 6_400));

    // Значение выше MAX_PHOTO_AUTO_SHUTTER_MS (2 с) честно ограничивается 1 с.
    own.rig.send(CameraCommand::SetPhotoAutoMaxShutter {
        max_shutter: ExposureTime::new(Duration::from_secs(2)).expect("2 s"),
    });
    assert_eq!(
        own.rig.engine.status().three_a.photo_auto_max_shutter,
        Duration::from_secs(1)
    );
}
