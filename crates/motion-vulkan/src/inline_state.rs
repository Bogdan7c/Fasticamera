//! Общее GPU-состояние опорного якоря и вспомогательные структуры кольца ключевых кадров
//! для встроенного совмещения [`super::inline_session::InlineAlignmentSession`].
//!
//! Убирает синхронное ожидание CPU: `tile_solve_homography.comp` читает и обновляет
//! накопленную гомографию `keyframe -> anchor`, целочисленный сдвиг окна, эталонную
//! экспозицию и флаг валидности прямо на GPU между кадрами.

use ash::vk;
use camera_motion::ImageAlignConfig;
use gpu_vulkan::compute::{BindingWrite, DescriptorResource, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampStage};
use gpu_vulkan::host_buffer::HostBuffer;

use crate::error::MotionVulkanError;
use crate::histogram::HISTOGRAM_BINS;
use crate::inline_pipelines::InlinePipelines;
use crate::layout::PyramidLayout;
use crate::pyramid::{GpuLumaPyramid, downsample_groups};
use crate::uniforms::{encode_downsample_push, encode_pyramid_params};

/// Строгий std430-размер буфера `AnchorGpuState`: пять строк `vec4`/`ivec4` (80 байт).
pub const ANCHOR_GPU_STATE_BYTES: u64 = 5 * 16;

/// Режим работы [`super::inline_session::InlineAlignmentRequest`] с состоянием опоры и ключевым кадром.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum InlineAnchorMode {
    /// Классический режим совместимости (CPU передаёт `anchor_origin_cells` и отслеживает позу сам).
    #[default]
    LegacyCpuOrigin,
    /// Автономный режим GPU (`AnchorGpuState`): скользящий ключевой кадр с zero-copy свопом,
    /// 2-DOF перенос на узкой фактуре и мягкая перевязка `SoftRebase` при дрейфе углов > `rebase_corner_drift_px`.
    GpuSlidingKeyframe {
        /// Сделать текущий кадр новым ключевым кадром после успешной подгонки (`keyframe_to_anchor` обновится на GPU).
        promote_kf_candidate: bool,
        /// Порог дрейфа углов от текущего окна опоры для мягкой перевязки `SoftRebase` (`<= 0` — выключено).
        rebase_corner_drift_px: f32,
        /// Произведение `exposure_sec * iso` текущего кадра для согласования экспозиции на GPU (`<= 0` — не трогать).
        cur_exposure_product: f32,
    },
}

/// CPU-зеркало `AnchorStateBuf` в `tile_noise_from_hist.comp` и `tile_solve_homography.comp` (`std430`, 80 байт).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnchorGpuState {
    pub kf_to_anchor_0: [f32; 4],
    pub kf_to_anchor_1: [f32; 4],
    pub kf_to_anchor_2: [f32; 4],
    /// `[origin_cells_x, origin_cells_y, valid (0/1), epoch]`
    pub origin_and_valid: [i32; 4],
    /// `[anchor_exposure_product, 0, 0, 0]`
    pub exposure_and_pad: [f32; 4],
}

/// Устойчивый storage-буфер состояния опоры на GPU (`AnchorGpuState`).
pub(crate) struct AnchorGpuStateBuffer {
    buffer: DeviceBuffer,
}

impl AnchorGpuStateBuffer {
    pub(crate) fn new(context: &GpuContext) -> Result<Self, MotionVulkanError> {
        let buffer = DeviceBuffer::new(context, ANCHOR_GPU_STATE_BYTES)?;
        // Начинаем с нулевого (невалидного `valid = 0`) состояния; первый `record_anchor` выставит `I, valid = 1`.
        buffer.upload_blocking(&[0_u8; ANCHOR_GPU_STATE_BYTES as usize])?;
        Ok(Self { buffer })
    }

    pub(crate) fn read_write_binding(&self) -> gpu_vulkan::compute::DescriptorResource {
        self.buffer.read_write_binding()
    }

    pub(crate) fn size_bytes(&self) -> u64 {
        self.buffer.size_bytes()
    }

    pub(crate) fn read_back_blocking(&self) -> Result<AnchorGpuState, GpuError> {
        let bytes = self.buffer.read_back_blocking()?;
        Ok(decode_anchor_gpu_state(&bytes))
    }
}

pub(crate) fn decode_anchor_gpu_state(bytes: &[u8]) -> AnchorGpuState {
    let f = |off: usize| f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap_or([0; 4]));
    let i = |off: usize| i32::from_le_bytes(bytes[off..off + 4].try_into().unwrap_or([0; 4]));
    AnchorGpuState {
        kf_to_anchor_0: [f(0), f(4), f(8), f(12)],
        kf_to_anchor_1: [f(16), f(20), f(24), f(28)],
        kf_to_anchor_2: [f(32), f(36), f(40), f(44)],
        origin_and_valid: [i(48), i(52), i(56), i(60)],
        exposure_and_pad: [f(64), f(68), f(72), f(76)],
    }
}

/// Целевой режим шейдера `tile_noise_from_hist.comp`.
#[derive(Clone, Copy)]
pub(crate) enum NoiseHistTarget {
    Anchor { epoch: u32, cur_exposure_product: f32 },
    SlotPair,
}

pub(crate) fn encode_noise_hist_push(target: NoiseHistTarget, base_noise_floor: f32) -> [u8; 16] {
    let (mode, epoch, exposure) = match target {
        NoiseHistTarget::Anchor {
            epoch,
            cur_exposure_product,
        } => (0_u32, epoch, cur_exposure_product),
        NoiseHistTarget::SlotPair => (1_u32, 0_u32, 0.0_f32),
    };
    let mut out = [0_u8; 16];
    out[0..4].copy_from_slice(&mode.to_le_bytes());
    out[4..8].copy_from_slice(&base_noise_floor.to_le_bytes());
    out[8..12].copy_from_slice(&epoch.to_le_bytes());
    out[12..16].copy_from_slice(&exposure.to_le_bytes());
    out
}

pub(crate) struct PyramidBuildTarget<'a> {
    pub pyr_uniforms: &'a mut HostBuffer,
    pub pyr_noise_hist: &'a DeviceBuffer,
    pub tile_noise: &'a DeviceBuffer,
    pub dst_pyr: &'a DeviceBuffer,
    pub anchor_noise_in: &'a DeviceBuffer,
    pub anchor_noise_out: &'a DeviceBuffer,
    pub anchor_state: &'a AnchorGpuStateBuffer,
}

pub(crate) fn ensure_pyramid_slot(
    context: &GpuContext,
    slot_pyr: &mut Option<GpuLumaPyramid>,
    layout: &PyramidLayout,
    config: &ImageAlignConfig,
) -> Result<(), MotionVulkanError> {
    let needs_alloc = slot_pyr.as_ref().is_none_or(|p| !p.layout.matches(layout, config));
    if needs_alloc {
        let buffer = DeviceBuffer::new(context, layout.buffer_bytes())?;
        let tile_count = layout.grid.tile_count();
        *slot_pyr = Some(GpuLumaPyramid {
            layout: layout.clone(),
            buffer,
            tile_noise_base: vec![0.0; tile_count],
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "общая запись пирамиды L2..Lk + шума из гистограммы"
)]
pub(crate) fn record_cell_pyramid_and_noise(
    context: &GpuContext,
    pipelines: &mut InlinePipelines,
    timestamps: &mut GpuTimestamps,
    command_buffer: vk::CommandBuffer,
    frame_slot: usize,
    layout: &PyramidLayout,
    packed_cell_dn: DescriptorResource,
    target: PyramidBuildTarget<'_>,
    target_mode: NoiseHistTarget,
    tile_count: usize,
) -> Result<(), MotionVulkanError> {
    let params_bytes = encode_pyramid_params(layout, 0, 0, 0, [0.0; 4]);
    target.pyr_uniforms.write_bytes(0, &params_bytes)?;
    let hist_bytes = (tile_count * HISTOGRAM_BINS * 4) as u64;
    target
        .pyr_noise_hist
        .record_clear_for_compute(command_buffer, hist_bytes)?;

    pipelines.base_cell_dn_l2.bind(
        frame_slot,
        &[
            BindingWrite {
                binding: 0,
                resource: packed_cell_dn,
            },
            BindingWrite {
                binding: 1,
                resource: target.dst_pyr.read_write_binding(),
            },
            BindingWrite {
                binding: 2,
                resource: target.pyr_uniforms.binding(),
            },
            BindingWrite {
                binding: 3,
                resource: target.pyr_noise_hist.read_write_binding(),
            },
        ],
    )?;
    let l0 = &layout.levels[0];
    let base_groups = WorkgroupCount::covering(
        l0.width.div_ceil(2).max(1),
        l0.height.div_ceil(2).max(1),
        pipelines.local_16x16,
    );
    pipelines
        .base_cell_dn_l2
        .record_dispatch(command_buffer, frame_slot, &[], base_groups)?;
    timestamps
        .record_point(command_buffer, frame_slot, 1, TimestampStage::ComputeShaderDone)
        .map_err(MotionVulkanError::Gpu)?;
    record_compute_pass_dependency(context, command_buffer);

    // Даунсэмпл L2 -> L3 -> L4 и декодирование MAD-шума идут над непересекающимися буферами.
    let level_count = layout.levels.len();
    let mut src_level = 2_usize;
    if src_level + 1 < level_count {
        pipelines.downsample.bind(
            frame_slot,
            &[BindingWrite {
                binding: 0,
                resource: target.dst_pyr.read_write_binding(),
            }],
        )?;
        while src_level + 1 < level_count {
            let steps = (level_count - 1 - src_level).min(4);
            let push = encode_downsample_push(layout, src_level, steps);
            let dst1 = &layout.levels[src_level + 1];
            let groups = downsample_groups(dst1.width, dst1.height, pipelines.local_16x16);
            pipelines
                .downsample
                .record_dispatch(command_buffer, frame_slot, &push, groups)?;
            src_level += steps;
            if src_level + 1 < level_count {
                record_compute_pass_dependency(context, command_buffer);
            }
        }
    }
    timestamps
        .record_point(command_buffer, frame_slot, 2, TimestampStage::ComputeShaderDone)
        .map_err(MotionVulkanError::Gpu)?;

    pipelines.tile_noise_from_hist.bind(
        frame_slot,
        &[
            BindingWrite {
                binding: 0,
                resource: target.pyr_noise_hist.read_only_binding(),
            },
            BindingWrite {
                binding: 1,
                resource: target.anchor_noise_in.read_only_binding(),
            },
            BindingWrite {
                binding: 2,
                resource: target.anchor_noise_out.read_write_binding(),
            },
            BindingWrite {
                binding: 3,
                resource: target.tile_noise.read_write_binding(),
            },
            BindingWrite {
                binding: 4,
                resource: target.anchor_state.read_write_binding(),
            },
        ],
    )?;
    let push = encode_noise_hist_push(
        target_mode,
        camera_motion::image_align::tile_fit::BASE_NOISE_FLOOR as f32,
    );
    pipelines.tile_noise_from_hist.record_dispatch(
        command_buffer,
        frame_slot,
        &push,
        WorkgroupCount {
            x: tile_count as u32,
            y: 1,
            z: 1,
        },
    )?;
    timestamps
        .record_point(command_buffer, frame_slot, 3, TimestampStage::ComputeShaderDone)
        .map_err(MotionVulkanError::Gpu)?;
    Ok(())
}
