//! Построение пирамиды яркости из мозаики RAW.
//!
//! Уровень 0 — «квадрат 2×2 → пиксель»: сумма четырёх отсчётов за вычетом их чёрного. Суммируем, а не
//! усредняем: так шум и сигнал остаются в тех же единицах, что у отсчётов, а байеровский узор (разные
//! цвета в квадрате) исчезает — получается яркость без демозаики. Значения линейные и могут быть
//! отрицательными (шум в глубокой тени ниже чёрного): обрезать их нельзя, иначе среднее по плитке
//! сместилось бы вверх, а вместе с ним и оценка сдвига.
//!
//! Следующие уровни — среднее 2×2 предыдущего (нечётный край отбрасывается). Пиксель уровня `k`
//! покрывает `2^(k+1)` пикселей буфера, а центры уровней совпадают с центрами блоков буфера: сдвига
//! полпикселя между уровнями нет.

use super::texture::estimate_base_noise_sigma;
use super::tile_grid::{TileBounds, TileGrid};
use super::{LumaLevel, MosaicView};
use crate::answer::ImageFailure;

/// Строит все уровни пирамиды. Размер буфера — в `view`, число уровней — `level_count`.
pub(super) fn build_levels(view: MosaicView<'_>, level_count: u32) -> Result<Vec<LumaLevel>, ImageFailure> {
    validate_view(&view)?;
    let base_width = (view.width / 2) as usize;
    let base_height = (view.height / 2) as usize;
    ensure_levels_fit(base_width, base_height, level_count)?;

    let mut levels = Vec::with_capacity(level_count as usize);
    levels.push(build_base_level(&view, base_width, base_height));
    for _ in 1..level_count {
        let finer = levels.last().ok_or(ImageFailure::FrameTooSmall)?;
        let coarser = halve_level(finer);
        levels.push(coarser);
    }
    Ok(levels)
}

/// Проверяет описание кадра: размеры, шаг строки и достаточность среза.
fn validate_view(view: &MosaicView<'_>) -> Result<(), ImageFailure> {
    let sizes_are_usable =
        view.width > 0 && view.height > 0 && view.width.is_multiple_of(2) && view.height.is_multiple_of(2);
    if !sizes_are_usable || view.row_stride < view.width {
        return Err(ImageFailure::FrameTooSmall);
    }
    // Последней строке шаг до конца не нужен: хватает ширины.
    let required_len = (view.height as usize - 1)
        .checked_mul(view.row_stride as usize)
        .and_then(|rows| rows.checked_add(view.width as usize))
        .ok_or(ImageFailure::FrameTooSmall)?;
    if view.samples.len() < required_len {
        return Err(ImageFailure::FrameTooSmall);
    }
    Ok(())
}

/// Каждый уровень — минимум 1×1 пиксель; ноль уровней не бывает.
fn ensure_levels_fit(base_width: usize, base_height: usize, level_count: u32) -> Result<(), ImageFailure> {
    if level_count == 0 || level_count > usize::BITS {
        return Err(ImageFailure::FrameTooSmall);
    }
    let coarsest_shift = level_count - 1;
    let coarsest_width = base_width.checked_shr(coarsest_shift).unwrap_or(0);
    let coarsest_height = base_height.checked_shr(coarsest_shift).unwrap_or(0);
    if coarsest_width == 0 || coarsest_height == 0 {
        return Err(ImageFailure::FrameTooSmall);
    }
    Ok(())
}

/// Уровень 0: сумма квадрата 2×2 минус сумма его четырёх чёрных.
fn build_base_level(view: &MosaicView<'_>, width: usize, height: usize) -> LumaLevel {
    let stride = view.row_stride as usize;
    let black_sum: f32 = view.black_level.iter().sum();
    let mut pixels = vec![0.0_f32; width * height];
    for (row_index, output_row) in pixels.chunks_exact_mut(width).enumerate() {
        let top_start = 2 * row_index * stride;
        let top_row = &view.samples[top_start..top_start + 2 * width];
        let bottom_row = &view.samples[top_start + stride..top_start + stride + 2 * width];
        let squares = top_row.chunks_exact(2).zip(bottom_row.chunks_exact(2));
        for (output, (top, bottom)) in output_row.iter_mut().zip(squares) {
            // Сумма в целых: до 4·65535 помещается в u32 и точно переводится в f32.
            let sum = u32::from(top[0]) + u32::from(top[1]) + u32::from(bottom[0]) + u32::from(bottom[1]);
            *output = sum as f32 - black_sum;
        }
    }
    LumaLevel {
        width: width as u32,
        height: height as u32,
        pixels,
        buffer_px_per_pixel: 2.0,
        origin_in_buffer: view.origin.as_buffer_point(),
    }
}

/// Следующий уровень: среднее квадрата 2×2 предыдущего.
fn halve_level(finer: &LumaLevel) -> LumaLevel {
    let finer_width = finer.width as usize;
    let width = finer_width / 2;
    let height = finer.height as usize / 2;
    let mut pixels = vec![0.0_f32; width * height];
    for (row_index, output_row) in pixels.chunks_exact_mut(width).enumerate() {
        let top_start = 2 * row_index * finer_width;
        let top_row = &finer.pixels[top_start..top_start + 2 * width];
        let bottom_row = &finer.pixels[top_start + finer_width..top_start + finer_width + 2 * width];
        let squares = top_row.chunks_exact(2).zip(bottom_row.chunks_exact(2));
        for (output, (top, bottom)) in output_row.iter_mut().zip(squares) {
            *output = 0.25 * (top[0] + top[1] + bottom[0] + bottom[1]);
        }
    }
    LumaLevel {
        width: width as u32,
        height: height as u32,
        pixels,
        buffer_px_per_pixel: finer.buffer_px_per_pixel * 2.0,
        origin_in_buffer: finer.origin_in_buffer,
    }
}

/// Шум каждой плитки сетки `grid` по уровню 0 (в порядке сетки «по строкам»).
pub(super) fn tile_noise_sigmas(base_level: &LumaLevel, grid: TileGrid) -> Vec<f64> {
    grid.cells()
        .map(|cell| estimate_base_noise_sigma(base_level, &TileBounds::of_cell(base_level, grid, cell)))
        .collect()
}
