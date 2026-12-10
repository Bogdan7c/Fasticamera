//! `IspParams` → байты uniform-блока `FrameParameters` (`shaders/quality_frame_params.glsl`, std140).
//!
//! Чистая логика без Vulkan: GPU получает ровно те f32, что эталон `isp-model` подставляет в формулы
//! (усиления, матрицы, параметры охвата и тона уже разрешены на CPU в `IspParams::resolve`).
//! Здесь же — честные отказы: параметры не той версии, не тот демозаик. Карта виньетирования
//! (`params.lens_shading`) уходит в отдельный буфер (`crate::lens_shading_map`), а не в этот блок.

use isp_model::cfa::BayerPattern;
use isp_model::demosaic::DemosaicMethod;
use isp_model::output::{OutputBitDepth, OutputRendering, OutputTransfer, UnsupportedOutputProfile};
use isp_model::params::{CURRENT_ISP_PARAMS_VERSION, IspParams};
use isp_model::tone::base::WhitePolicy;

use super::error::QualityError;

/// Размер блока, байт (8 полей vec4 + 2 массива по 3 vec4 + политика белого + начало окна вывода = 14 vec4).
pub(crate) const FRAME_PARAMETERS_BYTES: u64 = 224;

/// Смещения полей блока std140, байт (порядок — как в GLSL).
mod offset {
    pub(super) const SOURCE_AREA: usize = 0;
    pub(super) const BLACK_LEVELS: usize = 16;
    pub(super) const WHITE_AND_GAINS: usize = 32;
    pub(super) const CAMERA_TO_XYZ: usize = 48;
    pub(super) const XYZ_TO_SCENE: usize = 96;
    pub(super) const GAMUT_THRESHOLD_POWER: usize = 144;
    pub(super) const GAMUT_SCALE: usize = 160;
    pub(super) const TONE: usize = 176;
    pub(super) const WHITE_POLICY: usize = 192;
    pub(super) const OUTPUT_ORIGIN: usize = 208;
}

/// Код раскладки CFA для шейдера (таблица `CHANNELS` в `quality_common.glsl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CfaCode(u32);

impl CfaCode {
    /// Код раскладки Bayer: RGGB 0, GRBG 1, GBRG 2, BGGR 3.
    pub fn from_pattern(pattern: BayerPattern) -> Self {
        let code = if pattern == BayerPattern::RGGB {
            0
        } else if pattern == BayerPattern::GRBG {
            1
        } else if pattern == BayerPattern::GBRG {
            2
        } else {
            // `BayerPattern` строится только из четырёх констант Bayer 2×2, поэтому остаётся BGGR.
            3
        };
        Self(code)
    }

    /// Число для push-констант.
    pub(crate) fn shader_value(self) -> u32 {
        self.0
    }
}

/// Где в кадре лежит полезная область и как адресовать строки RAW10.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourceAddressing {
    /// Левый край полезной области в кадре.
    pub left: u32,
    /// Верхний край полезной области в кадре.
    pub top: u32,
    /// Шаг строки RAW10, байт (для RAW16 не используется — 0).
    pub row_stride_bytes: u32,
}

/// Позиция левого верхнего пикселя картинки на выходе в ПОЛЕЗНОЙ области кадра (нужна, чтобы выходной проход
/// нашёл белый точки по карте виньетирования). Стенд видео выводит всю полезную область — [`Self::WHOLE_FRAME`];
/// проявление снимка по полосам — позиция области снимка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputWindowOrigin {
    pub left: u32,
    pub top: u32,
}

impl OutputWindowOrigin {
    /// Выход — вся полезная область: пиксель плоскости и пиксель полезной области — одно и то же.
    pub(crate) const WHOLE_FRAME: Self = Self { left: 0, top: 0 };
}

/// Слово «политика белого» для шейдера (зеркало `frame.white_policy.x`): 0 — обрезка по 1,0, 1 — по своему
/// белому точки.
fn white_policy_word(policy: WhitePolicy) -> u32 {
    match policy {
        WhitePolicy::SensorLevel => 0,
        WhitePolicy::PerPoint => 1,
    }
}

/// Проверяет, что параметры подходят качественному SDR-конвейеру (снимок и стенд).
pub(crate) fn check_supported(params: &IspParams) -> Result<(), QualityError> {
    if params.version != CURRENT_ISP_PARAMS_VERSION {
        return Err(QualityError::UnsupportedParams {
            what: format!(
                "версия параметров {:?}, шейдеры написаны под {CURRENT_ISP_PARAMS_VERSION:?}",
                params.version
            ),
        });
    }
    if params.demosaic != DemosaicMethod::Quality {
        return Err(QualityError::UnsupportedParams {
            what: format!(
                "демозаик {:?}: качественный конвейер считает только Quality",
                params.demosaic
            ),
        });
    }
    // Качественный конвейер снимка считает только SDR 8-бит; HDR и LOG идут через VideoFastIsp.
    if params.output_profile.rendering() != OutputRendering::DisplayReferredSdr {
        return Err(UnsupportedOutputProfile::Rendering(params.output_profile.rendering()).into());
    }
    if params.output_profile.bit_depth() != OutputBitDepth::Eight {
        return Err(UnsupportedOutputProfile::BitDepth(params.output_profile.bit_depth()).into());
    }
    params.output_profile.check_supported()?;
    Ok(())
}

/// Проверяет, что параметры подходят видео-конвейеру `16b` (принимает и `Preview`, и `Quality`).
pub(crate) fn check_video_supported(params: &IspParams) -> Result<(), QualityError> {
    if params.version != CURRENT_ISP_PARAMS_VERSION {
        return Err(QualityError::UnsupportedParams {
            what: format!(
                "версия параметров {:?}, шейдеры написаны под {CURRENT_ISP_PARAMS_VERSION:?}",
                params.version
            ),
        });
    }
    params.output_profile.check_supported()?;
    Ok(())
}

/// Собирает байты блока для видео-конвейера `16b` (`output_origin.xy` в `valid_area` и размер `cleaned_cells`
/// в ячейках `2×2` в `output_origin.zw`).
///
/// `placement_word` — слово размещения окна в картинке кодера (`source_area.w`, см. `video::placement`): оно же
/// несёт признак дубля; у вариантов без записи в кодер — `0`.
pub(crate) fn frame_parameter_bytes_for_video(
    params: &IspParams,
    output_origin: OutputWindowOrigin,
    cleaned_cells: ash::vk::Extent2D,
    placement_word: u32,
) -> Vec<u8> {
    let mut bytes = frame_parameter_bytes(
        params,
        SourceAddressing {
            left: 0,
            top: 0,
            row_stride_bytes: 0,
        },
        output_origin,
    );
    write_words(
        &mut bytes,
        offset::OUTPUT_ORIGIN,
        [
            output_origin.left,
            output_origin.top,
            cleaned_cells.width,
            cleaned_cells.height,
        ]
        .map(u32::to_ne_bytes),
    );
    // Последнее слово `source_area` — свободный «запас» видео-хвоста: размещение окна кодера.
    write_words(
        &mut bytes,
        offset::SOURCE_AREA,
        [0, 0, 0, placement_word].map(u32::to_ne_bytes),
    );
    bytes
}

/// Код профиля выхода в слове `frame.white_policy.y` для шейдеров видео-ISP:
/// `0` — SDR, `1` — HLG10, `2` — PQ10, `3` — ACEScct10.
pub(crate) fn output_mode_words(params: &IspParams) -> [u32; 3] {
    match params.output_profile.transfer() {
        OutputTransfer::Srgb => [0, 0, 0],
        OutputTransfer::HlgBt2100 => {
            let hdr = params.hdr_mapping.unwrap_or(isp_model::params::HdrMappingParams {
                scene_diffuse_white: 0.075 / 0.18,
                peak_ratio: 1000.0 / 203.0,
                nominal_peak_nits: 1000,
            });
            [1, hdr.peak_ratio.to_bits(), hdr.scene_diffuse_white.to_bits()]
        }
        OutputTransfer::PqSt2084 { .. } => {
            let hdr = params.hdr_mapping.unwrap_or(isp_model::params::HdrMappingParams {
                scene_diffuse_white: 0.075 / 0.18,
                peak_ratio: 1000.0 / 203.0,
                nominal_peak_nits: 1000,
            });
            [2, hdr.peak_ratio.to_bits(), hdr.scene_diffuse_white.to_bits()]
        }
        OutputTransfer::Acescct => {
            let exposure_scale = params
                .log_acescct
                .map_or(0.18 / isp_model::params::ACESCCT_SCENE_MIDDLE_GRAY, |log| {
                    log.exposure_scale
                });
            [3, exposure_scale.to_bits(), 0]
        }
    }
}

/// Собирает байты блока. Параметры должны пройти [`check_supported`] или [`check_video_supported`].
pub(crate) fn frame_parameter_bytes(
    params: &IspParams,
    source: SourceAddressing,
    output_origin: OutputWindowOrigin,
) -> Vec<u8> {
    let mut bytes = vec![0_u8; FRAME_PARAMETERS_BYTES as usize];
    let mut put_u32 = |at: usize, values: [u32; 4]| write_words(&mut bytes, at, values.map(u32::to_ne_bytes));
    put_u32(
        offset::SOURCE_AREA,
        [source.left, source.top, source.row_stride_bytes, 0],
    );

    let [out_mode, out_p1, out_p2] = output_mode_words(params);
    put_u32(
        offset::WHITE_POLICY,
        [white_policy_word(params.white_policy), out_mode, out_p1, out_p2],
    );
    put_u32(offset::OUTPUT_ORIGIN, [output_origin.left, output_origin.top, 0, 0]);

    let gains = params.white_balance.as_array();
    let gamut = params.gamut_compression.parameters();
    let tone = params.tone.parameters();
    let camera_to_xyz = params.color.camera_to_xyz_d50().rows;
    let xyz_to_scene = params.color.xyz_d50_to_scene().rows;
    let mut floats: Vec<(usize, [f32; 4])> = vec![
        (offset::BLACK_LEVELS, params.levels.black_pattern()),
        (
            offset::WHITE_AND_GAINS,
            [params.levels.white(), gains[0], gains[1], gains[2]],
        ),
        (
            offset::GAMUT_THRESHOLD_POWER,
            [gamut.threshold[0], gamut.threshold[1], gamut.threshold[2], gamut.power],
        ),
        (
            offset::GAMUT_SCALE,
            [gamut.scale[0], gamut.scale[1], gamut.scale[2], 0.0],
        ),
        (
            offset::TONE,
            [
                tone.contrast,
                tone.scale_pow_contrast,
                tone.white_normalization,
                tone.hue_preservation,
            ],
        ),
    ];
    for (row_index, row) in camera_to_xyz.iter().enumerate() {
        floats.push((offset::CAMERA_TO_XYZ + 16 * row_index, [row[0], row[1], row[2], 0.0]));
    }
    for (row_index, row) in xyz_to_scene.iter().enumerate() {
        floats.push((offset::XYZ_TO_SCENE + 16 * row_index, [row[0], row[1], row[2], 0.0]));
    }
    for (at, values) in floats {
        write_words(&mut bytes, at, values.map(f32::to_ne_bytes));
    }
    bytes
}

/// Пишет четыре 32-битных слова подряд с `at`. Смещения — константы внутри блока, выход за край невозможен.
fn write_words(bytes: &mut [u8], at: usize, words: [[u8; 4]; 4]) {
    for (index, word) in words.iter().enumerate() {
        let start = at + 4 * index;
        if let Some(target) = bytes.get_mut(start..start + 4) {
            target.copy_from_slice(word);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality::test_params::quality_params;

    fn float_at(bytes: &[u8], at: usize) -> f32 {
        f32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    #[test]
    fn every_field_lands_at_its_std140_offset() {
        let params = quality_params(BayerPattern::BGGR);
        let source = SourceAddressing {
            left: 8,
            top: 4,
            row_stride_bytes: 5120,
        };
        let origin = OutputWindowOrigin { left: 6, top: 10 };
        let bytes = frame_parameter_bytes(&params, source, origin);
        assert_eq!(bytes.len() as u64, FRAME_PARAMETERS_BYTES);
        assert_eq!([u32_at(&bytes, 0), u32_at(&bytes, 4), u32_at(&bytes, 8)], [8, 4, 5120]);
        assert_eq!(float_at(&bytes, 16), params.levels.black_pattern()[0]);
        assert_eq!(float_at(&bytes, 28), params.levels.black_pattern()[3]);
        assert_eq!(float_at(&bytes, 32), params.levels.white());
        assert_eq!(float_at(&bytes, 44), params.white_balance.as_array()[2]);
        let camera_to_xyz = params.color.camera_to_xyz_d50().rows;
        assert_eq!(float_at(&bytes, 48), camera_to_xyz[0][0]);
        assert_eq!(float_at(&bytes, 48 + 16 * 2 + 8), camera_to_xyz[2][2]);
        let xyz_to_scene = params.color.xyz_d50_to_scene().rows;
        assert_eq!(float_at(&bytes, 96 + 16), xyz_to_scene[1][0]);
        let gamut = params.gamut_compression.parameters();
        assert_eq!(float_at(&bytes, 144 + 12), gamut.power);
        assert_eq!(float_at(&bytes, 160 + 4), gamut.scale[1]);
        let tone = params.tone.parameters();
        assert_eq!(float_at(&bytes, 176), tone.contrast);
        assert_eq!(float_at(&bytes, 188), tone.hue_preservation);
        assert_eq!(u32_at(&bytes, 192), 0, "прежняя основа — обрезка по 1,0");
        assert_eq!([u32_at(&bytes, 208), u32_at(&bytes, 212)], [6, 10]);
    }

    #[test]
    fn cfa_codes_match_shader_table() {
        assert_eq!(CfaCode::from_pattern(BayerPattern::RGGB).shader_value(), 0);
        assert_eq!(CfaCode::from_pattern(BayerPattern::GRBG).shader_value(), 1);
        assert_eq!(CfaCode::from_pattern(BayerPattern::GBRG).shader_value(), 2);
        assert_eq!(CfaCode::from_pattern(BayerPattern::BGGR).shader_value(), 3);
    }

    #[test]
    fn preview_demosaic_and_old_version_are_refused() {
        let mut params = quality_params(BayerPattern::RGGB);
        assert!(check_supported(&params).is_ok());
        params.demosaic = DemosaicMethod::Preview;
        assert!(matches!(
            check_supported(&params),
            Err(QualityError::UnsupportedParams { .. })
        ));
        let mut params = quality_params(BayerPattern::RGGB);
        params.version = isp_model::params::IspParamsVersion(0);
        assert!(matches!(
            check_supported(&params),
            Err(QualityError::UnsupportedParams { .. })
        ));
    }

    #[test]
    fn unsupported_output_profiles_are_refused_before_recording() {
        use isp_model::output::{OutputBitDepth, OutputProfile, OutputRendering, UnsupportedOutputProfile};
        let supported = quality_params(BayerPattern::RGGB);
        for (profile, expected) in [
            (
                OutputProfile::srgb().with_rendering(OutputRendering::SceneLog),
                UnsupportedOutputProfile::Rendering(OutputRendering::SceneLog),
            ),
            (
                OutputProfile::srgb().with_rendering(OutputRendering::Hdr),
                UnsupportedOutputProfile::Rendering(OutputRendering::Hdr),
            ),
            (
                OutputProfile::srgb().with_bit_depth(OutputBitDepth::Ten),
                UnsupportedOutputProfile::BitDepth(OutputBitDepth::Ten),
            ),
        ] {
            let params = IspParams {
                output_profile: profile,
                ..supported.clone()
            };
            assert!(
                matches!(
                    check_supported(&params),
                    Err(QualityError::UnsupportedOutputProfile(error)) if error == expected
                ),
                "{profile:?}"
            );
        }
        assert!(check_supported(&supported).is_ok());
    }
}
