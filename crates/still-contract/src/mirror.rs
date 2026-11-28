//! Зеркалирование снимка фронтальной камеры (решения 115, 352): политика плана, решение для кадра и ось отражения.
//!
//! # Идея
//! Видоискатель фронтальной камеры показывает зеркало (как в зеркале). Снимок по умолчанию НЕ зеркален
//! (`AsSensor`: файл несёт то, что видел сенсор). Политика `FrontLikePreview` просит, чтобы сохранённое фото,
//! открытое галереей (с учётом тега поворота), выглядело так же, как зеркальный видоискатель.
//!
//! # Где какие пиксели зеркалятся
//! * HEIF и JPEG — переворот В ПИКСЕЛЯХ при проявлении (теги поворота остаются «только поворот»).
//! * DNG — пиксели мозаики переворачивать нельзя (сломается рисунок цветных фильтров), зеркало несёт тег
//!   `Orientation` (значения с зеркалом, 2/4/5/7).
//!
//! # Ось переворота пикселей (вывод)
//! Файл хранит пиксели `P` в ориентации сенсора; галерея применяет поворот `R` (по часовой), получая `R(P)`.
//! Видоискатель показывает `H(R(S))`, где `S` — кадр сенсора, а `H` — отражение влево-вправо В ЭКРАННЫХ осях.
//! Нужно `R(P) = H(R(S))`, то есть `P = R⁻¹·H·R (S)`. Сопряжение отражения поворотом: при `R` = 0° и 180°
//! горизонталь остаётся горизонталью (`P` = отражение по X сенсора); при 90° и 270° экранная горизонталь — это
//! вертикаль сенсора (`P` = отражение по Y сенсора).

use camera_contract::ids::LensFacing;
use serde::Serialize;

use crate::shot::StillRotation;

/// Политика зеркала снимка (в плане, на момент нажатия).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StillMirror {
    /// Файл как у сенсора, без зеркала (по умолчанию: прежнее поведение).
    #[default]
    AsSensor,
    /// Фронтальная камера: фото зеркально, как видоискатель. Задняя и внешняя камеры не зеркалятся.
    FrontLikePreview,
}

/// Зеркалится ли ЭТОТ кадр (решение политики для камеры снятого кадра; живёт в фактах кадра).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MirrorState {
    /// Не зеркален.
    #[default]
    NotMirrored,
    /// Зеркален как видоискатель: пиксели HEIF/JPEG перевёрнуты, DNG несёт зеркало в `Orientation`.
    MirroredLikePreview,
}

/// Ось переворота пикселей в координатах картинки (ориентация сенсора).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PixelFlip {
    /// Без переворота.
    #[default]
    None,
    /// Столбцы меняются местами: `x → ширина − 1 − x`.
    AlongX,
    /// Строки меняются местами: `y → высота − 1 − y`.
    AlongY,
}

impl StillMirror {
    /// Решение политики для камеры снятого кадра.
    pub fn resolve(self, facing: LensFacing) -> MirrorState {
        match (self, facing) {
            (Self::FrontLikePreview, LensFacing::Front) => MirrorState::MirroredLikePreview,
            _ => MirrorState::NotMirrored,
        }
    }
}

impl MirrorState {
    /// Переворот пикселей основной картинки (вывод оси — в доке модуля).
    pub fn pixel_flip(self, rotation: StillRotation) -> PixelFlip {
        match self {
            Self::NotMirrored => PixelFlip::None,
            Self::MirroredLikePreview => match rotation {
                StillRotation::None | StillRotation::Clockwise180 => PixelFlip::AlongX,
                StillRotation::Clockwise90 | StillRotation::Clockwise270 => PixelFlip::AlongY,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Картинка 2×3 (ширина × высота) как строки значений: достаточно асимметрична для всех осей.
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

    fn rotate(grid: &Grid, rotation: StillRotation) -> Grid {
        (0..rotation.degrees() / 90).fold(grid.clone(), |current, _| rotate_clockwise(&current))
    }

    fn flip_display_horizontally(grid: &Grid) -> Grid {
        grid.iter().map(|row| row.iter().rev().copied().collect()).collect()
    }

    fn flip_pixels(grid: &Grid, flip: PixelFlip) -> Grid {
        match flip {
            PixelFlip::None => grid.clone(),
            PixelFlip::AlongX => flip_display_horizontally(grid),
            PixelFlip::AlongY => grid.iter().rev().cloned().collect(),
        }
    }

    #[test]
    fn pixel_flip_plus_rotation_tag_equals_the_mirrored_preview_for_all_rotations() {
        for rotation in [
            StillRotation::None,
            StillRotation::Clockwise90,
            StillRotation::Clockwise180,
            StillRotation::Clockwise270,
        ] {
            let sensor = sample();
            // Что показывает зеркальный видоискатель: поворот, затем отражение влево-вправо на экране.
            let preview = flip_display_horizontally(&rotate(&sensor, rotation));
            // Что покажет галерея: файл с перевёрнутыми пикселями и тегом поворота.
            let flip = MirrorState::MirroredLikePreview.pixel_flip(rotation);
            let gallery = rotate(&flip_pixels(&sensor, flip), rotation);
            assert_eq!(gallery, preview, "поворот {rotation:?}");
        }
    }

    #[test]
    fn axis_is_x_for_landscape_rotations_and_y_for_portrait_ones() {
        let mirrored = MirrorState::MirroredLikePreview;
        assert_eq!(mirrored.pixel_flip(StillRotation::None), PixelFlip::AlongX);
        assert_eq!(mirrored.pixel_flip(StillRotation::Clockwise180), PixelFlip::AlongX);
        assert_eq!(mirrored.pixel_flip(StillRotation::Clockwise90), PixelFlip::AlongY);
        assert_eq!(mirrored.pixel_flip(StillRotation::Clockwise270), PixelFlip::AlongY);
        assert_eq!(
            MirrorState::NotMirrored.pixel_flip(StillRotation::Clockwise90),
            PixelFlip::None
        );
    }

    #[test]
    fn only_the_front_camera_with_the_preview_policy_is_mirrored() {
        assert_eq!(
            StillMirror::FrontLikePreview.resolve(LensFacing::Front),
            MirrorState::MirroredLikePreview
        );
        for facing in [LensFacing::Back, LensFacing::External] {
            assert_eq!(StillMirror::FrontLikePreview.resolve(facing), MirrorState::NotMirrored);
        }
        for facing in [LensFacing::Front, LensFacing::Back, LensFacing::External] {
            assert_eq!(StillMirror::AsSensor.resolve(facing), MirrorState::NotMirrored);
        }
    }
}
