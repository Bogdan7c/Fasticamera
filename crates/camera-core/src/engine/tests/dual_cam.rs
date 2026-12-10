//! Тесты одновременной вторичной камеры `Dual-Cam` в `camera-core` (`VD17`).

use std::time::Duration;

use camera_contract::availability::CameraUnavailableReason;
use camera_contract::control::CaptureIntent;
use camera_contract::dual_cam::{DualCamCommandRequest, DualCamPhase};
use camera_contract::geometry::PixelSize;
use camera_contract::ids::{CameraTarget, LensFacing, LensRole};
use camera_contract::zoom::{LensIntent, StandbyDemand, ZoomGesture, ZoomRatio};

use crate::backend::{DeviceErrorKind, OpenFailure};
use crate::backend_standby::StandbySlotId;
use crate::command::{CameraCommand, CommandOutcome};
use crate::fake::{BackendCall, FakeEventDelivery};
use crate::request_controls::ExposurePlan;
use crate::state::{CameraState, ClosedReason};

use super::lens_support::LensRig;

fn dual_cam_2304x1728() -> DualCamCommandRequest {
    DualCamCommandRequest::Active {
        preferred_front_size: Some(PixelSize {
            width: 2304,
            height: 1728,
        }),
        max_fps: 30,
    }
}

fn publish_standby_intent(lens: &mut LensRig, ratio: f32, standby: StandbyDemand) {
    lens.intents.publish(LensIntent {
        facing: LensFacing::Back,
        ratio: ZoomRatio::new(ratio).expect("ratio"),
        gesture: ZoomGesture::Continuous,
        standby,
    });
    lens.poll();
}

#[test]
fn dual_cam_opens_front_at_2304x1728_30fps_closes_standby_and_survives_cold_rear_switch() {
    let mut lens = LensRig::streaming_on_wide();
    // Поднимаем тёплую камеру заранее, чтобы убедиться: включение Dual-Cam принудительно её гасит.
    publish_standby_intent(&mut lens, 1.0, StandbyDemand::KeepNeighbourWarm);
    assert!(lens.rig.fake.standby_camera(StandbySlotId::new(0)).is_some());

    // Включаем Dual-Cam на активной основной камере `2` (4:3 @ 60 fps).
    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: dual_cam_2304x1728(),
        }),
        CommandOutcome::Accepted
    );

    // Тёплая закрыта (`66 + 33 + 33 > 100`), вторичная фронталка `1` открыта на `2304×1728 @ 30 fps`.
    assert_eq!(lens.rig.fake.standby_camera(StandbySlotId::new(0)), None);
    assert_eq!(
        lens.rig.fake.secondary_camera().map(|c| c.as_str().to_owned()),
        Some("1".to_owned())
    );
    let sec_stream = lens.rig.fake.secondary_stream().expect("secondary stream");
    assert_eq!(
        sec_stream.buffer_size,
        PixelSize {
            width: 2304,
            height: 1728
        }
    );
    assert_eq!(sec_stream.frame_rate.frames_per_second(), 30);
    // У вторичной свой автономный вендорский AE с поправкой -8 шагов (-1.33 EV под scene_middle_gray=0.075).
    let (intent, sec_controls) = lens
        .rig
        .fake
        .secondary_repeating_request()
        .expect("secondary repeating");
    assert_eq!(intent, CaptureIntent::Preview);
    assert!(matches!(
        sec_controls.exposure,
        ExposurePlan::VendorAuto {
            compensation_steps: -8,
            ..
        }
    ));

    // Пришёл первый результат вторичной — фаза `Streaming`.
    assert_eq!(lens.rig.fake.complete_secondary_frames(), FakeEventDelivery::Sent);
    lens.rig.pump();
    let status_before_switch = lens.rig.engine.status();
    assert_eq!(status_before_switch.dual_cam.phase, DualCamPhase::Streaming);
    assert_eq!(status_before_switch.dual_cam.open_count, 1);

    // Холодное переключение задней камеры `1× → 0.6×` (UltraWide) во время Dual-Cam:
    // тёплая остаётся выключенной, основная переоткрывается на ширик, а вторичная НЕ закрывается.
    lens.rig.fake.take_calls();
    assert_eq!(
        lens.rig.send(CameraCommand::SwitchTo {
            role: LensRole::UltraWide
        }),
        CommandOutcome::Accepted
    );
    let calls = lens.rig.fake.take_calls();
    assert!(
        calls.iter().any(|c| matches!(c, BackendCall::CloseDevice)),
        "задняя должна переоткрываться холодным путём"
    );
    assert!(
        !calls.iter().any(|c| matches!(c, BackendCall::CloseSecondary)),
        "фронталка не должна закрываться при 0.6x <-> 1x"
    );
    assert!(
        !calls.iter().any(|c| matches!(c, BackendCall::OpenStandbyDevice { .. })),
        "тёплая запрещена в Dual-Cam"
    );

    let status_after_switch = lens.rig.engine.status();
    assert_eq!(status_after_switch.dual_cam.phase, DualCamPhase::Streaming);
    assert_eq!(status_after_switch.dual_cam.open_count, 1);
    assert_eq!(
        status_after_switch
            .configured
            .as_ref()
            .map(|c| c.stream.camera.as_str()),
        Some("3")
    );
}

#[test]
fn dual_cam_unsupported_or_secondary_failure_leaves_primary_streaming() {
    let mut lens = LensRig::streaming_on_wide();
    lens.rig.fake.set_secondary_supported(false);

    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: dual_cam_2304x1728(),
        }),
        CommandOutcome::Accepted
    );
    let status = lens.rig.engine.status();
    assert_eq!(status.dual_cam.phase, DualCamPhase::Failed);
    assert!(status.dual_cam.failure_reason.is_some());
    assert!(matches!(status.state, CameraState::Streaming { .. }));

    // Включаем поддержку, но программируем ошибку открытия, затем успешный повтор новой командой.
    lens.rig.fake.set_secondary_supported(true);
    lens.rig.fake.push_secondary_open_result(Err(OpenFailure::Unavailable {
        reason: CameraUnavailableReason::InUseByAnotherClient,
    }));
    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: DualCamCommandRequest::Off,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: dual_cam_2304x1728(),
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(lens.rig.engine.status().dual_cam.phase, DualCamPhase::Failed);
    assert!(matches!(lens.rig.engine.status().state, CameraState::Streaming { .. }));

    // Отключение и повторное включение успешно поднимает вторичную; затем ошибка устройства
    // вторичной переводит в Failed только её, а основная продолжает работать.
    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: DualCamCommandRequest::Off,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: dual_cam_2304x1728(),
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(lens.rig.engine.status().dual_cam.phase, DualCamPhase::Streaming);

    assert_eq!(
        lens.rig.fake.fail_secondary_device(DeviceErrorKind::CameraDevice),
        FakeEventDelivery::Sent
    );
    lens.rig.pump();
    assert_eq!(lens.rig.engine.status().dual_cam.phase, DualCamPhase::Failed);
    assert!(matches!(lens.rig.engine.status().state, CameraState::Streaming { .. }));
}

#[test]
fn dual_cam_closes_cleanly_on_off_background_and_close() {
    let mut lens = LensRig::streaming_on_wide();
    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: dual_cam_2304x1728(),
        }),
        CommandOutcome::Accepted
    );
    assert!(lens.rig.fake.secondary_camera().is_some());

    // В фоне закрываются обе камеры, при возврате на передний план Dual-Cam восстанавливается.
    assert_eq!(lens.rig.send(CameraCommand::EnterBackground), CommandOutcome::Accepted);
    assert_eq!(lens.rig.fake.secondary_camera(), None);
    assert!(matches!(
        lens.rig.engine.status().state,
        CameraState::Closed {
            reason: ClosedReason::AppInBackground
        }
    ));

    assert_eq!(lens.rig.send(CameraCommand::EnterForeground), CommandOutcome::Accepted);
    assert!(lens.rig.fake.secondary_camera().is_some());
    assert_eq!(lens.rig.engine.status().dual_cam.phase, DualCamPhase::Streaming);

    // Выключение Dual-Cam закрывает только вторичную, основная остаётся стримить,
    // после чего тёплая камера снова разрешена.
    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: DualCamCommandRequest::Off,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(lens.rig.fake.secondary_camera(), None);
    assert_eq!(lens.rig.engine.status().dual_cam.phase, DualCamPhase::Inactive);
    assert!(matches!(lens.rig.engine.status().state, CameraState::Streaming { .. }));

    lens.rig.advance(Duration::from_millis(50));
    publish_standby_intent(&mut lens, 1.0, StandbyDemand::KeepNeighbourWarm);
    assert!(lens.rig.fake.standby_camera(StandbySlotId::new(0)).is_some());

    // И `Close` закрывает всё, если Dual-Cam снова включить и закрыть движок.
    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: dual_cam_2304x1728(),
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(lens.rig.send(CameraCommand::Close), CommandOutcome::Accepted);
    assert_eq!(lens.rig.fake.secondary_camera(), None);
    assert_eq!(
        lens.rig.send(CameraCommand::Open {
            target: CameraTarget::Role(LensRole::Wide)
        }),
        CommandOutcome::Accepted
    );
}

#[test]
fn secondary_front_stream_takes_exactly_the_requested_file_rate_without_a_hidden_ceiling() {
    // F1: частота фронталки — частота файла из спецификации взвода (24 и 30), а не `clamp(1, 30)`.
    for requested_fps in [24, 30] {
        let mut lens = LensRig::streaming_on_wide();
        assert_eq!(
            lens.rig.send(CameraCommand::SetDualCam {
                request: DualCamCommandRequest::Active {
                    preferred_front_size: Some(PixelSize {
                        width: 2304,
                        height: 1728
                    }),
                    max_fps: requested_fps,
                },
            }),
            CommandOutcome::Accepted
        );
        let stream = lens.rig.fake.secondary_stream().expect("вторичный поток открыт");
        assert_eq!(
            stream.frame_rate.frames_per_second(),
            requested_fps,
            "фронталка просит ровно частоту файла"
        );
    }
}

#[test]
fn secondary_front_with_a_zero_rate_fails_loudly_instead_of_substituting_another_rate() {
    let mut lens = LensRig::streaming_on_wide();
    lens.rig.send(CameraCommand::SetDualCam {
        request: DualCamCommandRequest::Active {
            preferred_front_size: None,
            max_fps: 0,
        },
    });
    let status = lens.rig.engine.status();
    assert_eq!(status.dual_cam.phase, DualCamPhase::Failed);
    assert!(
        lens.rig.fake.secondary_stream().is_none(),
        "вторичная камера не открывалась"
    );
}
