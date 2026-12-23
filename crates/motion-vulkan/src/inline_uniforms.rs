//! Конфигурация, упаковка uniform-буферов и чтение диагностики для встроенного GPU-совмещения (`motion-vulkan` 09).

use camera_contract::geometry::PixelSize;
use camera_motion::image_align::tile_fit::{MIN_TILE_SIDE_LEVEL_PX, TileBounds, TileGrid};
use camera_motion::{ImageAlignConfig, MotionConfig, TargetToReference};

use crate::error::MotionVulkanError;
use crate::inline_state::InlineAnchorMode;
use crate::layout::PyramidLayout;

/// Размер uniform-блока `SolveParams` (`tile_solve_homography.comp`), байт.
pub(crate) const SOLVE_UNIFORM_BYTES: u64 = 9 * 16;
/// Размер выходного буфера `SolveDiag` (`tile_solve_homography.comp`), байт.
pub(crate) const SOLVE_DIAG_BYTES: u64 = 80;
/// Наибольшее число плиток, помещающееся в `shared`-массивах `tile_solve_homography.comp`.
pub(crate) const INLINE_MAX_TILES: usize = 64;

/// Итог встроенного GPU-решателя гомографии на одном кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum InlineAlignStatus {
    /// Картинка сошлась и пропатчила матрицы в `FusedFrame`.
    AppliedImageFit = 0,
    /// Картинка не сошлась, но ошибка гироскопа в допуске: кадр сложится по подсказке гироскопа.
    FallbackGyro = 1,
    /// Картинка не сошлась и гироскоп неточен: решатель выставил динамический `is_restart = 1` в `FusedFrame`.
    FallbackReset = 2,
}

impl InlineAlignStatus {
    fn from_u32(value: u32) -> Self {
        match value {
            0 => Self::AppliedImageFit,
            1 => Self::FallbackGyro,
            _ => Self::FallbackReset,
        }
    }
}

/// Какая модель выбрана GPU-решателем на кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum InlineAlignModel {
    None = 0,
    Affine = 1,
    Perspective = 2,
    Translation = 3,
}

impl InlineAlignModel {
    fn from_u32(value: u32) -> Self {
        match value {
            1 => Self::Affine,
            2 => Self::Perspective,
            3 => Self::Translation,
            _ => Self::None,
        }
    }
}

/// Числа, по которым решатель в последнем раунде дожима выбрал между аффинной моделью и гомографией. Только для
/// журнала: рендер по ним ничего не решает.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InlineModelFTest {
    /// F-отношение; гомография принята, когда оно не меньше [`inline_model_f_threshold`]. Бывает и отрицательным:
    /// подгонки взвешенные, а суммы квадратов остатков — нет.
    pub f_ratio: f32,
    /// Невзвешенная сумма квадратов остатков гомографии по согласным плиткам, px².
    pub rss_perspective_px2: f32,
}

/// Порог F-отношения, с которым работает встроенный решатель (`thresholds.z` его uniform-блока): журнал пишет его в
/// заголовок записи, чтобы по числам [`InlineModelFTest`] было видно, верно ли выбрана модель.
pub fn inline_model_f_threshold() -> f64 {
    MotionConfig::default().image.perspective_significance_ratio
}

/// Диагностика GPU-решателя, собираемая асинхронно ПОСЛЕ fence слота.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InlineAlignDiagnostics {
    pub status: InlineAlignStatus,
    pub model: InlineAlignModel,
    pub usable_tiles: u32,
    pub inlier_tiles: u32,
    pub attempted_tiles: u32,
    pub required_inliers: u32,
    pub residual_px: f32,
    pub expected_error_px: f32,
    /// Разбор выбора модели; `None` — F не считался (отказ, чистый перенос, согласных мало для гомографии или одна из
    /// двух систем вырождена).
    pub model_f_test: Option<InlineModelFTest>,
    /// В `LegacyCpuOrigin`: `frame -> anchor` со сдвигом `anchor_origin_cells`;
    /// В `GpuSlidingKeyframe`: `frame -> active_keyframe` для обновления подтверждённой базы.
    pub frame_to_anchor: [[f64; 3]; 3],
    /// Выполнена ли на GPU мягкая перевязка якоря (`extent_and_flags.z = 2`).
    pub did_soft_rebase: bool,
    /// Перенесён ли ключевой кадр в `AnchorGpuState` на GPU после успешной подгонки.
    pub did_promote_kf: bool,
}

/// Строит настройки пирамиды для готового образа ячеек `2×2` (`cw*2 × ch*2` мозаики превью):
/// старт со 2-го уровня (`finest_level = 2`, 1/8 мозаики) и наибольшее число уровней `3..=5` с шириной
/// грубой плитки ≥ `MIN_TILE_SIDE_LEVEL_PX` (`4` пкс).
pub fn inline_preview_align_config(mosaic_size: PixelSize) -> ImageAlignConfig {
    let base = MotionConfig::default().image;
    let grid = TileGrid {
        columns: base.tile_columns,
        rows: base.tile_rows,
    };
    let mut chosen_levels = 3_u32;
    for candidate in (3_u32..=5).rev() {
        let coarsest_w = mosaic_size.width >> candidate;
        let coarsest_h = mosaic_size.height >> candidate;
        let fits = coarsest_w > 0
            && coarsest_h > 0
            && grid.cells().all(|cell| {
                let b = TileBounds::of_extent_cell(coarsest_w, coarsest_h, grid, cell);
                b.width().min(b.height()) >= MIN_TILE_SIDE_LEVEL_PX
            });
        if fits {
            chosen_levels = candidate;
            break;
        }
    }
    ImageAlignConfig {
        levels: chosen_levels,
        finest_level: 2.min(chosen_levels.saturating_sub(1)),
        ..base
    }
}

/// Параметры упаковки `SolveParams` для `tile_solve_homography.comp`.
pub(crate) struct SolveUniformInput<'a> {
    pub layout: &'a PyramidLayout,
    pub config: &'a ImageAlignConfig,
    pub seed: &'a TargetToReference,
    /// Точка оценки ковариационной ошибки в координатах плоскости превью (обычно главная точка).
    pub eval_point_preview: (f64, f64),
    pub alignment_tolerance_px: f64,
    pub gyro_fallback_allowed: bool,
    pub anchor_origin_cells: [i32; 2],
    pub patch_fused_enabled: bool,
    pub anchor_mode: InlineAnchorMode,
}

/// Упаковывает std140-буфер `SolveParams` (144 байта).
pub(crate) fn encode_solve_uniforms(input: &SolveUniformInput<'_>) -> [u8; SOLVE_UNIFORM_BYTES as usize] {
    let finest = &input.layout.levels[input.config.finest_level as usize];
    let scale = f64::from(input.layout.levels[0].buffer_px_per_pixel);
    let w = input.layout.levels[0].width;
    let h = input.layout.levels[0].height;
    let norm_cx = 0.5 * f64::from(w) * scale;
    let norm_cy = 0.5 * f64::from(h) * scale;
    let half_extent = (0.5 * f64::from(w.max(h)) * scale).max(1.0);

    let eval_ref = input.seed.map(camera_motion::units::BufferPoint::new(
        input.eval_point_preview.0,
        input.eval_point_preview.1,
    ));
    let eval_nx = ((eval_ref.x - norm_cx) / half_extent) as f32;
    let eval_ny = ((eval_ref.y - norm_cy) / half_extent) as f32;

    let (use_gpu_state, promote_kf, rebase_drift_px, cur_exposure) = match input.anchor_mode {
        InlineAnchorMode::LegacyCpuOrigin => (false, false, 0.0_f32, 0.0_f32),
        InlineAnchorMode::GpuSlidingKeyframe {
            promote_kf_candidate,
            rebase_corner_drift_px,
            cur_exposure_product,
        } => (true, promote_kf_candidate, rebase_corner_drift_px, cur_exposure_product),
    };
    let mut solver_flags = u32::from(input.gyro_fallback_allowed);
    if input.config.allow_translation_fallback {
        solver_flags |= 2_u32;
    }
    if use_gpu_state {
        solver_flags |= 4_u32;
    }
    if promote_kf {
        solver_flags |= 8_u32;
    }
    let packed_min_inliers =
        (input.config.min_affine_inliers & 0xffff) | ((input.config.min_translation_inliers & 0xffff) << 16);

    let m = &input.seed.matrix;
    let mut bytes = Vec::with_capacity(SOLVE_UNIFORM_BYTES as usize);
    for row in m {
        push_f32s(&mut bytes, &[row[0] as f32, row[1] as f32, row[2] as f32, 0.0]);
    }
    push_u32s(
        &mut bytes,
        &[
            input.layout.grid.columns,
            input.layout.grid.rows,
            finest.width,
            finest.height,
            finest.buffer_px_per_pixel,
            packed_min_inliers,
            input.config.min_perspective_inliers,
            solver_flags,
        ],
    );
    push_f32s(
        &mut bytes,
        &[
            input.config.outlier_threshold_px as f32,
            input.config.min_inlier_share as f32,
            input.config.perspective_significance_ratio as f32,
            input.config.residual_noise_floor_px as f32,
            input.config.expected_error_gain as f32,
            input.alignment_tolerance_px as f32,
            norm_cx as f32,
            norm_cy as f32,
        ],
    );
    push_i32s(
        &mut bytes,
        &[
            input.anchor_origin_cells[0],
            input.anchor_origin_cells[1],
            i32::from(input.patch_fused_enabled),
            cur_exposure.to_bits() as i32,
        ],
    );
    push_f32s(&mut bytes, &[half_extent as f32, eval_nx, eval_ny, rebase_drift_px]);
    bytes.try_into().unwrap_or([0_u8; SOLVE_UNIFORM_BYTES as usize])
}

/// Читает `SolveDiag` из выходного буфера GPU-решателя.
pub(crate) fn decode_solve_diagnostics(bytes: &[u8]) -> Result<InlineAlignDiagnostics, MotionVulkanError> {
    if bytes.len() < SOLVE_DIAG_BYTES as usize {
        return Err(MotionVulkanError::InvalidInputLayout {
            what: format!("размер буфера SolveDiag {} < {}", bytes.len(), SOLVE_DIAG_BYTES),
        });
    }
    let read_u32 = |off: usize| -> u32 { u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap_or([0; 4])) };
    let read_f32 = |off: usize| -> f32 { f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap_or([0; 4])) };
    let read_row = |off: usize| -> [f64; 3] {
        [
            f64::from(read_f32(off)),
            f64::from(read_f32(off + 4)),
            f64::from(read_f32(off + 8)),
        ]
    };

    let diag_flags = read_u32(44);
    // Свободные `w` строк 1 и 2 матрицы: F и RSS гомографии. Отрицательный RSS — шейдер их не считал (само F может
    // быть отрицательным, поэтому признаком служит именно сумма квадратов).
    let rss_perspective_px2 = read_f32(76);
    let model_f_test = (rss_perspective_px2 >= 0.0).then(|| InlineModelFTest {
        f_ratio: read_f32(60),
        rss_perspective_px2,
    });
    Ok(InlineAlignDiagnostics {
        status: InlineAlignStatus::from_u32(read_u32(0)),
        model: InlineAlignModel::from_u32(read_u32(4)),
        usable_tiles: read_u32(8),
        inlier_tiles: read_u32(12),
        attempted_tiles: read_u32(16),
        required_inliers: read_u32(20),
        residual_px: read_f32(24),
        expected_error_px: read_f32(28),
        model_f_test,
        frame_to_anchor: [read_row(32), read_row(48), read_row(64)],
        did_soft_rebase: (diag_flags & 1) != 0,
        did_promote_kf: (diag_flags & 2) != 0,
    })
}

fn push_u32s(out: &mut Vec<u8>, values: &[u32]) {
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn push_i32s(out: &mut Vec<u8>, values: &[i32]) {
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn push_f32s(out: &mut Vec<u8>, values: &[f32]) {
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_preview_config_handles_standard_and_small_extents() {
        for (w, h, expected_min_levels) in [(1440, 1080, 5), (1080, 1080, 5), (648, 1152, 4), (512, 384, 4)] {
            let cfg = inline_preview_align_config(PixelSize::new(w, h));
            assert!(cfg.levels >= expected_min_levels, "{w}x{h} levels={}", cfg.levels);
            assert_eq!(cfg.finest_level, 2);
            let layout = PyramidLayout::new(w, h, camera_motion::image_align::MosaicOrigin::BUFFER_CORNER, &cfg)
                .expect("пирамида строится без FrameTooSmall");
            assert_eq!(layout.first_stored_level(), 2);
        }
    }

    #[test]
    fn solve_uniforms_and_diag_roundtrip_matches_shader_offsets() {
        let cfg = inline_preview_align_config(PixelSize::new(1440, 1080));
        let layout = PyramidLayout::new(
            1440,
            1080,
            camera_motion::image_align::MosaicOrigin::BUFFER_CORNER,
            &cfg,
        )
        .unwrap();
        let packed = encode_solve_uniforms(&SolveUniformInput {
            layout: &layout,
            config: &cfg,
            seed: &TargetToReference::translation(2.0, -1.5),
            eval_point_preview: (720.0, 540.0),
            alignment_tolerance_px: 0.6,
            gyro_fallback_allowed: true,
            anchor_origin_cells: [3, -2],
            patch_fused_enabled: true,
            anchor_mode: InlineAnchorMode::LegacyCpuOrigin,
        });
        assert_eq!(packed.len() as u64, SOLVE_UNIFORM_BYTES);

        let mut diag_raw = vec![0_u8; SOLVE_DIAG_BYTES as usize];
        diag_raw[0..4].copy_from_slice(&0_u32.to_le_bytes());
        diag_raw[4..8].copy_from_slice(&2_u32.to_le_bytes());
        diag_raw[12..16].copy_from_slice(&34_u32.to_le_bytes());
        diag_raw[32..36].copy_from_slice(&1.0_f32.to_le_bytes());
        diag_raw[52..56].copy_from_slice(&1.0_f32.to_le_bytes());
        diag_raw[72..76].copy_from_slice(&1.0_f32.to_le_bytes());
        diag_raw[60..64].copy_from_slice(&(-0.5_f32).to_le_bytes());
        diag_raw[76..80].copy_from_slice(&3.25_f32.to_le_bytes());
        let decoded = decode_solve_diagnostics(&diag_raw).unwrap();
        assert_eq!(
            decoded.model_f_test,
            Some(InlineModelFTest {
                f_ratio: -0.5,
                rss_perspective_px2: 3.25
            }),
            "отрицательное F — тоже посчитанное F"
        );
        assert_eq!(decoded.status, InlineAlignStatus::AppliedImageFit);
        assert_eq!(decoded.model, InlineAlignModel::Perspective);
        assert_eq!(decoded.inlier_tiles, 34);
        assert_eq!(
            decoded.frame_to_anchor,
            [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
        );

        // «Не считался»: шейдер пишет −1 в обе свободные ячейки, матрицы это не задевает.
        diag_raw[60..64].copy_from_slice(&(-1.0_f32).to_le_bytes());
        diag_raw[76..80].copy_from_slice(&(-1.0_f32).to_le_bytes());
        let skipped = decode_solve_diagnostics(&diag_raw).unwrap();
        assert_eq!(skipped.model_f_test, None);
        assert_eq!(skipped.frame_to_anchor, decoded.frame_to_anchor);
    }
}
