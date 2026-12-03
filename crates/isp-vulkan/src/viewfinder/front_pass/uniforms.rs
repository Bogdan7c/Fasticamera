//! Упаковка uniform-блока `ViewfinderFrontParams` (std140) для продуктового переднего прохода.
//!
//! Зеркало `shaders/viewfinder_front_awb_main.glsl` (9 строк vec4/uvec4 = 144 байта):
//! | Строка | Смещение | Тип | Содержимое |
//! |---|---|---|---|
//! | 0 | 0 | uvec4 | valid_left, valid_top, raw10_row_stride_bytes, cfa_code |
//! | 1 | 16 | uvec4 | valid_width, valid_height, white_policy_word (0: 1.0, 1: по точке), 0 |
//! | 2 | 32 | vec4 | чёрный уровень по позициям 0..3 ячейки 2×2 |
//! | 3 | 48 | vec4 | белый уровень, усиления баланса R, G, B |
//! | 4 | 64 | vec4 | `white - black[p]` по позициям 0..3 (те же f32, что в эталоне) |
//! | 5 | 80 | uvec4 | кадрирование в ячейках от полезной области: offset_x, offset_y, width, height |
//! | 6 | 96 | uvec4 | сетка AWB: columns, rows, 0, 0 |
//! | 7 | 112 | vec4 | порог пересвета AWB, потолок сумм AWB `sum_headroom`, 0, 0 |
//! | 8 | 128 | uvec4 | цвет фильтра позиций 0..3 (0 — R, 1 — G, 2 — B) |

use camera_contract::geometry::PixelRect;
use isp_model::cfa::CfaCell;
use isp_model::params::IspParams;
use isp_model::statistics::AwbStatisticsSettings;
use isp_model::tone::base::WhitePolicy;

use super::super::geometry::CheckedGeometry;
use crate::quality::CfaCode;
use crate::std140::Std140Writer;

/// Размер uniform-блока переднего прохода видоискателя: 9 строк по 16 байт.
pub const FRONT_PASS_UNIFORM_BYTES: u64 = 9 * 16;

/// Проверенная геометрия RAW-кадра для переднего прохода и слитого шумодава (без выходов видоискателя).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckedFrontGeometry {
    /// Полезная область сенсора (чётные координаты/стороны).
    pub valid_area: PixelRect,
    /// Кадрирование внутри полезной области (для AWB-статистики).
    pub crop: PixelRect,
    /// Шаг строки RAW10 в байтах (`0` для RAW16).
    pub raw10_row_stride_bytes: u32,
    /// Размер полезной области в отсчётах мозаики.
    pub valid_extent: ash::vk::Extent2D,
}

/// Собирает байты uniform-блока `ViewfinderFrontParams` (совместимого со слитым шумодавом RAW).
pub fn pack_front_uniforms_raw(
    params: &IspParams,
    geometry: &CheckedFrontGeometry,
    awb: &AwbStatisticsSettings,
) -> [u8; FRONT_PASS_UNIFORM_BYTES as usize] {
    let mut writer = Std140Writer::default();
    let cfa_code = CfaCode::from_pattern(params.pattern).shader_value();
    let white_policy_word = match params.white_policy {
        WhitePolicy::SensorLevel => 0_u32,
        WhitePolicy::PerPoint => 1_u32,
    };
    let black = params.levels.black_pattern();
    let white = params.levels.white();
    let gains = params.white_balance.as_array();
    let channel_indices = [(0, 0), (1, 0), (0, 1), (1, 1)]
        .map(|(x, y)| params.pattern.channel_of_cell(CfaCell::of_pixel(x, y)).index() as u32);
    let crop_offset_cell_x = (geometry.crop.left - geometry.valid_area.left) / 2;
    let crop_offset_cell_y = (geometry.crop.top - geometry.valid_area.top) / 2;

    writer.uvec4([
        geometry.valid_area.left,
        geometry.valid_area.top,
        geometry.raw10_row_stride_bytes,
        cfa_code,
    ]);
    writer.uvec4([
        geometry.valid_area.size.width,
        geometry.valid_area.size.height,
        white_policy_word,
        0,
    ]);
    writer.vec4(black);
    writer.vec4([white, gains[0], gains[1], gains[2]]);
    writer.vec4(black.map(|cell_black| white - cell_black));
    writer.uvec4([
        crop_offset_cell_x,
        crop_offset_cell_y,
        geometry.crop.size.width / 2,
        geometry.crop.size.height / 2,
    ]);
    writer.uvec4([awb.grid.columns, awb.grid.rows, 0, 0]);
    writer.vec4([awb.saturation_threshold, awb.sum_headroom, 0.0, 0.0]);
    writer.uvec4(channel_indices);
    writer.finish::<{ FRONT_PASS_UNIFORM_BYTES as usize }>()
}

/// Собирает байты uniform-блока `ViewfinderFrontParams` из геометрии видоискателя.
pub(crate) fn pack_front_uniforms(
    params: &IspParams,
    geometry: &CheckedGeometry,
    raw10_row_stride_bytes: u32,
    awb: &AwbStatisticsSettings,
) -> [u8; FRONT_PASS_UNIFORM_BYTES as usize] {
    pack_front_uniforms_raw(
        params,
        &CheckedFrontGeometry {
            valid_area: geometry.valid_area,
            crop: geometry.crop,
            raw10_row_stride_bytes,
            valid_extent: ash::vk::Extent2D {
                width: geometry.valid_area.size.width,
                height: geometry.valid_area.size.height,
            },
        },
        awb,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use camera_contract::geometry::{PixelRect, PixelSize};
    use isp_model::cfa::BayerPattern;

    #[test]
    fn front_uniform_layout_matches_glsl_member_order() {
        let shader = include_str!("../../../shaders/viewfinder_front_awb_main.glsl");
        let block = shader
            .split("uniform ViewfinderFrontParams {")
            .nth(1)
            .and_then(|rest| rest.split("} front;").next())
            .expect("ViewfinderFrontParams block");
        let members: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//") && !line.is_empty())
            .collect();
        assert_eq!(
            members,
            [
                "uvec4 source_area;",
                "uvec4 valid_extent_and_policy;",
                "vec4 black_levels;",
                "vec4 white_and_gains;",
                "vec4 level_ranges;",
                "uvec4 crop_cells;",
                "uvec4 awb_grid;",
                "vec4 awb_thresholds;",
                "uvec4 channel_of_position;",
            ]
        );

        let params = crate::quality::test_params::quality_params(BayerPattern::RGGB);
        let geometry = CheckedGeometry {
            valid_area: PixelRect {
                left: 4,
                top: 2,
                size: PixelSize::new(64, 48),
            },
            crop: PixelRect {
                left: 12,
                top: 6,
                size: PixelSize::new(40, 32),
            },
            output: ash::vk::Extent2D { width: 20, height: 16 },
            allocation: ash::vk::Extent2D { width: 20, height: 16 },
            quarter_turns: 0,
            raw10_row_stride_bytes: 0,
            normalized_plane_row_samples: 0,
        };
        let bytes = pack_front_uniforms(&params, &geometry, 128, &AwbStatisticsSettings::default());
        assert_eq!(bytes.len() as u64, FRONT_PASS_UNIFORM_BYTES);
    }
}
