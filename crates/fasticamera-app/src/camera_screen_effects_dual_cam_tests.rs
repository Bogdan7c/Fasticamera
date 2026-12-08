//! Тесты доставки эффектов `Dual-Cam` (`SetDualCamCamera` и `UpdateDualCamRender`) в `EffectExecutor`.

use super::*;

#[test]
fn dual_cam_effects_deliver_camera_request_and_render_config() {
    let (mut executor, rig) = build_executor(Behavior::default());
    let pip = video_contract::PipGeometry {
        aspect: video_contract::PipAspectRatio::MatchFrame,
        window_source: video_contract::DualCamWindowSource::RearInPip,
        ..video_contract::PipGeometry::default()
    };

    executor.execute(vec![
        Effect::SetDualCamCamera(true),
        Effect::UpdateDualCamRender(DualCamRenderIntent {
            enabled: true,
            pip,
            mirror_front_in_output: true,
        }),
        Effect::SetDualCamCamera(false),
    ]);

    let reqs = rig.dual_cam_requests.lock().expect("замок").clone();
    assert_eq!(
        reqs,
        vec![
            DualCamCommandRequest::Active {
                preferred_front_size: Some(PixelSize::new(2304, 1728)),
                max_fps: 30,
            },
            DualCamCommandRequest::Off,
        ]
    );
    assert_eq!(executor.counters().camera.sent, 2);
    assert_eq!(executor.counters().dual_cam.delivered, 1);

    let adjustments = rig.render.adjustments.lock().expect("замок");
    assert!(adjustments.iter().any(|adj| matches!(
        adj,
        RenderAdjustment::Viewfinder(ViewfinderCommand::SetDualCam(cfg))
            if cfg.enabled && cfg.mirror_front_in_output && cfg.pip == pip
    )));
}

#[test]
fn dual_cam_camera_queue_full_increments_counter_without_losing_render_updates() {
    let (mut executor, _rig) = build_executor(Behavior {
        camera: CameraIntentOutcome::QueueFull,
        ..Behavior::default()
    });
    executor.execute(vec![
        Effect::SetDualCamCamera(true),
        Effect::UpdateDualCamRender(DualCamRenderIntent::default()),
    ]);
    assert_eq!(executor.counters().camera.queue_full, 1);
    assert_eq!(executor.counters().camera.sent, 0);
    assert_eq!(executor.counters().dual_cam.delivered, 1);
}
