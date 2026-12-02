//! Uniform-блок кадра коррекции горячих пикселей (`HotPixelFrame` в `shaders/hot_pixel_correct.comp`, 64 байта).

use ash::vk;
use denoise_model::NoiseThresholds;
use denoise_model::hot_pixels::HotPixelParams;

/// Размер uniform-блока кадра в байтах (4 строки std140 по 16 байт).
pub const HOT_PIXEL_FRAME_UNIFORM_BYTES: u64 = 64;

/// Байты uniform-блока для одного кадра.
pub(crate) fn hot_pixel_uniform_bytes(
    extent: vk::Extent2D,
    params: &HotPixelParams,
    noise: &NoiseThresholds,
    static_map_active: bool,
    enabled: bool,
) -> [u8; HOT_PIXEL_FRAME_UNIFORM_BYTES as usize] {
    let coeffs = match noise {
        NoiseThresholds::Ready(sample_noise) => Some(sample_noise.shader_coefficients()),
        NoiseThresholds::Unavailable(_) => None,
    };
    let bypass = !enabled || coeffs.is_none();
    let [shot, read] = match coeffs {
        Some(c) => [c.map(|ch| ch.shot), c.map(|ch| ch.read)],
        None => [[0.0; 4], [0.0; 4]],
    };

    let mut bytes = [0u8; HOT_PIXEL_FRAME_UNIFORM_BYTES as usize];
    write_uvec4(
        &mut bytes,
        0,
        [
            extent.width,
            extent.height,
            u32::from(bypass),
            u32::from(static_map_active && !bypass),
        ],
    );
    write_vec4(
        &mut bytes,
        16,
        [
            params.hot_sigma.sigmas(),
            params.cold_sigma.sigmas(),
            params.point_protect_sigma.sigmas(),
            0.0,
        ],
    );
    write_vec4(&mut bytes, 32, shot);
    write_vec4(&mut bytes, 48, read);
    bytes
}

fn write_uvec4(bytes: &mut [u8], offset: usize, values: [u32; 4]) {
    for (i, word) in values.into_iter().enumerate() {
        let pos = offset + i * 4;
        bytes[pos..pos + 4].copy_from_slice(&word.to_le_bytes());
    }
}

fn write_vec4(bytes: &mut [u8], offset: usize, values: [f32; 4]) {
    for (i, val) in values.into_iter().enumerate() {
        let pos = offset + i * 4;
        bytes[pos..pos + 4].copy_from_slice(&val.to_le_bytes());
    }
}
