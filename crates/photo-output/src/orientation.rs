//! Значения тега `Orientation` (TIFF 6.0 / Exif, тег 274) для поворота и зеркала снимка.
//!
//! Тег описывает, как показать СОХРАНЁННЫЕ пиксели, чтобы получить «как держали телефон» (TIFF 6.0, раздел 8,
//! «Orientation»; Exif 2.32 / CIPA DC-008, таблица значений Orientation). Значения 1–4 — без обмена осей,
//! 5–8 — с обменом осей (повороты на 90°):
//!
//! | значение | преобразование сохранённой картинки для показа |
//! |----------|-----------------------------------------------|
//! | 1 | как есть |
//! | 2 | отражение влево-вправо |
//! | 3 | поворот на 180° |
//! | 4 | отражение вверх-вниз |
//! | 5 | транспонирование (отражение по главной диагонали) |
//! | 6 | поворот на 90° по часовой |
//! | 7 | анти-транспонирование (по побочной диагонали) |
//! | 8 | поворот на 270° по часовой |
//!
//! Зеркало «как видоискатель» — это поворот `R`, затем отражение влево-вправо на экране (см. `still_contract::mirror`).
//! Составление: `R=0°` + отражение = 2; `R=90°` + отражение = 5 (транспонирование); `R=180°` + отражение = 4;
//! `R=270°` + отражение = 7. Тест `dng_orientation_with_mirror_equals_rotation_then_horizontal_flip` проверяет это
//! составлением настоящих преобразований, а не таблицей.

use still_contract::mirror::MirrorState;
use still_contract::shot::StillRotation;

/// Значение тега для файла, в котором зеркало УЖЕ в пикселях (HEIF, JPEG): только поворот.
/// 1 — без поворота, 6 — 90°, 3 — 180°, 8 — 270°.
pub(crate) fn orientation_value(rotation: StillRotation) -> u16 {
    match rotation {
        StillRotation::None => 1,
        StillRotation::Clockwise90 => 6,
        StillRotation::Clockwise180 => 3,
        StillRotation::Clockwise270 => 8,
    }
}

/// Значение тега для DNG: поворот и, если снимок зеркален, зеркало (пиксели мозаики не переворачиваются).
pub(crate) fn dng_orientation_value(rotation: StillRotation, mirror: MirrorState) -> u16 {
    match mirror {
        MirrorState::NotMirrored => orientation_value(rotation),
        MirrorState::MirroredLikePreview => match rotation {
            StillRotation::None => 2,
            StillRotation::Clockwise90 => 5,
            StillRotation::Clockwise180 => 4,
            StillRotation::Clockwise270 => 7,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Картинка как строки (ширина 2, высота 3): асимметрична по обеим осям.
    type Grid = Vec<Vec<u8>>;

    fn sample() -> Grid {
        vec![vec![1, 2], vec![3, 4], vec![5, 6]]
    }

    fn rotate_clockwise(grid: &Grid) -> Grid {
        let (rows, columns) = (grid.len(), grid[0].len());
        (0..columns)
            .map(|new_row| {
                (0..rows)
                    .map(|new_column| grid[rows - 1 - new_column][new_row])
                    .collect()
            })
            .collect()
    }

    fn flip_horizontally(grid: &Grid) -> Grid {
        grid.iter().map(|row| row.iter().rev().copied().collect()).collect()
    }

    fn flip_vertically(grid: &Grid) -> Grid {
        grid.iter().rev().cloned().collect()
    }

    fn transpose(grid: &Grid) -> Grid {
        (0..grid[0].len())
            .map(|column| grid.iter().map(|row| row[column]).collect())
            .collect()
    }

    /// Отражение по побочной диагонали: `результат[r][c] = исходная[строк − 1 − c][столбцов − 1 − r]`.
    fn anti_transpose(grid: &Grid) -> Grid {
        let (rows, columns) = (grid.len(), grid[0].len());
        (0..columns)
            .map(|row| {
                (0..rows)
                    .map(|column| grid[rows - 1 - column][columns - 1 - row])
                    .collect()
            })
            .collect()
    }

    /// Преобразование по определению значения тега (таблица в доке модуля).
    fn apply_orientation(value: u16, grid: &Grid) -> Grid {
        match value {
            1 => grid.clone(),
            2 => flip_horizontally(grid),
            3 => rotate_clockwise(&rotate_clockwise(grid)),
            4 => flip_vertically(grid),
            5 => transpose(grid),
            6 => rotate_clockwise(grid),
            7 => anti_transpose(grid),
            8 => rotate_clockwise(&rotate_clockwise(&rotate_clockwise(grid))),
            other => panic!("нет такого значения Orientation: {other}"),
        }
    }

    const ROTATIONS: [StillRotation; 4] = [
        StillRotation::None,
        StillRotation::Clockwise90,
        StillRotation::Clockwise180,
        StillRotation::Clockwise270,
    ];

    #[test]
    fn dng_orientation_with_mirror_equals_rotation_then_horizontal_flip() {
        for rotation in ROTATIONS {
            let mut rotated = sample();
            for _ in 0..rotation.degrees() / 90 {
                rotated = rotate_clockwise(&rotated);
            }
            // Без зеркала значение тега даёт чистый поворот (проверка самой модели таблицы).
            let plain = dng_orientation_value(rotation, MirrorState::NotMirrored);
            assert_eq!(
                apply_orientation(plain, &sample()),
                rotated,
                "без зеркала, поворот {rotation:?}"
            );
            let expected = flip_horizontally(&rotated);
            let value = dng_orientation_value(rotation, MirrorState::MirroredLikePreview);
            assert_eq!(apply_orientation(value, &sample()), expected, "поворот {rotation:?}");
        }
    }

    #[test]
    fn dng_orientation_table_for_all_four_rotations() {
        let mirrored: Vec<u16> = ROTATIONS
            .iter()
            .map(|rotation| dng_orientation_value(*rotation, MirrorState::MirroredLikePreview))
            .collect();
        assert_eq!(mirrored, [2, 5, 4, 7]);
        let plain: Vec<u16> = ROTATIONS
            .iter()
            .map(|rotation| dng_orientation_value(*rotation, MirrorState::NotMirrored))
            .collect();
        assert_eq!(plain, [1, 6, 3, 8]);
    }

    #[test]
    fn rotation_only_value_is_unchanged_for_pixel_flipped_files() {
        assert_eq!(
            ROTATIONS.map(orientation_value),
            [1, 6, 3, 8],
            "HEIF и JPEG зеркалят пиксели, их тег остаётся «только поворот»"
        );
    }
}
