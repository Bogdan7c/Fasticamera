//! Общий uniform-блок кадра пространственного слоя (`SpatialFrame` в `shaders/spatial_common.glsl`)
//! и вспомогательные функции создания compute-пайплайнов со `specialization constant` размеров группы.

use ash::vk;
use denoise_model::NoiseThresholds;
use denoise_model::spatial::SpatialParams;
use gpu_vulkan::compute::{
    BindingKind, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;

/// Размер uniform-блока `SpatialFrame` в байтах (std140, 6 строк по 16 байт).
pub const SPATIAL_FRAME_UNIFORM_BYTES: u64 = 96;

/// Режим чтения карты накопления в `SpatialFrame`: заглушка 1×1 со счётом `1.0`.
pub(crate) const SPATIAL_COUNT_SINGLE: u32 = 0;
/// Режим чтения карты накопления в `SpatialFrame`: однобайтовая `R8_UINT` размера `cw × ch`.
pub(crate) const SPATIAL_COUNT_BYTE_IMAGE: u32 = 1;

pub(crate) fn quarter_extent(extent: vk::Extent2D) -> vk::Extent2D {
    let cw = extent.width / 2;
    let ch = extent.height / 2;
    vk::Extent2D {
        width: cw.div_ceil(2),
        height: ch.div_ceil(2),
    }
}

pub(crate) fn spatial_frame_uniform_bytes(
    extent: vk::Extent2D,
    count_mode: u32,
    bypass: bool,
    params: &SpatialParams,
    noise: &NoiseThresholds,
) -> [u8; SPATIAL_FRAME_UNIFORM_BYTES as usize] {
    let cw = extent.width / 2;
    let ch = extent.height / 2;
    let q = quarter_extent(extent);
    let [shot, read] = match noise {
        NoiseThresholds::Ready(sample_noise) => {
            let coeffs = sample_noise.shader_coefficients();
            [coeffs.map(|c| c.shot), coeffs.map(|c| c.read)]
        }
        NoiseThresholds::Unavailable(_) => [[0.0; 4], [0.0; 4]],
    };

    let mut bytes = [0u8; SPATIAL_FRAME_UNIFORM_BYTES as usize];
    write_uvec4(
        &mut bytes,
        0,
        [extent.width, extent.height, count_mode, u32::from(bypass)],
    );
    write_vec4(
        &mut bytes,
        16,
        [
            params.luma_strength.value(),
            params.chroma_strength.value(),
            params.shadow_boost.multiplier(),
            params.shadow_level.fraction_of_white(),
        ],
    );
    write_vec4(
        &mut bytes,
        32,
        [
            params.detail_preserve.value(),
            params.fresh_boost.value(),
            1.0 / cw as f32,
            1.0 / ch as f32,
        ],
    );
    write_vec4(
        &mut bytes,
        48,
        [
            q.width as f32,
            q.height as f32,
            1.0 / q.width.max(1) as f32,
            1.0 / q.height.max(1) as f32,
        ],
    );
    write_vec4(&mut bytes, 64, shot);
    write_vec4(&mut bytes, 80, read);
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

pub(crate) fn create_spatial_pipeline(
    context: &GpuContext,
    label: &'static str,
    spirv: &[u8],
    bindings: &[BindingKind],
    local: LocalSize,
    push_constant_bytes: u32,
    frame_slots: usize,
) -> Result<ComputePipeline, GpuError> {
    let specialization = [
        SpecializationConstant {
            constant_id: 0,
            value: local.x.get(),
        },
        SpecializationConstant {
            constant_id: 1,
            value: local.y.get(),
        },
    ];
    ComputePipeline::new(
        context,
        &ComputePipelineDesc {
            label,
            spirv,
            bindings,
            push_constant_bytes,
            specialization: &specialization,
            frame_slots,
        },
    )
}

pub(crate) fn groups_for_extent(extent: vk::Extent2D, local: LocalSize) -> WorkgroupCount {
    WorkgroupCount::covering(extent.width, extent.height, local)
}
