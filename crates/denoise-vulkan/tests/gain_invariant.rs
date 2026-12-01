//! Инвариант «усиление отсчёта g ≥ 1» (план `denoise`, сессия 05, пакет J; см. «Усиление отсчёта» в
//! `src/denoiser.rs`): шейдеры слоя делят на `g = s · wb` без проверки, и отказа «нулевое усиление» у слоя нет, потому
//! что такой кадр нельзя построить. Тест держит это обещание на типах-источниках усилений: если тип начнёт пускать
//! ноль, тест упадёт раньше, чем слой молча запишет inf/NaN в память. GPU не нужен.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

use isp_model::cfa::RgbChannel;
use isp_model::color::dng::CameraNeutral;
use isp_model::lens_shading::LensShadingGainMap;
use isp_model::white_balance::WhiteBalanceGains;

/// Сетка 2×2 из одинаковых точек `gain` во всех четырёх каналах.
fn uniform_map(gain: f32) -> Result<LensShadingGainMap, impl std::fmt::Debug> {
    LensShadingGainMap::new(2, 2, vec![[gain; 4]; 4])
}

#[test]
fn a_lens_shading_map_with_a_zero_or_non_finite_gain_cannot_be_built() {
    for broken in [0.0, -1.0, 0.5, f32::NAN, f32::INFINITY] {
        assert!(uniform_map(broken).is_err(), "карта с усилением {broken} построилась");
    }
    // Граница: усиление 1 — «коррекции нет», допустимо.
    let unity = uniform_map(1.0).unwrap();
    assert!(unity.points().iter().flatten().all(|gain| *gain >= 1.0));
}

#[test]
fn white_balance_gains_are_at_least_one_and_a_zero_neutral_cannot_be_built() {
    for broken in [[0.0, 1.0, 1.0], [1.0, -0.5, 1.0], [1.0, 1.0, f64::NAN]] {
        assert!(CameraNeutral::new(broken).is_err(), "нейтраль {broken:?} построилась");
    }
    let gains = WhiteBalanceGains::from_camera_neutral(CameraNeutral::new([0.45, 1.0, 0.62]).unwrap());
    for channel in [RgbChannel::Red, RgbChannel::Green, RgbChannel::Blue] {
        let gain = gains.gain(channel);
        assert!(gain.is_finite() && gain >= 1.0, "{channel:?}: {gain}");
    }
}
