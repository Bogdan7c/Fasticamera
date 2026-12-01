//! Что кандидат 2 «зажим к окрестности» делает с картинкой (на GPU), на тех же сценах, что кандидат 1
//! (`support::scenes`), и прямое сравнение кандидатов числами.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "падение — способ сообщить о провале теста"
)]

mod support;

use denoise_model::{ClampParams, HistorySampler, NoiseCheckParams, TemporalVariant};
use denoise_vulkan::HistoryPrecision;
use support::scenes;

fn candidate() -> TemporalVariant {
    TemporalVariant::NeighbourhoodClamp(ClampParams::default())
}

fn noise_check() -> TemporalVariant {
    TemporalVariant::NoiseModelCheck(NoiseCheckParams::default())
}

/// Неподвижная сцена, 12 кадров: шум падает не хуже √N, среднее не сдвинуто — и у чёрного с отрицательными значениями.
///
/// Замер на ПК (Radeon 780M): `σ²·N/σ₁²` = 0,897 в тенях и 0,939 на середине (у кандидата 1 — 0,942 и 0,994), то есть
/// шума остаётся даже МЕНЬШЕ, чем у честного среднего 12 кадров: зажатая к коробке память тянется к среднему девяти
/// соседей — к временному среднему примешивается пространственное (и мягкость, которую меряет `texture`). Накопление
/// при этом полное (12 кадров почти везде). Границы — замер с запасом ≈ 0,1.
#[test]
fn static_noise_falls_at_least_as_one_over_root_n_and_the_mean_stays_including_negative_shadows() {
    for precision in HistoryPrecision::ALL {
        let Some(measured) = scenes::static_noise(candidate(), precision) else {
            return;
        };
        for (region, residual) in [("тени", measured.shadows), ("середина", measured.middle)] {
            assert!(
                (0.8..1.05).contains(&residual.variance_times_frames),
                "{precision:?} {region}: σ²·N/σ₁² = {}",
                residual.variance_times_frames
            );
            assert!(
                residual.mean_shift.abs() < residual.mean_bound,
                "{precision:?} {region}: сдвиг среднего {residual:?}"
            );
        }
        assert!(
            measured.negative_inputs > 1000 && measured.negative_outputs > 500,
            "{measured:?}"
        );
        // Край кадра: у отсчётов в двух крайних пикселях соседей меньше (4–6 из 9), но пол по модели шума держит
        // коробку — они копят почти как внутренние (замер: наименьшее 10,9, среднее 11,99 из 12).
        assert!(measured.interior_mean_count > 11.9, "{measured:?}");
        assert!(
            measured.edge_min_count >= 10.0 && measured.edge_mean_count > 11.9,
            "край кадра: {measured:?}"
        );
    }
}

/// Откуда шум НИЖЕ √N у узкой коробки: зажим тянет память к среднему соседей (пространственное сглаживание). С
/// широкой коробкой (4σ) зажим почти не срабатывает, и слой — честное среднее кадров: `σ²·N/σ₁²` возвращается к 1.
#[test]
fn wide_box_turns_the_clamp_into_the_plain_running_mean() {
    let wide = TemporalVariant::NeighbourhoodClamp(ClampParams {
        box_width: denoise_model::BoxWidth::new(4.0).unwrap(),
        ..ClampParams::default()
    });
    let Some(measured) = scenes::static_noise(wide, HistoryPrecision::F32) else {
        return;
    };
    eprintln!("коробка 4σ: {measured:?}");
    for residual in [measured.shadows, measured.middle] {
        assert!((0.9..1.1).contains(&residual.variance_times_frames), "{residual:?}");
    }
}

/// Предмет едет по неподвижному фону. Дальше шага окрестности (2 пикселя) от краёв предмета следа нет: позади
/// предмета память предмета вылетает из коробки фона и забыта (карта на открывшемся фоне — 1 кадр), впереди память
/// фона вылетает из коробки предмета (выход — сам предмет).
///
/// Слабость семейства, записанная, а не спрятанная (числа — в выводе теста и отчёте): в полосе 2 пикселя у краёв
/// предмета окрестность своего цвета задевает и предмет, и фон, коробка широка, и чужая память проходит целиком —
/// замер на ПК: след 21σ при 8 кадрах в карте позади, отставание 16σ на переднем крае (у кандидата 1 — 2,9σ и 3,0σ,
/// на уровне шума). Живёт след один кадр: на следующем полоса уже вне окрестности предмета и отбрасывается — это и
/// проверяет `trail_behind` по всему пройденному пути.
#[test]
fn moving_object_leaves_no_trail_behind_the_neighbourhood_reach_and_counts_drop() {
    let Some(measured) = scenes::moving_object(candidate()) else {
        return;
    };
    eprintln!("кандидат 2, движущийся предмет: {measured:?}");
    assert!(measured.trail_behind < 5.0, "след за предметом: {measured:?}");
    assert_eq!(
        measured.uncovered_max_count, 1.0,
        "память предмета не отброшена: {measured:?}"
    );
    assert!(measured.lag_inside < 5.0, "отставание на переднем крае: {measured:?}");
    assert!(measured.far_min_count >= 7.0, "{measured:?}");
}

/// Экспозиция вдвое больше посреди серии: память не начата заново, накопление продолжается, призрака нет.
#[test]
fn exposure_change_keeps_accumulating_without_a_ghost_of_the_old_level() {
    let Some(measured) = scenes::exposure_change(candidate()) else {
        return;
    };
    assert!(measured.all_folded, "{measured:?}");
    assert!(measured.full_fraction >= 0.97, "{measured:?}");
    assert!((measured.mean_ratio - 1.0).abs() < 0.005, "{measured:?}");
    assert_eq!(measured.restarts, 1, "только первый кадр");
}

/// Перенос на 1,5 пикселя за кадр: за краем памяти — 1 кадр, внутри — накопление. На всех раскладках. Замер: внутри
/// наименьшее 3,15 из 4 (редкий частичный сброс у отдельного отсчёта; у кандидата 1 — 4,0).
#[test]
fn frame_edges_without_history_start_fresh_while_the_interior_accumulates() {
    for (pattern, _) in support::LAYOUTS {
        let Some((beyond, interior)) = scenes::edge_shift(candidate(), pattern) else {
            return;
        };
        assert_eq!(beyond, 1.0, "{pattern:?}");
        assert!(interior >= 3.0, "{pattern:?}: {interior}");
    }
}

/// Дробный перенос по цветному краю с фактурой, 12 кадров: цвета не смешиваются, фактура не мылится сильнее
/// границы. Замер: ближайший 0,78, билинейная 0,65, Catmull–Rom 0,92 (у кандидата 1 — 0,78, 0,67, 0,94).
#[test]
fn fractional_shift_keeps_colours_apart_and_bounds_texture_blur_per_sampler() {
    for (sampler, least_retained) in [
        (HistorySampler::Nearest, 0.7),
        (HistorySampler::Bilinear, 0.58),
        (HistorySampler::CatmullRom, 0.85),
    ] {
        let Some(measured) = scenes::texture(candidate(), sampler) else {
            return;
        };
        assert!(measured.red_bias < 2e-3, "{sampler:?}: цвета смешались: {measured:?}");
        assert!(
            (least_retained..1.05).contains(&measured.texture_retained),
            "{sampler:?}: фактура {measured:?} (граница {least_retained})"
        );
        assert!(measured.green_frames > 3.0, "{sampler:?}: {measured:?}");
    }
}

/// Прямое сравнение кандидатов на одних и тех же последовательностях (числа — для отчёта и стенда). Запуск:
/// `cargo test -p denoise-vulkan --test clamp_behaviour -- --ignored --nocapture`.
#[test]
#[ignore = "печать чисел для отчёта"]
fn candidates_compared_on_the_same_sequences() {
    for variant in [noise_check(), candidate()] {
        for precision in HistoryPrecision::ALL {
            eprintln!(
                "{variant:?} {precision:?} {:#?}",
                scenes::static_noise(variant, precision)
            );
        }
        eprintln!("{:#?}", scenes::moving_object(variant));
        eprintln!("{:#?}", scenes::exposure_change(variant));
        for (pattern, _) in support::LAYOUTS {
            eprintln!("{pattern:?} {:?}", scenes::edge_shift(variant, pattern));
        }
        for sampler in [
            HistorySampler::Nearest,
            HistorySampler::Bilinear,
            HistorySampler::CatmullRom,
        ] {
            eprintln!("{sampler:?} {:?}", scenes::texture(variant, sampler));
        }
    }
}
