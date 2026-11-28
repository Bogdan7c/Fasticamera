//! Компенсация EV при большом пересвете сквозь настоящий шейдер статистики (RADV, полная validation; 14q,
//! решения 344–345).
//!
//! Тест играет роль камеры и движка, как `vulkan_ae_scene`: движок ставит в запрос «предложение × 2^EV» и метку
//! этой компенсации, кадры получают запрос через `SENSOR_DELAY_FRAMES` (8) кадров, а результат кадра возвращает
//! метку ИМЕННО его запроса. В кадре всегда-белое окно на ≈ половину веса матрицы — полоса «частичный пересвет».
//!
//! Доказывается: EV −1 темнит кадр ровно на ступень и держит его (до 14q кадр уходил ступеньками в чёрное), а
//! возврат на EV 0 после отставших кадров с меткой −1 приводит туда же, где кадр стоял на EV 0.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod ae_rig;
mod awb_support;
mod support;
mod vulkan_support;
mod white_engine;

use ae_rig::{AeRig, RigSetup, RigStream, SCENE_SCALE, SceneLayout, TILE_COUNT, manual_lamp_white, rig_with};
use camera_contract::auto_exposure::MeasurementQuality;
use camera_contract::control::ExposureBias;
use isp_model::statistics::TileGrid;
use render_loop::config::AutoExposureConfig;
use scene_estimation::exposure::{MeteringArea, MeteringConfig, MeteringWeights, TilePlacement};

/// Столбцы плиток окна: в 100 раз светлее стены, за белым при любой разумной экспозиции.
const WINDOW_COLUMNS: std::ops::Range<usize> = 9..23;
/// Во сколько раз окно светлее стены.
const WINDOW_REFLECTANCE: f64 = 100.0;
/// Старт светлее равновесия: в полосе частичного пересвета экспозиция умеет только снижаться.
const BRIGHT_START_PRODUCT: f64 = 4.0;
/// Кадров на каждую ступень опыта: с запасом на задержку сенсора и сглаживание фото-профиля.
const FRAMES_PER_STEP: usize = 240;

fn window_scene() -> Vec<f64> {
    (0..TILE_COUNT)
        .map(|index| {
            if WINDOW_COLUMNS.contains(&(index % 32)) {
                WINDOW_REFLECTANCE
            } else {
                1.0
            }
        })
        .collect()
}

/// Доля веса матрицы у окна: какую долю пересвета увидит замер.
fn window_share_of_matrix() -> f64 {
    let weights = MeteringWeights::build(
        TileGrid { columns: 32, rows: 24 },
        TilePlacement::full_frame(4.0 / 3.0).expect("4:3"),
        MeteringArea::Matrix,
        &MeteringConfig::default(),
    )
    .expect("веса матрицы");
    let total: f64 = weights.weights().iter().map(|&weight| f64::from(weight)).sum();
    let window: f64 = weights
        .weights()
        .iter()
        .enumerate()
        .filter(|(index, _)| WINDOW_COLUMNS.contains(&(index % 32)))
        .map(|(_, &weight)| f64::from(weight))
        .sum();
    window / total
}

/// Стенд и `ступень`: кадры `FRAMES_PER_STEP` при компенсации `bias_ev`, итог — произведение последнего кадра и
/// самое тёмное произведение последних 60 кадров (ушёл ли кадр вниз за равновесие).
fn hold_at(rig: &mut AeRig, bias_ev: f32) -> (f64, f64) {
    rig.set_exposure_bias(ExposureBias::from_ev(bias_ev).expect("компенсация"));
    rig.run(FRAMES_PER_STEP);
    let tail = &rig.history[rig.history.len() - 60..];
    let darkest = tail.iter().map(|shot| shot.sensor_product).fold(f64::MAX, f64::min);
    (rig.sensor_product, darkest)
}

#[test]
fn minus_one_ev_with_a_big_always_white_window_darkens_the_frame_by_one_stop_and_holds_it() {
    let config = MeteringConfig::default();
    let share = window_share_of_matrix();
    assert!(
        (f64::from(config.clipped_fraction_limit)..f64::from(config.severe_clipped_fraction)).contains(&share),
        "окно {share:.2} веса — не полоса частичного пересвета"
    );
    let Some((mut rig, journal)) = rig_with(RigSetup {
        auto_exposure: Some(AutoExposureConfig::default()),
        white_balance: Some(manual_lamp_white()),
        scene: "checker_bb2800",
        start_product: BRIGHT_START_PRODUCT,
        scene_scale: SCENE_SCALE,
        allow_clipping: true,
        layout: SceneLayout::PerTile(window_scene()),
        stream: RigStream::Reference,
    }) else {
        return;
    };
    let (baseline, _) = hold_at(&mut rig, 0.0);
    let diagnostics = rig.viewfinder().auto_exposure.expect("AE включён");
    assert_eq!(
        diagnostics.quality,
        Some(MeasurementQuality::ClippedHighlights),
        "окно видно замеру как пересвет: {diagnostics:?}"
    );
    assert!(baseline < BRIGHT_START_PRODUCT * 0.9, "контур работал: {baseline}");

    let (darker, darkest) = hold_at(&mut rig, -1.0);
    assert!(
        (darker / baseline - 0.5).abs() < 0.03,
        "EV −1: ×{:.3} к EV 0 (до 14q — ступеньками в чёрное)",
        darker / baseline
    );
    assert!(
        darkest / baseline > 0.47,
        "кадр держится, а не сползает: ×{:.3}",
        darkest / baseline
    );

    // Кадры с меткой −1 ещё идут `SENSOR_DELAY_FRAMES` кадров после возврата на EV 0: замер обязан читать их как
    // «снято при −1», иначе правило «вверх нельзя» заперло бы кадр на ступень темнее.
    let (back, _) = hold_at(&mut rig, 0.0);
    assert!(
        (back / baseline - 1.0).abs() < 0.05,
        "возврат на EV 0: ×{:.3}",
        back / baseline
    );

    let counters = rig.viewfinder().auto_exposure.expect("AE включён").counters;
    assert_eq!(
        counters.skipped_no_exposure_stamp, 0,
        "каждый кадр вернул метку: {counters:?}"
    );
    assert!(
        rig.history
            .iter()
            .rev()
            .take(10)
            .any(|shot| shot.display_luminance.is_some()),
        "кадры сцены дошли до экрана"
    );
    rig.finish(&journal);
}
