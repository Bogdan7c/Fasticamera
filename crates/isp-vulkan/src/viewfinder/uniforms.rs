//! Параметры кадра → байты uniform-блока `ViewfinderParameters` (std140) — чистая логика без GPU.
//!
//! # Раскладка (зеркало `shaders/viewfinder_isp.glsl`, менять только вместе)
//! Только 32-битные типы: у Adreno 740 нет `uniformAndStorageBuffer16BitAccess`. Каждая строка —
//! `vec4`/`uvec4` (16 байт), поэтому std140 не вставляет выравнивающих дыр.
//!
//! | Строка | Смещение | Тип | Содержимое |
//! |---|---|---|---|
//! | 0 | 0 | vec4 | чёрный уровень по позициям ячейки 2×2 (порядок строк, как `BLACK_LEVEL_PATTERN`) |
//! | 1 | 16 | vec4 | `white − black` по позициям, посчитано здесь в f32 той же операцией, что в эталоне |
//! | 2 | 32 | vec4 | усиление баланса белого для цвета каждой позиции |
//! | 3 | 48 | vec4 | белый уровень, уровень обрезки после баланса, порог пересвета AWB, потолок сумм AWB (запас) |
//! | 4–6 | 64 | vec4×3 | строки матрицы камера (после баланса) → XYZ D50, w = 0 |
//! | 7–9 | 112 | vec4×3 | строки матрицы XYZ D50 → линейный свет экрана, w = 0 |
//! | 10 | 160 | vec4 | порог сжатия охвата по каналам, w — степень `p` |
//! | 11 | 176 | vec4 | масштаб `s` по каналам, w — `1/p` (посчитано здесь, как в эталоне) |
//! | 12 | 192 | vec4 | тон: контраст `c`, `s^c`, `1/F(x_white)`, доля сохранения оттенка |
//! | 13 | 208 | uvec4 | кадрирование в пикселях буфера: left, top, width, height |
//! | 14 | 224 | uvec4 | ширина и высота выхода, поворот сенсора (четверти по часовой), шаг строки RAW10 (байт) |
//! | 15 | 240 | uvec4 | цвет позиции ячейки: 0 — R, 1 — G, 2 — B |
//! | 16 | 256 | uvec4 | столбцы и строки сетки AWB, 0, 0 |
//! | 17 | 272 | uvec4 | левый верхний угол полезной области в пикселях буфера (x, y) — смещение координат карты виньетирования; ширина строки нормированной плоскости в отсчётах (только источник-плоскость, иначе 0); 0 |
//!
//! Все числа — ровно те f32, что использует эталон (`ToneCurve::parameters`,
//! `GamutCompression::parameters`, `PixelMatrix::rows`): шейдер ничего не пересчитывает из настроек.

use camera_contract::geometry::PixelRect;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::cfa::{CfaCell, RgbChannel};
use isp_model::demosaic::DemosaicMethod;
use isp_model::image::DisplayGamut;
use isp_model::output::{OutputBitDepth, OutputRendering, UnsupportedOutputProfile};
use isp_model::params::{CURRENT_ISP_PARAMS_VERSION, IspParams};
use isp_model::statistics::AwbStatisticsSettings;
use isp_model::white_balance::SENSOR_CLIP_LEVEL;

use super::error::ViewfinderError;
use super::geometry::CheckedGeometry;
use crate::std140::Std140Writer;

/// Размер uniform-блока: 18 строк по 16 байт.
pub const VIEWFINDER_UNIFORM_BYTES: usize = 18 * 16;

/// Позиций в ячейке CFA 2×2.
const CELL_POSITIONS: usize = 4;

/// Гамма, под которую обязаны быть посчитаны параметры для этого экрана.
pub fn gamut_for_display(color_space: DisplayColorSpace) -> DisplayGamut {
    match color_space {
        DisplayColorSpace::Srgb => DisplayGamut::Srgb,
        DisplayColorSpace::DisplayP3 => DisplayGamut::DisplayP3,
    }
}

/// Проверяет, что параметры собраны для этого прохода: та же версия модели, демозаик Preview и гамма цели
/// показа. Коррекция виньетирования (`params.lens_shading`) допустима в обоих видах; карту, которая не
/// поместится в буфер, отвергает подготовка буфера карты.
pub(crate) fn check_params(params: &IspParams, display: DisplayColorSpace) -> Result<(), ViewfinderError> {
    if params.version != CURRENT_ISP_PARAMS_VERSION {
        return Err(ViewfinderError::ParamsVersionMismatch {
            expected: CURRENT_ISP_PARAMS_VERSION,
            actual: params.version,
        });
    }
    if params.demosaic != DemosaicMethod::Preview {
        return Err(ViewfinderError::UnsupportedParams {
            what: "видоискатель делает только демозаик Preview (2×2)",
        });
    }
    let expected = gamut_for_display(display);
    if params.color.gamut() != expected {
        return Err(ViewfinderError::GamutMismatch {
            params: params.color.gamut(),
            display,
        });
    }
    // Видоискатель считает только SDR 8-бит (HLG/PQ/ACEScct живут в VideoFastIsp).
    if params.output_profile.rendering() != OutputRendering::DisplayReferredSdr {
        return Err(UnsupportedOutputProfile::Rendering(params.output_profile.rendering()).into());
    }
    if params.output_profile.bit_depth() != OutputBitDepth::Eight {
        return Err(UnsupportedOutputProfile::BitDepth(params.output_profile.bit_depth()).into());
    }
    params.output_profile.check_supported()?;
    Ok(())
}

/// Собирает байты uniform-блока (порядок и смысл — таблица модуля).
pub(crate) fn pack_uniforms(
    params: &IspParams,
    geometry: &CheckedGeometry,
    awb: &AwbStatisticsSettings,
) -> [u8; VIEWFINDER_UNIFORM_BYTES] {
    let mut writer = Std140Writer::default();
    let black = params.levels.black_pattern();
    let white = params.levels.white();
    writer.vec4(black);
    // Та же операция f32, что в `isp_model::levels::normalize_sample`: бит в бит.
    writer.vec4(black.map(|cell_black| white - cell_black));
    let gains = params.white_balance.as_array();
    writer.vec4(position_channels(params).map(|channel| gains[channel.index()]));
    writer.vec4([white, SENSOR_CLIP_LEVEL, awb.saturation_threshold, awb.sum_headroom]);
    for row in params.color.camera_to_xyz_d50().rows {
        writer.vec4([row[0], row[1], row[2], 0.0]);
    }
    for row in params.color.xyz_d50_to_scene().rows {
        writer.vec4([row[0], row[1], row[2], 0.0]);
    }
    let gamut = params.gamut_compression.parameters();
    writer.vec4([gamut.threshold[0], gamut.threshold[1], gamut.threshold[2], gamut.power]);
    // Эталон считает `1.0 / power` в f32 на каждый пиксель — здесь та же операция один раз.
    writer.vec4([gamut.scale[0], gamut.scale[1], gamut.scale[2], 1.0 / gamut.power]);
    let tone = params.tone.parameters();
    writer.vec4([
        tone.contrast,
        tone.scale_pow_contrast,
        tone.white_normalization,
        tone.hue_preservation,
    ]);
    writer.uvec4(rect_words(geometry.crop));
    writer.uvec4([
        geometry.output.width,
        geometry.output.height,
        geometry.quarter_turns,
        geometry.raw10_row_stride_bytes,
    ]);
    writer.uvec4(position_channels(params).map(|channel| channel.index() as u32));
    writer.uvec4([awb.grid.columns, awb.grid.rows, 0, 0]);
    // Карта виньетирования лежит над полезной областью, а шейдер адресует пиксели буфера: смещение между ними.
    // Третье слово — ширина строки нормированной плоскости (для источника-плоскости) либо X-смещение
    // `CleanedCellImage` в полезной области; четвёртое — Y-смещение `CleanedCellImage` в полезной области (иначе 0).
    let (word2, word3) = if geometry.normalized_plane_row_samples != 0 {
        (geometry.normalized_plane_row_samples, 0)
    } else {
        (
            geometry.cell_image_origin_in_valid[0],
            geometry.cell_image_origin_in_valid[1],
        )
    };
    writer.uvec4([geometry.valid_area.left, geometry.valid_area.top, word2, word3]);
    writer.finish::<VIEWFINDER_UNIFORM_BYTES>()
}

/// Цвет каждой позиции ячейки 2×2 (порядок строк). Кадрирование начинается с чётного пикселя,
/// поэтому позиции ячейки кадрирования совпадают с позициями кадра.
fn position_channels(params: &IspParams) -> [RgbChannel; CELL_POSITIONS] {
    [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(x, y)| params.pattern.channel_of_cell(CfaCell::of_pixel(x, y)))
}

fn rect_words(rect: PixelRect) -> [u32; 4] {
    [rect.left, rect.top, rect.size.width, rect.size.height]
}

#[cfg(test)]
#[path = "uniforms_tests.rs"]
mod tests;
