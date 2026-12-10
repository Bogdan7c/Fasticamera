//! Тесты эффектов `Dual-Cam` в `EffectExecutor` (D1, пакет P2).
//!
//! Камеру и композицию `Dual-Cam` включает только взвод превью (`ArmPreview`); эффект `UpdateDualCamRender` — живой
//! канал геометрии карточки (перенос, щипок, зеркало) и идёт рендеру командой `SetDualCam`, движку камеры не уходит.

use super::*;

#[test]
fn dual_cam_render_effect_goes_to_render_only_and_never_to_the_camera_engine() {
    let (mut executor, rig) = build_executor(Behavior::default());
    let pip = video_contract::PipGeometry {
        aspect: video_contract::PipAspectRatio::MatchFrame,
        window_source: video_contract::DualCamWindowSource::RearInPip,
        ..video_contract::PipGeometry::default()
    };

    executor.execute(vec![Effect::UpdateDualCamRender(DualCamRenderIntent {
        enabled: true,
        pip,
        mirror_front_in_output: true,
    })]);

    // Движку камеры ничего не ушло: второго пути включения нет.
    assert_eq!(executor.counters().camera.sent, 0);
    assert!(rig.intents.lock().expect("замок").is_empty());
    assert_eq!(executor.counters().dual_cam.delivered, 1);

    let adjustments = rig.render.adjustments.lock().expect("замок");
    assert!(adjustments.iter().any(|adj| matches!(
        adj,
        RenderAdjustment::Viewfinder(ViewfinderCommand::SetDualCam(cfg))
            if cfg.enabled && cfg.mirror_front_in_output && cfg.pip == pip
    )));
}
