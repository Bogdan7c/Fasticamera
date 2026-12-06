use isp_vulkan::viewfinder::IspStage;

use super::*;
use crate::power_measurement::AbPowerExperiment;
use crate::viewfinder_scenario_config::IspStageSetting;

fn suppressing(works: &[SuppressibleGpuWork]) -> GpuWorkSuppression {
    works
        .iter()
        .fold(GpuWorkSuppression::NONE, |mask, work| mask.suppressing(*work))
}

#[test]
fn a_stage_row_turns_off_exactly_that_stage_and_touches_no_other_lever() {
    let states = RowStates::of(StageBudgetRowSetting::Stage(IspStageSetting::Tone));
    assert_eq!(states.on, WorkState::PRODUCT);
    assert_eq!(states.off.painter, ViewfinderPainter::Isp);
    assert_eq!(states.off.stages, IspStageSet::ALL.without(IspStage::Tone));
    assert_eq!(states.off.suppression, GpuWorkSuppression::NONE);
    assert_eq!(states.off.display, DisplayDemand::Untouched);
    assert_eq!(states.cost, CostMetric::IspDispatch);
    assert!(!states.drives_suppression(), "старая строка команду подавления не шлёт");
}

#[test]
fn whole_viewfinder_swaps_the_painter_for_the_debug_mosaic_and_nothing_else() {
    let states = RowStates::of(StageBudgetRowSetting::WholeViewfinder);
    assert_eq!(states.on, WorkState::PRODUCT);
    assert_eq!(
        states.off,
        WorkState {
            painter: ViewfinderPainter::DebugMosaic,
            ..WorkState::PRODUCT
        }
    );
    assert_eq!(states.cost, CostMetric::FrameTotal);
    assert!(!states.drives_suppression());
}

#[test]
fn color_scopes_suppresses_only_the_scopes_in_window_b() {
    let states = RowStates::of(StageBudgetRowSetting::ColorScopes);
    assert_eq!(states.on, WorkState::PRODUCT);
    assert_eq!(states.off.suppression, suppressing(&[SuppressibleGpuWork::ColorScopes]));
    assert_eq!(states.off.painter, ViewfinderPainter::Isp);
    assert_eq!(states.off.stages, IspStageSet::ALL);
    assert_eq!(states.cost, CostMetric::ColorScopes);
    assert!(states.drives_suppression());
}

#[test]
fn denoise_row_suppresses_only_viewfinder_denoise_in_window_b() {
    let states = RowStates::of(StageBudgetRowSetting::Denoise);
    assert_eq!(states.on, WorkState::PRODUCT);
    assert_eq!(
        states.off.suppression,
        suppressing(&[SuppressibleGpuWork::ViewfinderDenoise])
    );
    assert_eq!(states.off.painter, ViewfinderPainter::Isp);
    assert_eq!(states.off.stages, IspStageSet::ALL);
    assert_eq!(states.cost, CostMetric::FrameTotal);
    assert!(states.drives_suppression());
}

#[test]
fn ui_overlay_suppresses_only_the_ui_drawing_in_window_b() {
    let states = RowStates::of(StageBudgetRowSetting::UiOverlay);
    assert_eq!(states.on, WorkState::PRODUCT);
    assert_eq!(
        states.off.suppression,
        suppressing(&[SuppressibleGpuWork::UiOverlayDrawing])
    );
    assert_eq!(states.off.painter, ViewfinderPainter::Isp);
    assert_eq!(states.cost, CostMetric::UiOverlay);
}

#[test]
fn whole_product_is_the_camera_without_our_processing_and_without_ui() {
    let states = RowStates::of(StageBudgetRowSetting::WholeProduct);
    assert_eq!(states.on, WorkState::PRODUCT);
    assert_eq!(states.off.painter, ViewfinderPainter::DebugMosaic);
    assert_eq!(
        states.off.suppression,
        suppressing(&[SuppressibleGpuWork::ColorScopes, SuppressibleGpuWork::UiOverlayDrawing])
    );
    assert_eq!(states.cost, CostMetric::FrameTotal);
}

#[test]
fn display_row_asks_120_with_a_held_touch_in_a_and_60_without_touches_in_b() {
    let states = RowStates::of(StageBudgetRowSetting::Display120Hz);
    assert_eq!(states.on.display, DisplayDemand::Hz120WithHeldTouch);
    assert_eq!(states.on.display.target_hz(), Some(120.0));
    assert!(states.on.display.holds_touch());
    assert_eq!(states.off.display, DisplayDemand::Hz60);
    assert_eq!(states.off.display.target_hz(), Some(60.0));
    assert!(!states.off.display.holds_touch());
    // Остальное — продукт в обоих окнах: меряем только частоту.
    assert_eq!(
        (states.on.painter, states.on.stages),
        (states.off.painter, states.off.stages)
    );
    assert_eq!(states.on.suppression, GpuWorkSuppression::NONE);
    assert!(!states.drives_suppression());
}

#[test]
fn abba_order_is_unchanged_for_the_new_rows_a_is_the_first_window_of_even_pairs() {
    // Расписание живёт в эксперименте; строка лишь говорит, что такое A и B. Окна: A B | B A | A B.
    let stages: Vec<StageSetting> = (0..6).map(AbPowerExperiment::stage_of).collect();
    assert_eq!(
        stages,
        [
            StageSetting::On,
            StageSetting::Off,
            StageSetting::Off,
            StageSetting::On,
            StageSetting::On,
            StageSetting::Off
        ]
    );
    let states = RowStates::of(StageBudgetRowSetting::UiOverlay);
    let applied: Vec<bool> = stages
        .iter()
        .map(|stage| states.state_for(*stage).suppression.is_none())
        .collect();
    assert_eq!(applied, [true, false, false, true, true, false]);
}

// --- 14o: строки вида ---

#[test]
fn every_look_row_sets_a_look_lever_in_both_windows_and_leaves_the_other_levers_at_the_product() {
    use crate::look_row::LookRow;
    for row in LookRow::ALL {
        let states = RowStates::of(StageBudgetRowSetting::Look(row));
        assert_eq!(states.on.look, Some(row.on_look()), "{}", row.name());
        assert_eq!(states.off.look, Some(row.off_look()), "{}", row.name());
        assert!(states.drives_look());
        assert_eq!(states.cost, CostMetric::FrameTotal);
        for state in [states.on, states.off] {
            assert_eq!(
                WorkState { look: None, ..state },
                WorkState::PRODUCT,
                "{}: строка вида не трогает рисовальщик, стадии, подавление и частоту",
                row.name()
            );
        }
        assert!(!states.drives_suppression());
    }
}

#[test]
fn rows_that_are_not_look_rows_never_set_a_look_lever() {
    for row in StageBudgetRowSetting::all_rows()
        .into_iter()
        .filter(|row| !matches!(row, StageBudgetRowSetting::Look(_)))
    {
        let states = RowStates::of(row);
        assert!(!states.drives_look(), "{}", row.name());
        assert_eq!(states.on.look, None);
        assert_eq!(states.off.look, None);
    }
}

#[test]
fn denoise_submode_rows_isolate_modes_and_alignment_without_polluting_other_rows() {
    use render_loop::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};

    let bil_no_align = RowStates::of(StageBudgetRowSetting::DenoiseBilateralNoAlign);
    assert!(bil_no_align.drives_denoise());
    assert!(bil_no_align.drives_suppression());
    assert_eq!(bil_no_align.on.denoise_mode, Some(ViewfinderDenoiseMode::Bilateral5x5));
    assert_eq!(
        bil_no_align.on.denoise_alignment,
        Some(ViewfinderDenoiseAlignment::GyroOnly)
    );
    assert_eq!(
        bil_no_align.off.suppression,
        suppressing(&[SuppressibleGpuWork::ViewfinderDenoise])
    );

    let align_only = RowStates::of(StageBudgetRowSetting::DenoiseAlignmentOnly);
    assert!(align_only.drives_denoise());
    assert!(!align_only.drives_suppression());
    assert_eq!(
        align_only.on.denoise_alignment,
        Some(ViewfinderDenoiseAlignment::GyroAndImage)
    );
    assert_eq!(
        align_only.off.denoise_alignment,
        Some(ViewfinderDenoiseAlignment::GyroOnly)
    );

    let spatial_delta = RowStates::of(StageBudgetRowSetting::DenoiseSpatialDelta);
    assert!(spatial_delta.drives_denoise());
    assert_eq!(spatial_delta.on.denoise_mode, Some(ViewfinderDenoiseMode::Bilateral5x5));
    assert_eq!(
        spatial_delta.off.denoise_mode,
        Some(ViewfinderDenoiseMode::ChromaOnlyHalfRes)
    );

    let chroma_3x3 = RowStates::of(StageBudgetRowSetting::DenoiseChroma3x3Align);
    assert!(chroma_3x3.drives_denoise());
    assert!(chroma_3x3.drives_suppression());
    assert_eq!(
        chroma_3x3.on.denoise_mode,
        Some(ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3)
    );
    assert_eq!(
        chroma_3x3.on.denoise_alignment,
        Some(ViewfinderDenoiseAlignment::GyroAndImage)
    );

    let bil_3x3 = RowStates::of(StageBudgetRowSetting::DenoiseBilateral3x3Align);
    assert!(bil_3x3.drives_denoise());
    assert!(bil_3x3.drives_suppression());
    assert_eq!(bil_3x3.on.denoise_mode, Some(ViewfinderDenoiseMode::Bilateral3x3));
    assert_eq!(
        bil_3x3.on.denoise_alignment,
        Some(ViewfinderDenoiseAlignment::GyroAndImage)
    );

    for row in StageBudgetRowSetting::all_rows() {
        let is_submode = matches!(
            row,
            StageBudgetRowSetting::DenoiseBilateralNoAlign
                | StageBudgetRowSetting::DenoiseChromaAlign
                | StageBudgetRowSetting::DenoiseChromaNoAlign
                | StageBudgetRowSetting::DenoiseAlignmentOnly
                | StageBudgetRowSetting::DenoiseBilateral3x3Align
                | StageBudgetRowSetting::DenoiseChroma3x3Align
                | StageBudgetRowSetting::DenoiseSpatialDelta
                | StageBudgetRowSetting::DenoiseAutoDaylightBypass
        );
        assert_eq!(RowStates::of(row).drives_denoise(), is_submode, "{}", row.name());
    }

    let bypass = RowStates::of(StageBudgetRowSetting::DenoiseAutoDaylightBypass);
    assert!(bypass.drives_denoise());
    assert_eq!(
        bypass.on.denoise_policy,
        Some(render_loop::config::ViewfinderDenoisePolicy::Manual {
            layers: render_loop::config::ViewfinderDenoiseManualLayers::ALL_ON,
        })
    );
    assert_eq!(
        bypass.off.denoise_policy,
        Some(render_loop::config::ViewfinderDenoisePolicy::Auto {
            preset: render_loop::config::AutoPolicyPreset::Balanced,
        })
    );
}
