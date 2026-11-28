//! Коррекция виньетирования видоискателя на ходу (сессия 16, решение 173) на ПИКСЕЛЯХ через настоящий бэкенд показа:
//! RADV, headless-показ, полная validation, подставная камера с калибровкой виньетирования.
//!
//! Сцена — равномерный серый кадр, калибровка поднимает углы вдвое (центр ×1). Поэтому:
//! * коррекция включена — углы ярче центра (корректирующее усиление применено к равномерному свету);
//! * `SetLensShading(Disabled)` — вся картинка равна эталону без коррекции (углы не отличаются от центра);
//! * половинная сила — угол между «выключено» и «полная»;
//! * команда не трогает вид и основу тона.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;

use camera_contract::fixtures::camera_id;
use camera_contract::lens_shading::{
    LensShadingCalibration, LensShadingCalibrationState, LensShadingGainGrid, ValidAreaOnSensor,
};
use isp_model::lens_shading::{CorrectionStrength, LensShadingControl};
use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig};
use render_loop::viewfinder::{ViewfinderCommand, ViewfinderCommandOutcome};
use render_loop::vulkan_backend::ViewfinderReadback;
use viewfinder_rig::{FRAME_SIZE, TOLERANCE, ViewfinderBench, neutral_gray, reference_color, stream_passport};

/// Паспорт потока: сетка 3×3, углы усилены вдвое во всех каналах, центр — единица.
fn vignetting_passport() -> camera_contract::frame_passport::StreamPassport {
    let mut passport = stream_passport();
    let corner = [2.0_f32; 4];
    let middle = [1.0_f32; 4];
    let mut points = vec![corner; 9];
    points[4] = middle;
    let grid = LensShadingGainGrid::new(3, 3, points).expect("сетка");
    passport.sensor_area = ValidAreaOnSensor::whole_active_array(FRAME_SIZE);
    passport.lens_shading = LensShadingCalibrationState::Calibrated(Arc::new(LensShadingCalibration {
        camera: camera_id("2"),
        active_array: FRAME_SIZE,
        grid,
    }));
    passport
}

fn config() -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        ..RenderLoopConfig::default()
    }
}

/// Яркость (зелёный канал) пикселя изображения видоискателя.
fn green_at(image: &ViewfinderReadback, x: u32, y: u32) -> f32 {
    let index = usize::try_from(y * image.width + x).expect("индекс");
    image.pixels[index][1]
}

/// Угол и центр показанного изображения: (яркость угла, яркость центра).
fn corner_and_center(bench: &ViewfinderBench) -> (f32, f32) {
    let image = bench
        .backend
        .read_viewfinder_image()
        .expect("readback")
        .expect("изображение видоискателя");
    (
        green_at(&image, 0, 0),
        green_at(&image, image.width / 2, image.height / 2),
    )
}

fn set_lens_shading(bench: &mut ViewfinderBench, control: LensShadingControl) {
    assert_eq!(
        bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetLensShading(control)),
        ViewfinderCommandOutcome::Applied
    );
    bench.show_next_frame();
}

#[test]
fn set_lens_shading_switches_the_shown_corners_between_corrected_half_and_the_uncorrected_reference() {
    let Some(mut bench) = ViewfinderBench::start_with_passport(&config(), neutral_gray(), 10, vignetting_passport())
    else {
        return;
    };
    // Эталон без коррекции: паспорт БЕЗ калибровки (эталон `isp-model` применил бы карту паспорта к своему углу).
    let reference = reference_color(&stream_passport(), neutral_gray())[1];

    // 1. Конфиг по умолчанию: коррекция полная, углы ярче центра.
    bench.show_next_frame();
    let (full_corner, full_center) = corner_and_center(&bench);
    assert!(
        full_corner > full_center + 8.0 * TOLERANCE,
        "с коррекцией угол ярче центра: {full_corner} против {full_center}"
    );

    // 2. Выключена: картинка равна эталону без коррекции, углы не отличаются от центра.
    set_lens_shading(&mut bench, LensShadingControl::Disabled);
    let (off_corner, off_center) = corner_and_center(&bench);
    assert!(
        (off_corner - reference).abs() <= TOLERANCE,
        "угол {off_corner}, эталон {reference}"
    );
    assert!(
        (off_center - reference).abs() <= TOLERANCE,
        "центр {off_center}, эталон {reference}"
    );
    assert!(
        off_corner < full_corner - 8.0 * TOLERANCE,
        "выключенная коррекция темнее полной в углу"
    );

    // 3. Половина силы: угол строго между выключенной и полной.
    let half = LensShadingControl::Enabled(CorrectionStrength::new(0.5).expect("сила"));
    set_lens_shading(&mut bench, half);
    let (half_corner, half_center) = corner_and_center(&bench);
    assert!(
        off_corner + 2.0 * TOLERANCE < half_corner && half_corner < full_corner - 2.0 * TOLERANCE,
        "половина между: {off_corner} < {half_corner} < {full_corner}"
    );
    // Центр почти не меняется (его усиление около единицы), угол — заметно.
    assert!(
        (half_center - off_center).abs() < 0.25 * (half_corner - off_corner),
        "центр {off_center} -> {half_center} меняется слабее угла {off_corner} -> {half_corner}"
    );

    // 4. Полная возвращает прежнюю картинку.
    set_lens_shading(&mut bench, LensShadingControl::Enabled(CorrectionStrength::FULL));
    let (again_corner, _) = corner_and_center(&bench);
    assert!(
        (again_corner - full_corner).abs() <= TOLERANCE,
        "{again_corner} против {full_corner}"
    );
    bench.finish();
}

#[test]
fn set_lens_shading_leaves_the_look_and_the_tone_base_untouched() {
    let Some(mut bench) = ViewfinderBench::start_with_passport(&config(), neutral_gray(), 6, vignetting_passport())
    else {
        return;
    };
    bench.show_next_frame();
    let before = bench.backend.diagnostics().viewfinder.expect("видоискатель");
    set_lens_shading(&mut bench, LensShadingControl::Disabled);
    let after = bench.backend.diagnostics().viewfinder.expect("видоискатель");
    assert_eq!(after.look, before.look, "вид не тронут");
    assert_eq!(after.tone_base, before.tone_base, "основа тона не тронута");
    bench.finish();
}
