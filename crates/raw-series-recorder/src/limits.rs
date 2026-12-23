//! Арифметика объёма сцены: предел по свободному месту, минимальная длина и полезный остаток.
//!
//! Чистые функции без ввода-вывода: их проверяют числами, а `prepare` и снимок состояния только подставляют
//! данные. «Скорость потока» — номинальная: размер записи кадра × частота потока из паспорта камеры (для
//! экрана хватает, точнее не нужно).

use std::time::Duration;

const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// Сколько байт в секунду пишет один поток сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreamRate {
    /// Размер записи одного кадра (шаг записи, с добивкой до блока).
    pub(crate) record_bytes_per_frame: u64,
    pub(crate) frames_per_second: u32,
}

impl StreamRate {
    pub(crate) fn bytes_per_second(self) -> u64 {
        self.record_bytes_per_frame
            .saturating_mul(u64::from(self.frames_per_second))
    }
}

/// Суммарная скорость всех потоков сцены, байт/с.
pub(crate) fn total_bytes_per_second(streams: &[StreamRate]) -> u64 {
    streams
        .iter()
        .map(|stream| stream.bytes_per_second())
        .fold(0, u64::saturating_add)
}

/// Предел объёма сцены: что разрешил конфиг, но не больше, чем свободно за вычетом запаса.
pub(crate) fn scene_limit(config_limit_bytes: u64, free_bytes: u64, reserve_bytes: u64) -> u64 {
    config_limit_bytes.min(free_bytes.saturating_sub(reserve_bytes))
}

/// Свободное место, остающееся после всей сцены и запаса, — единственное, что могут занять кадры-эталоны.
pub(crate) fn spare_after_scene(free_bytes: u64, reserve_bytes: u64, scene_limit_bytes: u64) -> u64 {
    free_bytes
        .saturating_sub(reserve_bytes)
        .saturating_sub(scene_limit_bytes)
}

/// Сколько байт нужно, чтобы сцена вместила разгон и минимальную полезную часть.
pub(crate) fn minimum_scene_bytes(bytes_per_second: u64, warm_up: Duration, min_useful: Duration) -> u64 {
    let total_nanos = (warm_up + min_useful).as_nanos();
    let bytes = (u128::from(bytes_per_second) * total_nanos).div_ceil(NANOS_PER_SECOND);
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

/// Где сцена по разгону: от этого зависит, как считается полезный остаток.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WarmUpProgress {
    /// Разгон идёт (или ещё не начался): остаток — вся полезная ёмкость, то есть ёмкость минус разгон.
    InProgress,
    /// Разгон кончился: остаток — то, что ещё поместится.
    Done,
}

/// Полезный остаток сцены (FR85): сколько ещё можно снимать нужного по объёму и скорости потоков.
/// `None` — скорость неизвестна. Разгон входит в предел объёма, поэтому в разгоне остаток постоянен и равен
/// полной полезной ёмкости (ёмкость минус разгон), а после разгона убывает с записью.
pub(crate) fn useful_remaining(
    limit_bytes: u64,
    used_bytes: u64,
    bytes_per_second: u64,
    warm_up: Duration,
    progress: WarmUpProgress,
) -> Option<Duration> {
    if bytes_per_second == 0 {
        return None;
    }
    let free_for_useful = match progress {
        WarmUpProgress::InProgress => {
            let warm_up_bytes = (u128::from(bytes_per_second) * warm_up.as_nanos()).div_ceil(NANOS_PER_SECOND);
            u128::from(limit_bytes).saturating_sub(warm_up_bytes)
        }
        WarmUpProgress::Done => u128::from(limit_bytes.saturating_sub(used_bytes)),
    };
    let nanos = free_for_useful * NANOS_PER_SECOND / u128::from(bytes_per_second);
    Some(Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn only_space_left_after_the_whole_scene_and_reserve_is_spare() {
        // Места много: сцена берёт свой предел, остальное сверх запаса свободно.
        assert_eq!(spare_after_scene(100_000, 1_000, 18_000), 81_000);
        // Тесно: сцене отдано всё сверх запаса — эталонам ничего.
        assert_eq!(spare_after_scene(10_000, 1_000, 9_000), 0);
        assert_eq!(spare_after_scene(500, 1_000, 0), 0);
    }

    #[test]
    fn scene_limit_is_the_smaller_of_config_and_free_space_minus_reserve() {
        assert_eq!(
            scene_limit(18_000, 100_000, 1_000),
            18_000,
            "места много — предел конфига"
        );
        assert_eq!(
            scene_limit(18_000, 10_000, 1_000),
            9_000,
            "места мало — свободное за вычетом запаса"
        );
        assert_eq!(
            scene_limit(18_000, 500, 1_000),
            0,
            "свободного меньше запаса — предела нет"
        );
    }

    #[test]
    fn rates_of_two_streams_add_up() {
        let main = StreamRate {
            record_bytes_per_frame: 100,
            frames_per_second: 60,
        };
        let secondary = StreamRate {
            record_bytes_per_frame: 50,
            frames_per_second: 30,
        };
        assert_eq!(total_bytes_per_second(&[main, secondary]), 6_000 + 1_500);
        assert_eq!(total_bytes_per_second(&[]), 0);
    }

    #[test]
    fn minimum_scene_covers_warm_up_and_the_shortest_useful_part() {
        // 1000 Б/с × (3 с + 5 с) = 8000 Б.
        assert_eq!(minimum_scene_bytes(1_000, 3 * SECOND, 5 * SECOND), 8_000);
        assert_eq!(minimum_scene_bytes(0, 3 * SECOND, 5 * SECOND), 0);
    }

    #[test]
    fn useful_remaining_during_warm_up_is_the_whole_capacity_minus_warm_up() {
        // Предел 19 000 Б при 1000 Б/с — 19 с; разгон 3 с; полезно 16 с, сколько бы ни было записано.
        let at_start = useful_remaining(19_000, 0, 1_000, 3 * SECOND, WarmUpProgress::InProgress);
        let mid_warm_up = useful_remaining(19_000, 2_000, 1_000, 3 * SECOND, WarmUpProgress::InProgress);
        assert_eq!(at_start, Some(16 * SECOND));
        assert_eq!(mid_warm_up, Some(16 * SECOND));
    }

    #[test]
    fn useful_remaining_after_warm_up_shrinks_with_written_bytes() {
        let after_warm_up = useful_remaining(19_000, 3_000, 1_000, 3 * SECOND, WarmUpProgress::Done);
        let later = useful_remaining(19_000, 10_000, 1_000, 3 * SECOND, WarmUpProgress::Done);
        let full = useful_remaining(19_000, 19_000, 1_000, 3 * SECOND, WarmUpProgress::Done);
        assert_eq!(after_warm_up, Some(16 * SECOND), "на границе разгона остаток тот же");
        assert_eq!(later, Some(9 * SECOND));
        assert_eq!(full, Some(Duration::ZERO));
    }

    #[test]
    fn useful_remaining_is_unknown_without_a_rate_and_never_negative() {
        assert_eq!(useful_remaining(1_000, 0, 0, SECOND, WarmUpProgress::Done), None);
        // Разгон длиннее всей ёмкости: полезного нет, а не отрицательное.
        assert_eq!(
            useful_remaining(1_000, 0, 1_000, 5 * SECOND, WarmUpProgress::InProgress),
            Some(Duration::ZERO)
        );
    }
}
