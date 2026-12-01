//! Что кандидат 1 «проверка по модели шума» делает с картинкой (на GPU): шум неподвижной сцены, движущийся предмет,
//! смена экспозиции, край кадра при переносе. Сцены общие с кандидатом 2 (`support::scenes`, `clamp_behaviour.rs`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "падение — способ сообщить о провале теста"
)]

mod support;

use denoise_model::{NoiseCheckParams, TemporalVariant};
use denoise_vulkan::HistoryPrecision;
use support::scenes;

fn candidate() -> TemporalVariant {
    TemporalVariant::NoiseModelCheck(NoiseCheckParams::default())
}

/// Неподвижная сцена с шумом модели, 12 кадров, предел 16 (не достигается): остаточный шум ≈ σ/√12, среднее не
/// сдвинуто — и на средней яркости, и у чёрного, где значения плоскости отрицательные (инвариант 1).
#[test]
fn static_noise_falls_as_one_over_root_n_and_the_mean_stays_including_negative_shadows() {
    for precision in HistoryPrecision::ALL {
        let Some(measured) = scenes::static_noise(candidate(), precision) else {
            return;
        };
        for (region, residual) in [("тени", measured.shadows), ("середина", measured.middle)] {
            // Ожидание σ²/N: N = 12 кадров (порог 2σ почти не отбрасывает чистый шум). Ошибка оценки дисперсии
            // по ~4–8 тыс. отсчётов — 2–3 %, допуск ±15 % — на редкие отбрасывания и шум оценки.
            assert!(
                (0.85..1.15).contains(&residual.variance_times_frames),
                "{precision:?} {region}: σ²·N/σ₁² = {}",
                residual.variance_times_frames
            );
            assert!(
                residual.mean_shift.abs() < residual.mean_bound,
                "{precision:?} {region}: сдвиг среднего {residual:?}"
            );
        }
        // В тенях выход и вход отрицательны местами: слой ничего не зажимает в ноль.
        assert!(
            measured.negative_inputs > 1000 && measured.negative_outputs > 500,
            "{measured:?}"
        );
    }
}

/// Предмет едет по неподвижному фону: на открывшемся фоне нет следа предмета, карта накопления там — 1 кадр, а на
/// фоне вдали — все кадры.
#[test]
fn moving_object_leaves_no_trail_and_counts_drop_on_the_uncovered_background() {
    let Some(measured) = scenes::moving_object(candidate()) else {
        return;
    };
    // След предмета (0,8 против 0,3) был бы десятки σ; честный шум одного кадра — до ≈ 4,5σ на сотнях отсчётов.
    // Кандидат 1 решает по шуму ячейки, окрестность ему не мешает: следа нет и у самого края предмета.
    assert!(
        measured.trail_behind < 5.0 && measured.trail_at_edge < 5.0,
        "след за предметом: {measured:?}"
    );
    // Впереди предмета память фона отброшена: выход — сам предмет (без отставания и у края).
    assert!(
        measured.lag_inside < 5.0 && measured.lag_at_edge < 5.0,
        "отставание переднего края: {measured:?}"
    );
    assert_eq!(
        measured.uncovered_max_count, 1.0,
        "память предмета не отброшена: {measured:?}"
    );
    assert_eq!(measured.edge_max_count, 1.0, "{measured:?}");
    // Фон вдали от пути предмета копил все кадры.
    assert!(measured.far_min_count >= 7.0, "{measured:?}");
}

/// Экспозиция вдвое больше посреди серии: память не начата заново, накопление продолжается, призрака старой
/// яркости нет.
#[test]
fn exposure_change_keeps_accumulating_without_a_ghost_of_the_old_level() {
    let Some(measured) = scenes::exposure_change(candidate()) else {
        return;
    };
    assert!(measured.all_folded, "{measured:?}");
    // Почти везде все 10 кадров: если бы экспозицию приняли за движение, карта упала бы до 1–4.
    assert!(measured.full_fraction >= 0.97, "{measured:?}");
    // Среднее выхода — новая яркость (призрак старой тянул бы вниз на десятки процентов).
    assert!((measured.mean_ratio - 1.0).abs() < 0.005, "{measured:?}");
    assert_eq!(measured.restarts, 1, "только первый кадр");
}

/// Перенос на 1,5 пикселя за кадр: у правого края точка уходит за кадр памяти — там памяти нет (1 кадр), внутри —
/// накопление всех кадров. На всех четырёх раскладках.
#[test]
fn frame_edges_without_history_start_fresh_while_the_interior_accumulates() {
    for (pattern, _) in support::LAYOUTS {
        let Some((beyond, interior)) = scenes::edge_shift(candidate(), pattern) else {
            return;
        };
        // Отсчёт x = 63 (и 62) переносится в 64,5 / 63,5+: за последним узлом своего цвета — памяти нет.
        assert_eq!(beyond, 1.0, "{pattern:?}");
        // Внутри — все 4 кадра (редкое частичное отбрасывание чистого шума — доли кадра).
        assert!(interior >= 3.9, "{pattern:?}: {interior}");
    }
}
