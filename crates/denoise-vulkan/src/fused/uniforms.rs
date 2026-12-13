//! Uniform-блок слитого шумодава (`FusedFrame` в `shaders/fused_common.glsl`,
//! std140, 18 строк × 16 байт = 288 байт).

use ash::vk;
use denoise_model::anchored::{AnchorStep, DN_SCALE, MAX_ENCODABLE_COUNT};
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::spatial::SpatialParams;
use denoise_model::{FoldPlan, NoiseCheckParams, NoiseThresholds, PlaneTransform, TemporalParams};

use super::grid_carry::CarriedFrames;

/// Размер uniform-блока `FusedFrame`, байт.
pub const FUSED_UNIFORM_BYTES: u64 = 18 * 16;
/// Индекс строки `vec4` поля `extent_and_flags` (`.z` = `is_restart`) в `FusedFrame`.
pub const FUSED_UNIFORM_EXTENT_FLAGS_VEC4_OFFSET: u32 = 0;
/// Начальный индекс трёх строк `vec4` гомографии `anchor_to_frame_row0..2` в `FusedFrame`.
pub const FUSED_UNIFORM_ANCHOR_TO_FRAME_VEC4_OFFSET: u32 = 8;
/// Начальный индекс трёх строк `vec4` гомографии `frame_to_anchor_row0..2` в `FusedFrame`.
pub const FUSED_UNIFORM_FRAME_TO_ANCHOR_VEC4_OFFSET: u32 = 11;

/// Режим кадра для упаковки uniform-блока `FusedFrame`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FusedUniformStep<'a> {
    Restart,
    Fold {
        plan: &'a FoldPlan,
        step: &'a AnchorStep,
    },
    /// Мягкая перевязка якоря (`extent_and_flags.z = 2`): текущий кадр становится новой
    /// сеткой якоря, а `frame_to_anchor` отображает его в прежнюю память для переноса `CR5`.
    SoftRebase {
        plan: &'a FoldPlan,
        step: &'a AnchorStep,
        /// Что лежит в переносимой памяти (размер прежней сетки и предел веса накопления).
        memory: RebasedMemory,
    },
}

/// Переносимая память шага `SoftRebase`: где в ней есть данные и сколько кадров накопления она сохраняет.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RebasedMemory {
    /// Размер сетки, в которой лежит прежняя память, в ячейках `2×2`: за её пределами памяти нет. При перевязке по
    /// крену это размер текущей сетки; при переносе между сетками превью — размер ПРЕЖНЕЙ.
    pub active_cells: (u32, u32),
    /// Предел веса накопления перенесённой памяти.
    pub carried: CarriedFrames,
}

/// Все параметры одного кадра для `FusedFrame`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FusedUniformInput<'a> {
    /// Активный размер текущего кадра в отсчётах (чётные стороны `cw*2, ch*2`).
    pub extent: vk::Extent2D,
    /// Размер текстур-ёмкости в ячейках 2×2 (для `inv_cell_size = 1.0 / texture_cells`).
    pub texture_cells: vk::Extent2D,
    /// Чётное смещение ячейкового образа внутри `isp_geometry.valid_area` (пиксели мозаики).
    pub cell_origin_in_valid_px: [u32; 2],
    pub step: FusedUniformStep<'a>,
    pub noise: &'a NoiseThresholds,
    pub hot_enabled: bool,
    pub static_map_active: bool,
    pub write_frame_counts: bool,
    pub temporal_knobs: &'a NoiseCheckParams,
    pub temporal_params: &'a TemporalParams,
    pub hot_params: &'a HotPixelParams,
    pub spatial_params: &'a SpatialParams,
}

/// Предел накопления, который уходит в шейдер: предел ручки, не больше того, что кодирует карта счёта.
pub(crate) fn effective_accumulation_limit(params: &TemporalParams) -> f32 {
    params.limit.frames().min(MAX_ENCODABLE_COUNT)
}

/// Собирает std140-блок `FusedFrame` (288 байт).
pub(crate) fn fused_uniform_bytes(input: &FusedUniformInput<'_>) -> [u8; FUSED_UNIFORM_BYTES as usize] {
    let cw = (input.extent.width / 2).max(1);
    let ch = (input.extent.height / 2).max(1);
    let tex_cw = input.texture_cells.width.max(1);
    let tex_ch = input.texture_cells.height.max(1);

    // Шумовые коэффициенты нужны и на Restart (HotPixels + Spatial), и на Fold (Temporal + HotPixels + Spatial).
    let (noise_shot, noise_read, has_noise) = match input.noise {
        NoiseThresholds::Ready(ready) => {
            let coeffs = ready.shader_coefficients();
            (coeffs.map(|c| c.shot), coeffs.map(|c| c.read), true)
        }
        NoiseThresholds::Unavailable(_) => ([0.0_f32; 4], [0.0_f32; 4], false),
    };

    // Переносимая память: на `SoftRebase` — что дал владелец, на остальных шагах не читается (размер текущей сетки).
    let rebased_memory = match input.step {
        FusedUniformStep::SoftRebase { memory, .. } => memory,
        FusedUniformStep::Restart | FusedUniformStep::Fold { .. } => RebasedMemory {
            active_cells: (cw, ch),
            carried: CarriedFrames::SOFT_REBASE,
        },
    };

    let (is_restart, shift_cells, ratio, a2f, f2a) = match input.step {
        FusedUniformStep::Restart => (
            1_u32,
            [0_i32, 0_i32],
            1.0_f32,
            PlaneTransform::IDENTITY.matrix(),
            PlaneTransform::IDENTITY.matrix(),
        ),
        FusedUniformStep::Fold { plan, step } => (
            0_u32,
            step.shift_cells,
            plan.exposure_ratio.value() as f32,
            step.anchor_to_frame.matrix(),
            step.frame_to_anchor.matrix(),
        ),
        FusedUniformStep::SoftRebase { plan, step, .. } => (
            2_u32,
            [0_i32, 0_i32],
            plan.exposure_ratio.value() as f32,
            PlaneTransform::IDENTITY.matrix(),
            step.frame_to_anchor.matrix(),
        ),
    };

    let limit = effective_accumulation_limit(input.temporal_params);
    let sat_linear = input.temporal_params.saturation.level() as f32;
    let sat_dn = sat_linear * DN_SCALE;
    let hot_active = u32::from(input.hot_enabled && has_noise);

    let mut w = UniformWriter::default();
    w.uvec4([
        input.extent.width,
        input.extent.height,
        is_restart,
        u32::from(input.static_map_active),
    ]);
    w.uvec4([
        hot_active,
        u32::from(input.write_frame_counts),
        input.cell_origin_in_valid_px[0],
        input.cell_origin_in_valid_px[1],
    ]);
    w.uvec4([shift_cells[0] as u32, shift_cells[1] as u32, cw, ch]);
    w.vec4([1.0 / tex_cw as f32, 1.0 / tex_ch as f32, ratio, 1.0 / ratio]);
    w.vec4([
        limit,
        sat_dn,
        input.temporal_knobs.strength.value(),
        input.temporal_knobs.strictness.sigmas(),
    ]);
    w.vec4([
        input.temporal_knobs.shadow_strictness.multiplier(),
        input.temporal_knobs.shadow_level.fraction_of_white(),
        sat_linear,
        input.spatial_params.fresh_boost.value(),
    ]);
    w.vec4(noise_shot);
    w.vec4(noise_read);
    for row in a2f {
        w.vec4([row[0] as f32, row[1] as f32, row[2] as f32, 0.0]);
    }
    for row in f2a {
        w.vec4([row[0] as f32, row[1] as f32, row[2] as f32, 0.0]);
    }
    w.vec4([
        input.hot_params.hot_sigma.sigmas(),
        input.hot_params.cold_sigma.sigmas(),
        input.hot_params.point_protect_sigma.sigmas(),
        0.0,
    ]);
    w.vec4([
        input.spatial_params.luma_strength.value(),
        input.spatial_params.chroma_strength.value(),
        input.spatial_params.shadow_boost.multiplier(),
        input.spatial_params.shadow_level.fraction_of_white(),
    ]);
    w.vec4([input.spatial_params.detail_preserve.value(), 0.0, 0.0, 0.0]);
    w.vec4([
        rebased_memory.active_cells.0 as f32,
        rebased_memory.active_cells.1 as f32,
        rebased_memory.carried.frames(),
        0.0,
    ]);
    w.finish()
}

#[derive(Default)]
struct UniformWriter {
    bytes: Vec<u8>,
}

impl UniformWriter {
    fn vec4(&mut self, values: [f32; 4]) {
        self.bytes.extend(values.iter().flat_map(|v| v.to_le_bytes()));
    }

    fn uvec4(&mut self, values: [u32; 4]) {
        self.bytes.extend(values.iter().flat_map(|v| v.to_le_bytes()));
    }

    fn finish(self) -> [u8; FUSED_UNIFORM_BYTES as usize] {
        let mut out = [0_u8; FUSED_UNIFORM_BYTES as usize];
        out.copy_from_slice(&self.bytes);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use denoise_model::clip::SaturationLevel;
    use denoise_model::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
    use denoise_model::spatial::SpatialParams;

    #[test]
    fn fused_uniform_layout_matches_glsl_member_order() {
        let shader = include_str!("../../shaders/fused_common.glsl");
        let block = shader
            .split("uniform FusedFrame {")
            .nth(1)
            .and_then(|rest| rest.split("} fused_frame;").next())
            .expect("FusedFrame block");
        let members: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//") && !line.is_empty())
            .collect();
        assert_eq!(
            members,
            [
                "uvec4 extent_and_flags;",
                "uvec4 mode_flags;",
                "uvec4 anchor_shift;",
                "vec4 inv_cell_and_exposure;",
                "vec4 temporal_params;",
                "vec4 shadow_and_sat;",
                "vec4 noise_shot;",
                "vec4 noise_read;",
                "vec4 anchor_to_frame_row0;",
                "vec4 anchor_to_frame_row1;",
                "vec4 anchor_to_frame_row2;",
                "vec4 frame_to_anchor_row0;",
                "vec4 frame_to_anchor_row1;",
                "vec4 frame_to_anchor_row2;",
                "vec4 hot_thresholds;",
                "vec4 spatial_a;",
                "vec4 spatial_b;",
                "vec4 rebased_memory;",
            ]
        );
        let temporal_params = TemporalParams {
            limit: AccumulationLimit::new(16.0).unwrap(),
            sampler: HistorySampler::CatmullRom,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        };
        let bytes = fused_uniform_bytes(&FusedUniformInput {
            extent: vk::Extent2D { width: 64, height: 48 },
            texture_cells: vk::Extent2D { width: 32, height: 24 },
            cell_origin_in_valid_px: [0, 0],
            step: FusedUniformStep::Restart,
            noise: &NoiseThresholds::Unavailable(noise_model::NoModelReason::ProfileAbsent),
            hot_enabled: true,
            static_map_active: false,
            write_frame_counts: true,
            temporal_knobs: &NoiseCheckParams::default(),
            temporal_params: &temporal_params,
            hot_params: &HotPixelParams::default(),
            spatial_params: &SpatialParams::default(),
        });
        assert_eq!(bytes.len() as u64, FUSED_UNIFORM_BYTES);
        assert_eq!(FUSED_UNIFORM_EXTENT_FLAGS_VEC4_OFFSET, 0);
        assert_eq!(FUSED_UNIFORM_ANCHOR_TO_FRAME_VEC4_OFFSET, 8);
        assert_eq!(FUSED_UNIFORM_FRAME_TO_ANCHOR_VEC4_OFFSET, 11);
        // Последняя строка — переносимая память: вне `SoftRebase` это размер текущей сетки (32×24 ячейки) и прежний
        // предел веса накопления 4 кадра.
        let last_row = &bytes[bytes.len() - 16..];
        let floats: Vec<f32> = last_row
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect();
        assert_eq!(floats, [32.0, 24.0, CarriedFrames::SOFT_REBASE.frames(), 0.0]);
    }
}
