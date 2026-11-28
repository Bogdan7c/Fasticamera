//! Коррекция виньетирования СНИМКА берётся из плана (решение 173, сессия 16), а не из конфига процесса: на настоящем
//! бэкенде (RADV, headless, полная validation) один и тот же показанный кадр с калибровкой виньетирования снимается
//! тремя планами — «выключено», «половина силы», «полная». Углы картинки при «выключено» совпадают с эталоном без
//! коррекции (`isp-model`, ≤ 1 LSB), при «половине» лежат между, при «полной» ярче; факты кадра (для DNG) несут то же
//! решение, что применено к картинке.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod continuity_rig;
mod still_rig;
mod support;
mod vulkan_support;

use std::sync::Arc;

use camera_contract::fixtures::camera_id;
use camera_contract::lens_shading::{
    LensShadingCalibration, LensShadingCalibrationState, LensShadingGainGrid, ValidAreaOnSensor,
};
use continuity_rig::{MAIN, SIZE_A, finish, passport};
use render_loop::config::StillDevelopConfig;
use still_contract::develop::DevelopEvent;
use still_contract::lens_shading::{
    AppliedLensShading, LensShadingNotAppliedReason, PlannedLensShading, PlannedShadingStrength,
};
use still_contract::shot::Rgba8Image;
use still_rig::{JPEG, StillBench, offer_readback, plan, press_during, setup_with_passport};

/// Паспорт с калибровкой: сетка 3×3, углы усилены вдвое, центр — единица.
fn vignetting_passport() -> camera_contract::frame_passport::StreamPassport {
    let mut stream = passport(MAIN, SIZE_A);
    let mut points = vec![[2.0_f32; 4]; 9];
    points[4] = [1.0; 4];
    stream.sensor_area = ValidAreaOnSensor::whole_active_array(SIZE_A);
    stream.lens_shading = LensShadingCalibrationState::Calibrated(Arc::new(LensShadingCalibration {
        camera: camera_id(MAIN),
        active_array: SIZE_A,
        grid: LensShadingGainGrid::new(3, 3, points).expect("сетка"),
    }));
    stream
}

/// Три снимка ОДНОГО нажатия с разными решениями о коррекции; кадр у всех один.
fn develop_three(bench: &mut StillBench, plans: [PlannedLensShading; 3]) -> Vec<(AppliedLensShading, Rgba8Image)> {
    let sinks: Vec<_> = plans
        .iter()
        .enumerate()
        .map(|(index, lens_shading)| {
            let mut still_plan = plan(index as u64 + 1, press_during(3), JPEG);
            still_plan.lens_shading = *lens_shading;
            bench.begin(still_plan)
        })
        .collect();
    assert!(
        bench.frames_until(40, || sinks.iter().all(|sink| sink.has_secured())),
        "Secured не пришёл"
    );
    for id in 1..=3 {
        offer_readback(bench, id);
    }
    assert!(
        bench.frames_until(80, || sinks.iter().all(|sink| sink.finals() == 1)),
        "итог не пришёл"
    );
    sinks
        .iter()
        .map(|sink| {
            let events = sink.events();
            let applied = match events.first() {
                Some(DevelopEvent::Secured { facts, .. }) => facts.lens_shading.clone(),
                other => panic!("первым событием должен быть Secured: {other:?}"),
            };
            let image = match events.last() {
                Some(DevelopEvent::PrimaryReadback { image, .. }) => image.clone(),
                other => panic!("итог должен быть PrimaryReadback: {other:?}"),
            };
            (applied, image)
        })
        .collect()
}

/// Зелёный канал пикселя картинки (x, y).
fn green(image: &Rgba8Image, x: u32, y: u32) -> u8 {
    let index = (y * image.size().width + x) as usize * 4 + 1;
    image.rgba_bytes()[index]
}

#[test]
fn each_still_applies_the_vignetting_decision_of_its_own_plan_and_the_facts_describe_it() {
    let Some(mut bench) = setup_with_passport(StillDevelopConfig::default(), 12, vignetting_passport()) else {
        return;
    };
    bench.frames(10);
    bench.inject_timings();
    let (_, frame_index) = still_rig::shown_frame(&mut bench, 3);
    let half = PlannedLensShading::Enabled(PlannedShadingStrength::new(0.5).expect("сила"));
    let shots = develop_three(
        &mut bench,
        [PlannedLensShading::Disabled, half, PlannedLensShading::default()],
    );
    let [(off_facts, off), (half_facts, half_image), (full_facts, full)] = &shots[..] else {
        panic!("три снимка");
    };

    // Факты: решение плана описано так, как оно применено (DNG берёт его отсюда).
    assert!(matches!(
        off_facts,
        AppliedLensShading::NotApplied(LensShadingNotAppliedReason::DisabledByControl)
    ));
    assert!(half_facts.grid().is_some() && full_facts.grid().is_some());

    // Выключено: вся картинка (в том числе углы) равна эталону БЕЗ коррекции (паспорт без калибровки).
    let (params, _) = still_rig::expected_params(&passport(MAIN, SIZE_A));
    let reference = still_rig::reference_rgba(&params, still_rig::cell(frame_index), SIZE_A);
    let worst = off
        .rgba_bytes()
        .iter()
        .zip(&reference)
        .map(|(got, want)| got.abs_diff(*want))
        .max()
        .expect("пиксели");
    assert!(worst <= 1, "снимок без коррекции отличается от эталона на {worst} LSB");

    // Углы: выключено < половина < полная; центр почти не зависит от решения.
    let (width, height) = (SIZE_A.width, SIZE_A.height);
    let corner = |image: &Rgba8Image| green(image, 0, 0);
    let centre = |image: &Rgba8Image| green(image, width / 2, height / 2);
    assert!(
        corner(off) + 2 < corner(half_image) && corner(half_image) + 2 < corner(full),
        "углы: {} < {} < {}",
        corner(off),
        corner(half_image),
        corner(full)
    );
    assert!(
        centre(full).abs_diff(centre(off)) * 4 < corner(full) - corner(off),
        "центр {} -> {} меняется слабее угла",
        centre(off),
        centre(full)
    );
    finish(&mut bench.rig, &[bench.epoch]);
}
