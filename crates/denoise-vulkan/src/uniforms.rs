//! Uniform-блок кадра временного слоя (`TemporalFrame` в `shaders/temporal_frame.glsl`, std140, 9 строк по 16 байт).
//! Строится только из решения учёта и параметров слоя: шейдер не знает ни учёта, ни модели шума как типов.

use denoise_model::{ClampParams, FoldAlignment, FoldPlan, NoiseCheckParams, TemporalParams, TemporalVariant};

use crate::layout::HistoryLayout;

/// Размер блока, байт.
pub const FRAME_UNIFORM_BYTES: u64 = 144;

/// Слово «совмещение — тождество» (`TEMPORAL_ALIGNMENT_IDENTITY`).
const ALIGNMENT_IDENTITY_WORD: u32 = 0;
/// Слово «совмещение — гомография» (`TEMPORAL_ALIGNMENT_TRANSFORM`).
const ALIGNMENT_TRANSFORM_WORD: u32 = 1;

/// Чем заполнить блок: начало памяти (выборки и модели шума нет) или сложение по плану учёта.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FrameUniformSource<'a> {
    Restart,
    Fold(&'a FoldPlan),
}

/// Байты блока кадра.
pub(crate) fn frame_uniform_bytes(
    source: FrameUniformSource<'_>,
    layout: &HistoryLayout,
    variant: &TemporalVariant,
    params: &TemporalParams,
) -> [u8; FRAME_UNIFORM_BYTES as usize] {
    let mut rows = Rows::default();
    // При начале памяти перенос, модель шума и множитель экспозиции шейдер не читает: тождество, нули и r = 1.
    let (matrix, alignment_word, noise, ratio) = match source {
        FrameUniformSource::Restart => (IDENTITY, ALIGNMENT_IDENTITY_WORD, [[0.0; 2]; 4], 1.0),
        FrameUniformSource::Fold(plan) => {
            let (matrix, word) = match plan.alignment {
                FoldAlignment::AssumedStatic => (IDENTITY, ALIGNMENT_IDENTITY_WORD),
                FoldAlignment::Motion { transform, .. } => (transform.matrix(), ALIGNMENT_TRANSFORM_WORD),
            };
            let noise = plan
                .noise
                .shader_coefficients()
                .map(|channel| [channel.shot, channel.read]);
            // f64 → f32: множитель экспозиции — отношение выдержек × ISO, точности f32 с запасом.
            (matrix, word, noise, plan.exposure_ratio.value() as f32)
        }
    };
    for row in matrix {
        // f64 → f32: перенос в пикселях плоскости до 4096 — ошибка ≤ 2,4·10⁻⁴ пикселя (записано в отчёте).
        rows.vec4([row[0] as f32, row[1] as f32, row[2] as f32, 0.0]);
    }
    rows.vec4(noise.map(|channel| channel[0]));
    rows.vec4(noise.map(|channel| channel[1]));
    let [knobs, knobs_extra] = variant_knobs(variant);
    rows.vec4(knobs);
    // f64 → f32: порог насыщения — доля белого (0,99), точности f32 с запасом.
    rows.vec4([ratio, params.limit.frames(), params.saturation.level() as f32, 0.0]);
    let extent = layout.extent();
    rows.uvec4([extent.width, extent.height, alignment_word, 0]);
    rows.vec4(knobs_extra);
    rows.finish()
}

/// Две строки ручек варианта (`knobs`, `knobs_extra`; смысл строк — у варианта, см. `temporal_frame.glsl`).
fn variant_knobs(variant: &TemporalVariant) -> [[f32; 4]; 2] {
    match variant {
        TemporalVariant::NoiseModelCheck(NoiseCheckParams {
            strength,
            strictness,
            shadow_strictness,
            shadow_level,
        }) => [
            [
                strength.value(),
                strictness.sigmas(),
                shadow_strictness.multiplier(),
                shadow_level.fraction_of_white(),
            ],
            [0.0; 4],
        ],
        TemporalVariant::NeighbourhoodClamp(ClampParams {
            strength,
            box_width,
            count_drop,
            shadow_box_width,
            shadow_level,
        }) => [
            [
                strength.value(),
                box_width.sigmas(),
                count_drop.sigmas(),
                shadow_box_width.multiplier(),
            ],
            [shadow_level.fraction_of_white(), 0.0, 0.0, 0.0],
        ],
    }
}

/// Тождественная гомография.
const IDENTITY: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Писатель строк std140 по 16 байт (`little-endian`, как читает GPU на обеих целях).
#[derive(Default)]
struct Rows {
    bytes: Vec<u8>,
}

impl Rows {
    fn vec4(&mut self, values: [f32; 4]) {
        self.bytes.extend(values.iter().flat_map(|value| value.to_le_bytes()));
    }

    fn uvec4(&mut self, values: [u32; 4]) {
        self.bytes.extend(values.iter().flat_map(|value| value.to_le_bytes()));
    }

    fn finish(self) -> [u8; FRAME_UNIFORM_BYTES as usize] {
        let mut block = [0u8; FRAME_UNIFORM_BYTES as usize];
        // Строк ровно 9 по построению `frame_uniform_bytes`; лишнее не копируется, недостача — нули.
        let length = self.bytes.len().min(block.len());
        block[..length].copy_from_slice(&self.bytes[..length]);
        block
    }
}

#[cfg(test)]
mod tests {
    use ash::vk;
    use denoise_model::{AccumulationLimit, AlignmentTolerance, HistorySampler, SaturationLevel};

    use super::*;
    use crate::layout::HistoryPrecision;

    fn word(bytes: &[u8], index: usize) -> [u8; 4] {
        [
            bytes[index * 4],
            bytes[index * 4 + 1],
            bytes[index * 4 + 2],
            bytes[index * 4 + 3],
        ]
    }

    #[test]
    fn restart_block_carries_identity_unit_ratio_knobs_and_shape() {
        let layout = HistoryLayout::new(vk::Extent2D { width: 64, height: 48 }, HistoryPrecision::F16).unwrap();
        let params = TemporalParams {
            limit: AccumulationLimit::new(12.0).unwrap(),
            sampler: HistorySampler::CatmullRom,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        };
        let variant = TemporalVariant::NoiseModelCheck(NoiseCheckParams::default());
        let bytes = frame_uniform_bytes(FrameUniformSource::Restart, &layout, &variant, &params);
        let float = |index| f32::from_le_bytes(word(&bytes, index));
        let uint = |index| u32::from_le_bytes(word(&bytes, index));
        assert_eq!([float(0), float(5), float(10)], [1.0, 1.0, 1.0], "диагональ тождества");
        assert_eq!(float(1), 0.0);
        assert_eq!(float(21), 2.0, "строгость по умолчанию");
        assert_eq!([float(24), float(25)], [1.0, 12.0], "r = 1 и предел");
        assert!((float(26) - 0.99).abs() < 1e-7);
        assert_eq!([uint(28), uint(29), uint(30)], [64, 48, ALIGNMENT_IDENTITY_WORD]);
        assert_eq!(
            [float(32), float(33)],
            [0.0, 0.0],
            "у кандидата 1 вторая строка ручек пуста"
        );
    }

    #[test]
    fn clamp_knobs_fill_both_knob_rows_in_their_documented_order() {
        let layout = HistoryLayout::new(vk::Extent2D { width: 8, height: 8 }, HistoryPrecision::F32).unwrap();
        let params = TemporalParams {
            limit: AccumulationLimit::new(8.0).unwrap(),
            sampler: HistorySampler::Nearest,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        };
        let knobs = ClampParams {
            strength: denoise_model::ClampStrength::new(0.75).unwrap(),
            box_width: denoise_model::BoxWidth::new(1.5).unwrap(),
            count_drop: denoise_model::CountDropThreshold::new(0.5).unwrap(),
            shadow_box_width: denoise_model::ShadowBoxWidth::new(2.0).unwrap(),
            shadow_level: denoise_model::ClampShadowLevel::new(0.125).unwrap(),
        };
        let variant = TemporalVariant::NeighbourhoodClamp(knobs);
        let bytes = frame_uniform_bytes(FrameUniformSource::Restart, &layout, &variant, &params);
        let float = |index| f32::from_le_bytes(word(&bytes, index));
        assert_eq!([float(20), float(21), float(22), float(23)], [0.75, 1.5, 0.5, 2.0]);
        assert_eq!([float(32), float(33), float(34), float(35)], [0.125, 0.0, 0.0, 0.0]);
    }
}
