//! Тесты политики `Lock Camera` на записи, тёплой камеры на записи и отката фронталки `30 fps` (сессия 08).

use camera_contract::flash::VideoRecordingActivity;
use camera_contract::ids::{LensFacing, LensRole};
use camera_contract::zoom::{LensIntent, StandbyDemand, StandbyPolicy, VideoLensLockPolicy, ZoomGesture, ZoomRatio};

use super::standby_support::{StandbyRig, StandbyRigSetup};
use super::*;
use crate::backend::{ConfigureFailure, UnsupportedStream};
use crate::command::{CameraCommand, CommandOutcome, InvalidStateReason};
use crate::lens_status::{LensSwitchMethod, LensSwitchState};
use crate::standby_status::StandbySlotState;

fn not_achievable(fps: u32) -> ConfigureFailure {
    ConfigureFailure::Unsupported(UnsupportedStream::FrameRateNotAchievable {
        requested: TargetFrameRate::new(fps).expect("частота"),
    })
}

fn configured_rates(calls: &[BackendCall]) -> Vec<(String, u32)> {
    calls
        .iter()
        .filter_map(|call| match call {
            BackendCall::ConfigureSession { stream, .. } => {
                Some((stream.camera.to_string(), stream.frame_rate.frames_per_second()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn unlocked_recording_warms_standby_and_promotes_without_reopen() {
    let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
    assert_eq!(
        rig.lens.rig.send(CameraCommand::SetVideoRecordingActivity {
            activity: VideoRecordingActivity::Active,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.lens.rig.send(CameraCommand::SetVideoLensLock {
            policy: VideoLensLockPolicy::Unlocked,
        }),
        CommandOutcome::AlreadyInState
    );
    rig.lens.rig.fresh_events();
    rig.lens.rig.fake.take_calls();

    rig.wheel_at(1.2);
    assert_eq!(rig.slot_state(0), StandbySlotState::Warming);
    rig.make_standby_ready(0);
    assert_eq!(rig.slot_state(0), StandbySlotState::Ready);

    rig.lens.rig.fake.take_calls();
    rig.wheel_at(0.95);
    let calls = rig.calls();
    assert!(calls.contains(&"swap_standby_with_primary"), "{calls:?}");
    assert!(!calls.contains(&"close_device"), "{calls:?}");
    rig.lens.frames(1);

    let events = rig.lens.rig.fresh_events();
    assert!(events.iter().any(|e| matches!(
        e,
        CameraEvent::LensSwitched {
            from: LensRole::Wide,
            to: LensRole::UltraWide,
            method: LensSwitchMethod::PromotedStandby,
            ..
        }
    )));
}

#[test]
fn lock_rear_lens_closes_standby_rejects_rear_switches_allows_flip_and_digital_zoom() {
    let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
    rig.wheel_at(1.2);
    rig.make_standby_ready(0);
    assert_eq!(rig.slot_state(0), StandbySlotState::Ready);
    rig.calls();
    rig.lens.rig.fresh_events();

    // Включаем запись и LockRearLens — тёплая должна закрыться немедленно.
    assert_eq!(
        rig.lens.rig.send(CameraCommand::SetVideoRecordingActivity {
            activity: VideoRecordingActivity::Active,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.lens.rig.send(CameraCommand::SetVideoLensLock {
            policy: VideoLensLockPolicy::LockRearLens,
        }),
        CommandOutcome::Accepted
    );
    let calls = rig.calls();
    assert!(calls.contains(&"close_standby"), "{calls:?}");
    assert_eq!(rig.slot_state(0), StandbySlotState::Idle);
    assert!(rig.lens.rig.engine.status().lens.rear_lens_locked);

    // Повторный спрос на тёплую и плавный/дискретный уход на 0.6× отклоняются, основная остаётся `2`.
    let wide_id = || camera_contract::fixtures::camera_id("2");
    rig.wheel_at(0.6);
    assert!(!rig.calls().contains(&"open_standby_device"));
    rig.intent(0.6, ZoomGesture::Discrete, StandbyDemand::KeepNeighbourWarm);
    assert_eq!(rig.lens.rig.fake.open_camera(), Some(wide_id()));
    assert_eq!(
        rig.lens.rig.send(CameraCommand::SwitchTo {
            role: LensRole::UltraWide,
        }),
        CommandOutcome::InvalidState(InvalidStateReason::RearLensLockedDuringRecording)
    );
    let status = rig.lens.rig.engine.status();
    assert_eq!(status.lens.counters.lens_locked_rejections, 3);
    assert_eq!(status.lens.counters.intents_ignored, 0);
    assert_eq!(status.lens.switch, LensSwitchState::Steady { role: LensRole::Wide });

    // Цифровой зум в пределах основной камеры (1×..10×) работает без ошибок и отказов.
    rig.wheel_at(3.5);
    assert_eq!(rig.lens.rig.engine.status().lens.counters.lens_locked_rejections, 3);
    assert_eq!(rig.lens.rig.fake.open_camera(), Some(wide_id()));

    // Переворот на фронт и обратно на основную при LockRearLens остаётся доступным (решение A3).
    rig.lens.intents.publish(
        LensIntent::without_standby(
            LensFacing::Front,
            ZoomRatio::new(1.0).expect("1.0"),
            ZoomGesture::Discrete,
        )
        .with_standby(StandbyDemand::NotNeeded),
    );
    rig.lens.poll();
    assert_eq!(
        rig.lens.rig.fake.open_camera(),
        Some(camera_contract::fixtures::camera_id("1"))
    );
    rig.lens.frames(1);

    rig.lens.intents.publish(
        LensIntent::without_standby(
            LensFacing::Back,
            ZoomRatio::new(1.0).expect("1.0"),
            ZoomGesture::Discrete,
        )
        .with_standby(StandbyDemand::NotNeeded),
    );
    rig.lens.poll();
    assert_eq!(rig.lens.rig.fake.open_camera(), Some(wide_id()));
    rig.lens.frames(1);

    // После окончания записи блокировка снимается и переключение 0.6× снова работает.
    assert_eq!(
        rig.lens.rig.send(CameraCommand::SetVideoRecordingActivity {
            activity: VideoRecordingActivity::Inactive,
        }),
        CommandOutcome::Accepted
    );
    assert!(!rig.lens.rig.engine.status().lens.rear_lens_locked);
    rig.intent(0.6, ZoomGesture::Discrete, StandbyDemand::NotNeeded);
    assert_eq!(
        rig.lens.rig.fake.open_camera(),
        Some(camera_contract::fixtures::camera_id("3"))
    );
}

#[test]
fn recording_flip_at_50_and_60_fps_falls_back_to_30_on_front_and_restores_target_fps_on_back() {
    for target_fps in [60_u32, 50_u32] {
        let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
        let expected_configure = if target_fps == 60 {
            CommandOutcome::AlreadyInState
        } else {
            CommandOutcome::Accepted
        };
        assert_eq!(
            rig.lens.rig.send(CameraCommand::Configure {
                mode: mode_raw10_4x3_at(target_fps),
            }),
            expected_configure
        );
        assert_eq!(
            rig.lens.rig.send(CameraCommand::SetVideoRecordingActivity {
                activity: VideoRecordingActivity::Active,
            }),
            CommandOutcome::Accepted
        );
        rig.lens.frames(2);
        rig.lens.rig.fresh_events();
        rig.lens.rig.fake.take_calls();

        // На фронте запрашиваемые 50/60 недостижимы -> откат на 30.
        rig.lens.rig.fake.push_configure_failure(not_achievable(target_fps));
        rig.lens.intent_discrete(LensFacing::Front, 1.0);

        let rates = configured_rates(&rig.lens.rig.fake.take_calls());
        assert_eq!(rates, vec![("1".to_owned(), target_fps), ("1".to_owned(), 30)]);
        let events = rig.lens.rig.fresh_events();
        assert!(events.iter().any(|e| matches!(
            e,
            CameraEvent::StreamDegraded { requested, fallback, .. }
                if requested.frame_rate.frames_per_second() == target_fps
                    && fallback.frame_rate.frames_per_second() == 30
        )));
        rig.lens.frames(2);

        // Возврат на заднюю — снова честные target_fps (50 или 60).
        rig.lens.intent_discrete(LensFacing::Back, 1.0);
        let back_rates = configured_rates(&rig.lens.rig.fake.take_calls());
        assert_eq!(back_rates, vec![("2".to_owned(), target_fps)]);
    }
}

#[test]
fn recording_flip_at_24_fps_stays_24_fps_on_front() {
    let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
    assert_eq!(
        rig.lens.rig.send(CameraCommand::Configure {
            mode: mode_raw10_4x3_at(24),
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.lens.rig.send(CameraCommand::SetVideoRecordingActivity {
            activity: VideoRecordingActivity::Active,
        }),
        CommandOutcome::Accepted
    );
    rig.lens.frames(2);
    rig.lens.rig.fresh_events();
    rig.lens.rig.fake.take_calls();

    rig.lens.intent_discrete(LensFacing::Front, 1.0);
    assert_eq!(
        configured_rates(&rig.lens.rig.fake.take_calls()),
        vec![("1".to_owned(), 24)]
    );
    assert!(
        !rig.lens
            .rig
            .fresh_events()
            .iter()
            .any(|e| matches!(e, CameraEvent::StreamDegraded { .. }))
    );
}

fn up_to(fps: u32) -> StandbyPolicy {
    StandbyPolicy::UpToFrameRate(TargetFrameRate::new(fps).expect("частота"))
}

/// Выше разрешённой частоты соседняя камера холодная: уже прогретая закрывается, новый спрос её не поднимает, а объектив
/// меняется обычным путём. Снятое ограничение возвращает прежнее поведение при том же спросе экрана.
#[test]
fn above_the_allowed_rate_neighbours_stay_cold_and_the_lens_still_changes_by_reopening() {
    let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
    rig.wheel_at(1.2);
    rig.make_standby_ready(0);
    assert_eq!(rig.slot_state(0), StandbySlotState::Ready);
    rig.calls();
    rig.lens.rig.fresh_events();

    let forbid = CameraCommand::SetStandbyPolicy { policy: up_to(30) };
    assert_eq!(rig.lens.rig.send(forbid.clone()), CommandOutcome::Accepted);
    assert_eq!(rig.lens.rig.send(forbid), CommandOutcome::AlreadyInState);
    assert!(rig.calls().contains(&"close_standby"), "прогретая камера закрыта сразу");
    assert_eq!(rig.slot_state(0), StandbySlotState::Idle);
    assert_eq!(rig.lens.rig.engine.status().lens.standby_policy, up_to(30));

    rig.wheel_at(1.1);
    assert!(
        !rig.calls().contains(&"open_standby_device"),
        "спрос щипка её не поднимает"
    );
    rig.wheel_at(0.6);
    let calls = rig.calls();
    assert!(calls.contains(&"close_device"), "{calls:?}");
    assert!(!calls.contains(&"swap_standby_with_primary"), "{calls:?}");
    rig.lens.frames(1);
    assert_eq!(
        rig.lens.rig.engine.status().lens.switch,
        LensSwitchState::Steady {
            role: LensRole::UltraWide
        }
    );

    rig.lens.rig.send(CameraCommand::SetStandbyPolicy {
        policy: StandbyPolicy::Unrestricted,
    });
    assert!(
        rig.calls().contains(&"open_standby_device"),
        "спрос экрана действует: соседняя камера снова греется"
    );
}

#[test]
fn at_the_allowed_rate_the_neighbour_is_warmed_as_usual() {
    let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
    rig.lens.rig.send(CameraCommand::Configure {
        mode: mode_raw10_4x3_at(30),
    });
    rig.lens.frames(2);
    rig.lens.rig.send(CameraCommand::SetStandbyPolicy { policy: up_to(30) });
    rig.calls();

    rig.wheel_at(1.2);
    assert_eq!(rig.slot_state(0), StandbySlotState::Warming);
}
