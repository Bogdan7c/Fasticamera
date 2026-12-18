//! Номинальная ёмкость сцены ДО старта: то, что приложение показывает на кнопке («RAW · N s»), пока кадров ещё нет.
//!
//! Одна реализация на двоих: те же `scene_limit`, `useful_remaining` и размер записи кадра (с добивкой до блока),
//! по которым `prepare` проверяет место и считает остаток. Приложение не копирует формулу: расхождение показа с
//! настоящим пределом означало бы обещание длины, которую рекордер не даст.

use std::time::Duration;

use raw_series::BufferLayout;
use raw_series::layout::{frame_bytes, resolve_regions};

use crate::config::SceneRecorderConfig;
use crate::limits::{StreamRate, WarmUpProgress, scene_limit, total_bytes_per_second, useful_remaining};
use crate::stream_change::whole_buffer_regions;

/// Размер записи одного кадра целиком (шаг записи с добивкой до блока) — столько кадр занимает в файле сцены.
pub fn record_bytes_per_frame(layout: &BufferLayout) -> Result<u64, String> {
    let regions = resolve_regions(layout, &whole_buffer_regions()).map_err(|error| error.to_string())?;
    Ok(frame_bytes(&regions))
}

/// Поток сцены для оценки ёмкости.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NominalStream {
    /// Размер записи одного кадра (см. [`record_bytes_per_frame`]).
    pub record_bytes_per_frame: u64,
    /// Номинальная частота кадров потока.
    pub frames_per_second: u32,
}

/// Полезная ёмкость сцены (после разгона) при `free_bytes` свободного места. `None` — скорость потоков неизвестна
/// (нет потоков или нулевая частота): честнее не называть длину, чем выдумать.
pub fn nominal_useful_capacity(
    config: &SceneRecorderConfig,
    free_bytes: u64,
    streams: &[NominalStream],
) -> Option<Duration> {
    let rates: Vec<StreamRate> = streams
        .iter()
        .map(|stream| StreamRate {
            record_bytes_per_frame: stream.record_bytes_per_frame,
            frames_per_second: stream.frames_per_second,
        })
        .collect();
    let limit_bytes = scene_limit(config.scene_limit_bytes, free_bytes, config.free_space_reserve_bytes);
    useful_remaining(
        limit_bytes,
        0,
        total_bytes_per_second(&rates),
        config.warm_up(),
        WarmUpProgress::InProgress,
    )
}

#[cfg(test)]
mod tests {
    use camera_contract::raw_format::RawFormat;

    use super::*;

    fn layout_4k_raw10() -> BufferLayout {
        BufferLayout {
            format: RawFormat::Raw10,
            width: 4096,
            height: 3072,
            row_stride_bytes: 5120,
            buffer_bytes: 5120 * 3072,
        }
    }

    #[test]
    fn record_size_of_a_whole_raw10_buffer_is_the_buffer_padded_to_a_block() {
        let bytes = record_bytes_per_frame(&layout_4k_raw10()).expect("раскладка читается");
        assert!(bytes >= 5120 * 3072, "кадр не меньше буфера: {bytes}");
        assert!(bytes < 5120 * 3072 + 8192, "добивка меньше блока записи: {bytes}");
    }

    #[test]
    fn capacity_is_the_limit_over_the_rate_minus_warm_up_and_follows_free_space() {
        let config = SceneRecorderConfig::default();
        let stream = NominalStream {
            record_bytes_per_frame: 1_000_000,
            frames_per_second: 10,
        };
        // 10 МБ/с, места с запасом на 50 МБ → 5 с, минус разгон.
        let free = config.free_space_reserve_bytes + 50_000_000;
        let warm_up = config.warm_up();
        assert_eq!(
            nominal_useful_capacity(&config, free, &[stream]),
            Some(Duration::from_secs(5).saturating_sub(warm_up))
        );
        // Места нет совсем — ёмкость нулевая, а не отсутствует: скорость известна.
        assert_eq!(nominal_useful_capacity(&config, 0, &[stream]), Some(Duration::ZERO));
    }

    #[test]
    fn capacity_is_unknown_without_streams_or_rate() {
        let config = SceneRecorderConfig::default();
        assert_eq!(nominal_useful_capacity(&config, u64::MAX, &[]), None);
        let silent = NominalStream {
            record_bytes_per_frame: 1_000,
            frames_per_second: 0,
        };
        assert_eq!(nominal_useful_capacity(&config, u64::MAX, &[silent]), None);
    }
}
