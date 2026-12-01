//! Uniform-блок кадра опорной памяти (`AnchoredFrame` в `shaders/temporal_anchor_common.glsl`,
//! std140, 12 строк по 16 байт = 192 байта).

use ash::vk;
use denoise_model::anchored::{AnchorStep, DN_SCALE, MAX_ENCODABLE_COUNT};
use denoise_model::{FoldPlan, NoiseCheckParams, PlaneTransform, TemporalParams};

/// Размер uniform-блока опорной памяти, байт.
pub const ANCHORED_FRAME_UNIFORM_BYTES: u64 = 192;

/// Источник данных кадра для заполнения uniform-блока.
#[derive(Debug, Clone, Copy)]
pub(crate) enum AnchoredUniformSource<'a> {
    Restart,
    Fold { plan: &'a FoldPlan, step: &'a AnchorStep },
}

/// Заполнить std140-блок `AnchoredFrame` (192 байта).
pub(crate) fn anchored_frame_uniform_bytes(
    source: AnchoredUniformSource<'_>,
    extent: vk::Extent2D,
    knobs: &NoiseCheckParams,
    params: &TemporalParams,
) -> [u8; ANCHORED_FRAME_UNIFORM_BYTES as usize] {
    let cw = (extent.width / 2).max(1);
    let ch = (extent.height / 2).max(1);
    let (shift_cells, ratio, noise_shot, noise_read, a2f, f2a) = match source {
        AnchoredUniformSource::Restart => (
            [0i32, 0i32],
            1.0_f32,
            [0.0_f32; 4],
            [0.0_f32; 4],
            PlaneTransform::IDENTITY.matrix(),
            PlaneTransform::IDENTITY.matrix(),
        ),
        AnchoredUniformSource::Fold { plan, step } => {
            let coeffs = plan.noise.shader_coefficients();
            let shot = coeffs.map(|c| c.shot);
            let read = coeffs.map(|c| c.read);
            (
                step.shift_cells,
                plan.exposure_ratio.value() as f32,
                shot,
                read,
                step.anchor_to_frame.matrix(),
                step.frame_to_anchor.matrix(),
            )
        }
    };

    let limit = params.limit.frames().min(MAX_ENCODABLE_COUNT);
    let sat_linear = params.saturation.level() as f32;
    let sat_dn = sat_linear * DN_SCALE;

    let mut writer = Rows::default();
    writer.uvec4([
        extent.width,
        extent.height,
        shift_cells[0] as u32,
        shift_cells[1] as u32,
    ]);
    writer.vec4([1.0 / cw as f32, 1.0 / ch as f32, ratio, 1.0 / ratio]);
    writer.vec4([limit, sat_dn, knobs.strength.value(), knobs.strictness.sigmas()]);
    writer.vec4([
        knobs.shadow_strictness.multiplier(),
        knobs.shadow_level.fraction_of_white(),
        sat_linear,
        0.0,
    ]);
    writer.vec4(noise_shot);
    writer.vec4(noise_read);
    for row in a2f {
        writer.vec4([row[0] as f32, row[1] as f32, row[2] as f32, 0.0]);
    }
    for row in f2a {
        writer.vec4([row[0] as f32, row[1] as f32, row[2] as f32, 0.0]);
    }
    writer.finish()
}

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

    fn finish(self) -> [u8; ANCHORED_FRAME_UNIFORM_BYTES as usize] {
        let mut block = [0u8; ANCHORED_FRAME_UNIFORM_BYTES as usize];
        let length = self.bytes.len().min(block.len());
        block[..length].copy_from_slice(&self.bytes[..length]);
        block
    }
}

#[cfg(test)]
mod tests {
    use denoise_model::{AccumulationLimit, AlignmentTolerance, HistorySampler, SaturationLevel};

    use super::*;

    fn word(bytes: &[u8], index: usize) -> [u8; 4] {
        [
            bytes[index * 4],
            bytes[index * 4 + 1],
            bytes[index * 4 + 2],
            bytes[index * 4 + 3],
        ]
    }

    #[test]
    fn restart_uniform_encodes_extent_scale_knobs_and_identities() {
        let extent = vk::Extent2D { width: 64, height: 48 };
        let params = TemporalParams {
            limit: AccumulationLimit::new(16.0).unwrap(),
            sampler: HistorySampler::CatmullRom,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        };
        let knobs = NoiseCheckParams::default();
        let bytes = anchored_frame_uniform_bytes(AnchoredUniformSource::Restart, extent, &knobs, &params);
        let u = |idx| u32::from_le_bytes(word(&bytes, idx));
        let f = |idx| f32::from_le_bytes(word(&bytes, idx));
        assert_eq!([u(0), u(1), u(2), u(3)], [64, 48, 0, 0]);
        assert!((f(4) - 1.0 / 32.0).abs() < 1e-7);
        assert!((f(5) - 1.0 / 24.0).abs() < 1e-7);
        assert_eq!([f(6), f(7)], [1.0, 1.0]);
        assert_eq!(f(8), 16.0);
        assert!((f(9) - 0.99 * 1024.0).abs() < 1e-3);
        assert_eq!([f(24), f(29), f(34)], [1.0, 1.0, 1.0], "anchor_to_frame = I");
        assert_eq!([f(36), f(41), f(46)], [1.0, 1.0, 1.0], "frame_to_anchor = I");
    }
}
