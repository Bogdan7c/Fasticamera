//! Упаковка uniform-буферов, push-констант и чтение результатов плиток для GPU-совмещения.

use camera_motion::image_align::MosaicOrigin;
use camera_motion::image_align::TextureMissingIn;
use camera_motion::image_align::tile_fit::{
    MIN_VISIBLE_SHARE, REFERENCE_TEXTURE_SHARE, TileMeasurementOutcome, TileUnstableReason,
};
use camera_motion::{ImageAlignConfig, TargetToReference};

use crate::layout::PyramidLayout;

/// Числа статуса плитки из `tile_align_lk.comp`.
pub(crate) const STATUS_CONVERGED: u32 = 0;
pub(crate) const STATUS_NOT_CONVERGED: u32 = 1;
pub(crate) const STATUS_DEGENERATE: u32 = 2;
pub(crate) const STATUS_DIVERGED: u32 = 3;
pub(crate) const STATUS_LEFT_THE_FRAME: u32 = 4;
pub(crate) const STATUS_NO_TEXTURE_TARGET: u32 = 5;
pub(crate) const STATUS_NO_TEXTURE_REFERENCE: u32 = 6;

/// Uniform `PyramidParams` (80 байт, std140).
pub(crate) fn encode_pyramid_params(
    layout: &PyramidLayout,
    src_row_stride: u32,
    src_offset_x: u32,
    src_offset_y: u32,
    black_level: [f32; 4],
) -> [u8; 80] {
    let l0 = &layout.levels[0];
    let l1 = layout.levels.get(1);
    let (l1_width, l1_height, l1_offset_pixels) =
        l1.map_or((0, 0, 0), |lvl| (lvl.width, lvl.height, lvl.offset_pixels));
    let l2 = layout.levels.get(2);
    let (l2_width, l2_height, l2_offset_pixels) =
        l2.map_or((0, 0, 0), |lvl| (lvl.width, lvl.height, lvl.offset_pixels));
    let black_sum: f32 = black_level.iter().sum();
    let mut bytes = Vec::with_capacity(80);
    push_u32s(
        &mut bytes,
        &[
            layout.mosaic_width,
            layout.mosaic_height,
            src_row_stride,
            l0.offset_pixels,
            l0.width,
            l0.height,
            l1_width,
            l1_height,
            l1_offset_pixels,
            layout.grid.columns,
            layout.grid.rows,
            src_offset_x,
            src_offset_y,
            l2_width,
            l2_height,
            l2_offset_pixels,
        ],
    );
    push_f32s(&mut bytes, &[black_sum, 0.0, 0.0, 0.0]);
    bytes.try_into().unwrap_or([0_u8; 80])
}

/// Push-константы `pyramid_downsample.comp` (80 байт).
pub(crate) fn encode_downsample_push(layout: &PyramidLayout, src_level: usize, steps: usize) -> [u8; 80] {
    let src = &layout.levels[src_level];
    let mut words = [0_u32; 20];
    words[0] = src.width;
    words[1] = src.height;
    words[2] = src.offset_pixels;
    words[3] = steps as u32;
    for step in 1..=steps {
        let dst = &layout.levels[src_level + step];
        words[step * 4] = dst.width;
        words[step * 4 + 1] = dst.height;
        words[step * 4 + 2] = dst.offset_pixels;
    }
    let mut bytes = Vec::with_capacity(80);
    push_u32s(&mut bytes, &words);
    bytes.try_into().unwrap_or([0_u8; 80])
}

/// Сопрягает `seed` в относительные координаты мозаики (угол `(0, 0)`), чтобы `f32` шейдера
/// не терял точность при ненулевом [`MosaicOrigin`].
fn seed_relative_to_origin(seed: &TargetToReference, origin: MosaicOrigin) -> TargetToReference {
    if origin == MosaicOrigin::BUFFER_CORNER {
        return *seed;
    }
    let ox = f64::from(origin.left);
    let oy = f64::from(origin.top);
    let to_buf = TargetToReference::translation(ox, oy);
    let to_rel = TargetToReference::translation(-ox, -oy);
    to_buf.then(seed).then(&to_rel)
}

/// Параметры запуска `tile_align_lk.comp`.
pub(crate) struct AlignDispatchParams<'a> {
    pub layout: &'a PyramidLayout,
    pub seed: &'a TargetToReference,
    pub config: &'a ImageAlignConfig,
    pub start_level: u32,
    pub end_level: u32,
    pub check_texture_level: Option<u32>,
    pub compute_residual_noise: bool,
    pub use_capped_noise: bool,
}

/// Uniform `AlignParams` (224 байта, std140).
pub(crate) fn encode_align_params(params: &AlignDispatchParams<'_>) -> [u8; 224] {
    let seed_rel = seed_relative_to_origin(params.seed, params.layout.origin);
    let m = &seed_rel.matrix;
    let mut bytes = Vec::with_capacity(224);
    push_f32s(
        &mut bytes,
        &[
            m[0][0] as f32,
            m[0][1] as f32,
            m[0][2] as f32,
            0.0,
            m[1][0] as f32,
            m[1][1] as f32,
            m[1][2] as f32,
            0.0,
            m[2][0] as f32,
            m[2][1] as f32,
            m[2][2] as f32,
            0.0,
            params.config.convergence_px as f32,
            params.config.min_tile_information as f32,
            REFERENCE_TEXTURE_SHARE as f32,
            MIN_VISIBLE_SHARE as f32,
        ],
    );
    push_u32s(
        &mut bytes,
        &[
            params.layout.grid.columns,
            params.layout.grid.rows,
            params.start_level,
            params.end_level,
            params.config.max_iterations_per_level,
            params.check_texture_level.unwrap_or(u32::MAX),
            u32::from(params.compute_residual_noise),
            u32::from(params.use_capped_noise),
        ],
    );
    for idx in 0..8 {
        if let Some(level) = params.layout.levels.get(idx) {
            push_u32s(
                &mut bytes,
                &[
                    level.width,
                    level.height,
                    level.offset_pixels,
                    level.buffer_px_per_pixel,
                ],
            );
        } else {
            push_u32s(&mut bytes, &[0, 0, 0, 0]);
        }
    }
    bytes.try_into().unwrap_or([0_u8; 224])
}

/// Упаковывает шумы плиток в массив `vec4` (по 16 байт на плитку).
pub(crate) fn encode_tile_noise_entries(
    ref_single: &[f64],
    ref_capped: &[Option<f64>],
    target_sigmas: &[f64],
    cached_target_info: &[f64],
) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(ref_single.len() * 16);
    for (i, &single_val) in ref_single.iter().enumerate() {
        let single = single_val as f32;
        let capped = ref_capped.get(i).copied().flatten().unwrap_or(0.0) as f32;
        let tgt = target_sigmas.get(i).copied().unwrap_or(1.0) as f32;
        let info = cached_target_info.get(i).copied().unwrap_or(0.0) as f32;
        push_f32s(&mut bytes, &[single, capped, tgt, info]);
    }
    bytes
}

/// Размер одного `TileGpuResult` в байтах.
pub(crate) const TILE_RESULT_BYTES: usize = 32;

/// Декодирует ответ плитки `index` из сырого буфера результатов.
pub(crate) fn decode_tile_result(
    bytes: &[u8],
    index: usize,
    cached_target_info: Option<f64>,
) -> TileMeasurementOutcome {
    let base = index * TILE_RESULT_BYTES;
    let off_x = read_f32(bytes, base) as f64;
    let off_y = read_f32(bytes, base + 4) as f64;
    let target_info_gpu = read_f32(bytes, base + 24) as f64;
    let status = read_u32(bytes, base + 28);
    let target_info = cached_target_info.unwrap_or(target_info_gpu);

    match status {
        STATUS_CONVERGED => TileMeasurementOutcome::Measured {
            offset: (off_x, off_y),
            confidence: target_info,
        },
        STATUS_NOT_CONVERGED => TileMeasurementOutcome::Unstable(TileUnstableReason::NotConverged),
        STATUS_DEGENERATE => TileMeasurementOutcome::Unstable(TileUnstableReason::Degenerate),
        STATUS_DIVERGED => TileMeasurementOutcome::Unstable(TileUnstableReason::Diverged),
        STATUS_LEFT_THE_FRAME => TileMeasurementOutcome::LeftTheFrame,
        STATUS_NO_TEXTURE_TARGET => TileMeasurementOutcome::NoTexture(TextureMissingIn::Target),
        STATUS_NO_TEXTURE_REFERENCE => TileMeasurementOutcome::NoTexture(TextureMissingIn::Reference),
        _ => TileMeasurementOutcome::Unstable(TileUnstableReason::Diverged),
    }
}

fn push_u32s(out: &mut Vec<u8>, values: &[u32]) {
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn push_f32s(out: &mut Vec<u8>, values: &[f32]) {
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn read_f32(bytes: &[u8], offset: usize) -> f32 {
    let slice: [u8; 4] = bytes[offset..offset + 4].try_into().unwrap_or([0; 4]);
    f32::from_le_bytes(slice)
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    let slice: [u8; 4] = bytes[offset..offset + 4].try_into().unwrap_or([0; 4]);
    u32::from_le_bytes(slice)
}
