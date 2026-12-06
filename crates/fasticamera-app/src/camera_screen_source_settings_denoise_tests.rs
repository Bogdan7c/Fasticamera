//! Сквозные тесты настроек шумодава и режима DNG сквозь `CameraScreenSource`:
//! изменения видоискателя (DN102–DN104) и `StillPlanSettings` (сессия 10 `denoise`, DN8/DN9).

use super::*;

#[test]
fn denoise_preview_and_alignment_changes_reach_renderer_without_touching_still_plan() {
    use render_loop::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
    use settings_contract::{DenoiseModeSetting, ImageAlignmentSetting};
    use still_contract::denoise::StillDenoiseMode;

    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    // Смена режима снимка не должна слать команду живому рендеру.
    stand.change(SettingChange::DenoisePhotoMode(DenoiseModeSetting::Bilateral5x5));
    assert_eq!(stand.still_plan.current().denoise.mode, StillDenoiseMode::Bilateral5x5);

    stand.change(SettingChange::DenoisePreviewMode(DenoiseModeSetting::ChromaOnly5x5));
    stand.change(SettingChange::DenoiseImageAlignment(ImageAlignmentSetting::Off));
    stand.change(SettingChange::DenoisePreviewMode(DenoiseModeSetting::Off));
    assert_eq!(
        stand.still_plan.current().denoise.mode,
        StillDenoiseMode::Bilateral5x5,
        "смена режима превью не меняет выбранный режим снимка"
    );

    let adjustments = stand.render.adjustments.lock().expect("замок");
    let modes: Vec<ViewfinderDenoiseMode> = adjustments
        .iter()
        .filter_map(|adj| match adj {
            RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseMode(mode)) => Some(*mode),
            _ => None,
        })
        .collect();
    let alignments: Vec<ViewfinderDenoiseAlignment> = adjustments
        .iter()
        .filter_map(|adj| match adj {
            RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseAlignment(align)) => Some(*align),
            _ => None,
        })
        .collect();
    assert_eq!(
        modes,
        vec![
            ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
            ViewfinderDenoiseMode::ChromaOnlyHalfRes,
            ViewfinderDenoiseMode::Off,
        ]
    );
    assert_eq!(
        alignments,
        vec![
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderDenoiseAlignment::GyroOnly,
        ]
    );
}

#[test]
fn dng_mode_and_photo_denoise_changes_reach_the_still_plan_live() {
    use settings_contract::{DenoiseModeSetting, DngModeSetting, ImageAlignmentSetting};
    use still_contract::denoise::{DngOutputMode, StillDenoiseAlignment, StillDenoiseMode};
    use still_contract::plan::{FrameSelection, StillId};

    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();

    let planned_before = stand.still_plan.current();
    assert_eq!(planned_before.dng_mode, DngOutputMode::Untouched);
    assert_eq!(planned_before.denoise.mode, StillDenoiseMode::Bilateral3x3);
    assert_eq!(planned_before.denoise.alignment, StillDenoiseAlignment::GyroAndImage);

    stand.change(SettingChange::DngMode(DngModeSetting::Cleaned));
    stand.change(SettingChange::DenoisePhotoMode(DenoiseModeSetting::ChromaOnly5x5));
    stand.change(SettingChange::DenoiseImageAlignment(ImageAlignmentSetting::Off));

    let planned_after = stand.still_plan.current();
    assert_eq!(planned_after.dng_mode, DngOutputMode::Cleaned);
    assert_eq!(planned_after.denoise.mode, StillDenoiseMode::ChromaOnlyHalfRes);
    assert_eq!(planned_after.denoise.alignment, StillDenoiseAlignment::GyroOnly);
    assert_eq!(
        planned_before.dng_mode,
        DngOutputMode::Untouched,
        "копия настроек, взятая до смены, не меняется"
    );

    stand.close_settings_page();
    stand.act(ScreenAction::ShutterTapped {
        at: MonotonicNanos::from_nanos(stand.now_ms * 1_000_000),
    });
    let request = stand.capture.0.lock().expect("замок").pop().expect("запрос снимка");
    let plan = crate::still_capture_service::plan_from_shot(
        StillId(7),
        &request,
        crate::look_test_support::neutral_recipe(),
        FrameSelection::ShownAtPress,
        &planned_after,
    );
    assert_eq!(plan.outputs.dng_mode, DngOutputMode::Cleaned);
    assert_eq!(plan.denoise.mode, StillDenoiseMode::ChromaOnlyHalfRes);
    assert_eq!(plan.denoise.alignment, StillDenoiseAlignment::GyroOnly);

    stand.open_settings_page();
    stand.change(SettingChange::DngMode(DngModeSetting::Untouched));
    stand.change(SettingChange::DenoisePhotoMode(DenoiseModeSetting::Off));
    let planned_off = stand.still_plan.current();
    assert_eq!(planned_off.dng_mode, DngOutputMode::Untouched);
    assert_eq!(planned_off.denoise.mode, StillDenoiseMode::Off);
}

#[test]
fn denoise_strength_reaches_renderer_and_still_plan_without_resetting_other_denoise_settings() {
    use render_loop::config::DenoiseStrength;
    use settings_contract::DenoiseStrengthSetting;
    use still_contract::denoise::StillDenoiseStrength;

    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    assert_eq!(
        stand.still_plan.current().denoise.strength,
        StillDenoiseStrength::Standard
    );

    stand.change(SettingChange::DenoiseStrength(DenoiseStrengthSetting::Light));
    assert_eq!(stand.still_plan.current().denoise.strength, StillDenoiseStrength::Light);

    stand.change(SettingChange::DenoiseStrength(DenoiseStrengthSetting::Strong));
    assert_eq!(
        stand.still_plan.current().denoise.strength,
        StillDenoiseStrength::Strong
    );

    let adjustments = stand.render.adjustments.lock().expect("замок");
    let strengths: Vec<DenoiseStrength> = adjustments
        .iter()
        .filter_map(|adj| match adj {
            RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseStrength(s)) => Some(*s),
            _ => None,
        })
        .collect();
    assert_eq!(
        strengths,
        vec![
            DenoiseStrength::Standard,
            DenoiseStrength::Light,
            DenoiseStrength::Strong,
        ]
    );
}
