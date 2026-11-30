//! Тесты правила дыры в метках сенсора.

use super::*;

/// Шаг 30 к/с в наносекундах (как его даёт медиана целых меток: округлён вниз).
const STEP_30_FPS: u64 = 33_333_333;
/// Чётный шаг 25 к/с: на нём «ровно полтора шага» — целое число наносекунд.
const STEP_25_FPS: u64 = 40_000_000;

#[test]
fn threshold_is_one_and_a_half_steps_without_truncation_error() {
    // 1,5 × 40 000 000 = 60 000 000 ровно; 1,5 × 33 333 333 = 49 999 999,5 → наибольший «не дыра» —
    // 49 999 999 (и раньше было так, но теперь это следствие точного сравнения, а не усечения).
    assert_eq!(gap_threshold_nanos(STEP_25_FPS), 60_000_000);
    assert_eq!(gap_threshold_nanos(STEP_30_FPS), 49_999_999);
    assert_eq!(gap_threshold_nanos(0), 0);
    assert_eq!(gap_threshold_nanos(u64::MAX), u64::MAX, "переполнения нет");
}

#[test]
fn exactly_one_and_a_half_steps_is_not_a_gap_and_one_nanosecond_more_is() {
    assert_eq!(
        frames_missing_in_interval(60_000_000, STEP_25_FPS),
        0,
        "ровно 1,5× — не дыра"
    );
    assert_eq!(
        frames_missing_in_interval(60_000_001, STEP_25_FPS),
        1,
        "строго больше 1,5× — дыра"
    );
}

#[test]
fn the_threshold_reported_offline_agrees_with_the_judging_rule() {
    // Порог отчёта — ровно граница правила: на нём 0, на следующей наносекунде — дыра.
    for reference in [STEP_30_FPS, STEP_30_FPS + 1, STEP_25_FPS, 16_666_667, 3] {
        let threshold = gap_threshold_nanos(reference);
        assert_eq!(frames_missing_in_interval(threshold, reference), 0, "опора {reference}");
        assert_eq!(
            frames_missing_in_interval(threshold + 1, reference),
            1,
            "опора {reference}"
        );
    }
}

#[test]
fn a_30_to_20_fps_step_depends_on_how_the_reference_was_rounded() {
    // Шаг 20 к/с ровно в 1,5 настоящего шага 30 к/с (33 333 333,3 нс). Опора из целых меток — либо
    // 33 333 333, либо 33 333 334: против первой 50 000 000 на 1 нс длиннее полутора шагов (дыра в один
    // кадр), против второй — нет. Это граница правила без допуска (см. док модуля), а не случайность.
    assert_eq!(frames_missing_in_interval(50_000_000, STEP_30_FPS), 1);
    assert_eq!(frames_missing_in_interval(50_000_000, STEP_30_FPS + 1), 0);
}

#[test]
fn interval_within_threshold_is_not_a_gap() {
    // Обычный шаг и дрожание — не дыра.
    assert_eq!(frames_missing_in_interval(STEP_30_FPS, STEP_30_FPS), 0);
    assert_eq!(frames_missing_in_interval(STEP_30_FPS + 5_000_000, STEP_30_FPS), 0);
}

#[test]
fn gap_counts_the_frames_that_fit_into_it() {
    assert_eq!(frames_missing_in_interval(2 * STEP_30_FPS, STEP_30_FPS), 1);
    assert_eq!(frames_missing_in_interval(4 * STEP_30_FPS, STEP_30_FPS), 3);
    // 3,4 шага — ближайшее целое 3: потеряно 2 кадра; 2,5 шага — половина вверх, 3 шага: 2 кадра.
    assert_eq!(frames_missing_in_interval(STEP_30_FPS * 34 / 10, STEP_30_FPS), 2);
    assert_eq!(frames_missing_in_interval(100_000_000, STEP_25_FPS), 2);
    // Огромный интервал не переполняется.
    assert_eq!(frames_missing_in_interval(u64::MAX, 1), u64::MAX - 1);
}

#[test]
fn zero_reference_judges_nothing() {
    assert_eq!(frames_missing_in_interval(1_000_000_000, 0), 0);
}

#[test]
fn the_rule_stays_exact_where_floating_point_would_round() {
    // Опора 2^53 + 1 нс в `f64` не представима (округлится до 2^53): прежний расчёт через `f64` давал
    // порог 3·2^52, точный — 3·2^52 + 1. Таких опор на телефоне нет, тест держит точность правила.
    let reference = (1_u64 << 53) + 1;
    let exact_threshold = 3 * (1_u64 << 52) + 1;
    assert_eq!(gap_threshold_nanos(reference), exact_threshold);
    assert_eq!(frames_missing_in_interval(exact_threshold, reference), 0);
}
