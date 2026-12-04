//! Пирамида яркости кадра в памяти GPU (`DeviceBuffer`) и её построение compute-проходами.

use ash::vk;
use camera_motion::image_align::{LumaLevel, MosaicOrigin, MosaicView};
use camera_motion::units::BufferPoint;
use gpu_vulkan::compute::{BindingWrite, DescriptorResource, LocalSize, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;

use crate::error::MotionVulkanError;
use crate::histogram::{HISTOGRAM_BINS, base_noise_sigma_from_histogram};
use crate::layout::PyramidLayout;
use crate::pipelines::MotionPipelines;
use crate::uniforms::{encode_downsample_push, encode_pyramid_params};

/// Источник мозаики для построения пирамиды на GPU.
#[derive(Debug, Clone, Copy)]
pub enum PyramidInput<'a> {
    /// Упакованный RAW10 на стороне GPU (`MosaicSource::PackedRaw10`), как у камеры и стенда насыщения.
    PackedRaw10 {
        /// Описание буфера RAW10 в видеопамяти.
        source: MosaicSource,
        /// Уровень чёрного по четырём фазам мозаики BGGR/RGGB (покадрово передаётся как `[f32; 4]`).
        black_level: [f32; 4],
    },
    /// Sampled `R16_UINT` изображение на стороне GPU (`MosaicSource::SampledR16`).
    SampledR16 {
        /// Описание текстуры RAW16 в видеопамяти.
        source: MosaicSource,
        /// Уровень чёрного по четырём фазам мозаики BGGR/RGGB.
        black_level: [f32; 4],
    },
    /// Распакованный срез отсчётов `u16` (для тестов паритета и серий).
    UnpackedU16(MosaicView<'a>),
}

/// Тип источника для выбора базового compute-пайплайна пирамиды.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PyramidSourceKind {
    Raw10,
    SampledR16,
    UnpackedU16,
}

/// Пирамида яркости кадра в видеопамяти GPU.
pub struct GpuLumaPyramid {
    pub(crate) layout: PyramidLayout,
    pub(crate) buffer: DeviceBuffer,
    pub(crate) tile_noise_base: Vec<f64>,
}

impl GpuLumaPyramid {
    /// Разметка уровней и сетки, под которую построена пирамида.
    pub fn layout(&self) -> &PyramidLayout {
        &self.layout
    }

    /// Буфер уровней пирамиды на GPU.
    pub fn buffer(&self) -> &DeviceBuffer {
        &self.buffer
    }

    /// Оценённый шум плиток на уровне 0 (по гистограмме вторых разностей).
    pub fn tile_noise_base(&self) -> &[f64] {
        &self.tile_noise_base
    }

    /// Память пирамиды на GPU, байт.
    pub fn memory_bytes(&self) -> u64 {
        self.buffer.size_bytes()
    }

    /// Загружает уровень `level_index` на CPU (для тестов паритета с эталоном `camera-motion`).
    pub fn read_level_blocking(&self, level_index: usize) -> Result<LumaLevel, MotionVulkanError> {
        let level = self
            .layout
            .levels
            .get(level_index)
            .ok_or_else(|| MotionVulkanError::InvalidInputLayout {
                what: format!("уровень {level_index} отсутствует в пирамиде"),
            })?;
        if !level.stored_in_buffer {
            return Err(MotionVulkanError::InvalidInputLayout {
                what: format!("уровень {} не сохраняется в буфере при finest_level > 0", level_index),
            });
        }
        let all_bytes = self.buffer.read_back_blocking()?;
        let start_byte = level.offset_pixels as usize * 4;
        let count = level.width as usize * level.height as usize;
        let end_byte = start_byte + count * 4;
        if end_byte > all_bytes.len() {
            return Err(MotionVulkanError::InvalidInputLayout {
                what: "размер прочитанного буфера пирамиды меньше ожидаемого".to_owned(),
            });
        }
        let pixels: Vec<f32> = all_bytes[start_byte..end_byte]
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        Ok(LumaLevel {
            width: level.width,
            height: level.height,
            pixels,
            buffer_px_per_pixel: f64::from(level.buffer_px_per_pixel),
            origin_in_buffer: BufferPoint::new(f64::from(self.layout.origin.left), f64::from(self.layout.origin.top)),
        })
    }
}

/// Упаковывает `u16` мозаику в `HostBuffer` (два отсчёта в слове `u32`).
pub(crate) fn upload_u16_mosaic(
    context: &GpuContext,
    view: &MosaicView<'_>,
) -> Result<(HostBuffer, u32, u32, u32), MotionVulkanError> {
    let valid = view.width > 0
        && view.height > 0
        && view.width.is_multiple_of(2)
        && view.height.is_multiple_of(2)
        && view.row_stride >= view.width;
    if !valid {
        return Err(MotionVulkanError::Align(camera_motion::ImageFailure::FrameTooSmall));
    }
    let required_samples = (view.height as usize - 1)
        .checked_mul(view.row_stride as usize)
        .and_then(|r| r.checked_add(view.width as usize))
        .ok_or(MotionVulkanError::Align(camera_motion::ImageFailure::FrameTooSmall))?;
    if view.samples.len() < required_samples {
        return Err(MotionVulkanError::Align(camera_motion::ImageFailure::FrameTooSmall));
    }
    let padded_samples = required_samples.next_multiple_of(2);
    let byte_len = (padded_samples * 2).max(4) as u64;
    let mut bytes = Vec::with_capacity(byte_len as usize);
    for &sample in &view.samples[..required_samples] {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    while bytes.len() < byte_len as usize {
        bytes.push(0);
    }
    let mut host = HostBuffer::new(context, byte_len, HostBufferUsage::ReadOnlyStorage)?;
    host.write_bytes(0, &bytes)?;
    Ok((host, view.row_stride, 0, 0))
}

/// Проверяет RAW10 `MosaicSource` и возвращает дескриптор, ширину, высоту и шаг строки в байтах.
pub(crate) fn validate_raw10_source(
    source: &MosaicSource,
) -> Result<(DescriptorResource, u32, u32, u32), MotionVulkanError> {
    let (binding, kind, width, height, row_stride_bytes) = validate_mosaic_source(source)?;
    match kind {
        PyramidSourceKind::Raw10 => Ok((binding, width, height, row_stride_bytes)),
        PyramidSourceKind::SampledR16 | PyramidSourceKind::UnpackedU16 => Err(MotionVulkanError::InvalidInputLayout {
            what: "ожидался источник PackedRaw10".to_owned(),
        }),
    }
}

/// Проверяет `MosaicSource` (RAW10 или SampledR16) и возвращает дескриптор, вид, геометрию и шаг.
pub(crate) fn validate_mosaic_source(
    source: &MosaicSource,
) -> Result<(DescriptorResource, PyramidSourceKind, u32, u32, u32), MotionVulkanError> {
    match *source {
        MosaicSource::PackedRaw10 {
            buffer,
            size_bytes,
            row_stride_bytes,
            width,
            height,
            ..
        } => {
            if width == 0 || height == 0 || !width.is_multiple_of(4) || !height.is_multiple_of(2) {
                return Err(MotionVulkanError::InvalidInputLayout {
                    what: format!("RAW10 {width}x{height} должен иметь ширину кратную 4 и высоту кратную 2"),
                });
            }
            if u64::from(row_stride_bytes) < u64::from(width / 4) * 5 {
                return Err(MotionVulkanError::InvalidInputLayout {
                    what: format!("шаг строки RAW10 {row_stride_bytes} мал для ширины {width}"),
                });
            }
            Ok((
                DescriptorResource::ReadOnlyBuffer {
                    buffer,
                    range_bytes: size_bytes,
                },
                PyramidSourceKind::Raw10,
                width,
                height,
                row_stride_bytes,
            ))
        }
        MosaicSource::SampledR16 {
            view, width, height, ..
        } => {
            if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
                return Err(MotionVulkanError::InvalidInputLayout {
                    what: format!("SampledR16 {width}x{height} должен иметь чётные стороны ≥ 2"),
                });
            }
            Ok((
                DescriptorResource::ReadOnlyImage { view },
                PyramidSourceKind::SampledR16,
                width,
                height,
                width,
            ))
        }
    }
}

/// Параметры записи построения пирамиды в командный буфер.
pub(crate) struct BuildPyramidRecord<'a> {
    pub context: &'a GpuContext,
    pub pipelines: &'a mut MotionPipelines,
    pub frame_slot: usize,
    pub layout: &'a PyramidLayout,
    pub raw_binding: DescriptorResource,
    pub source_kind: PyramidSourceKind,
    pub src_row_stride: u32,
    pub src_offset: (u32, u32),
    pub black_level: [f32; 4],
    pub out_buffer: &'a DeviceBuffer,
    pub params_buffer: &'a mut HostBuffer,
    pub noise_hist_buffer: &'a HostBuffer,
}

/// Записывает проходы построения пирамиды в `command_buffer` без ожиданий.
pub(crate) fn record_build_pyramid(
    command_buffer: vk::CommandBuffer,
    rec: BuildPyramidRecord<'_>,
) -> Result<(), MotionVulkanError> {
    let params_bytes = encode_pyramid_params(
        rec.layout,
        rec.src_row_stride,
        rec.src_offset.0,
        rec.src_offset.1,
        rec.black_level,
    );
    rec.params_buffer.write_bytes(0, &params_bytes)?;
    rec.noise_hist_buffer.record_clear_for_compute(command_buffer)?;

    let first_stored = rec.layout.first_stored_level();
    let base_pipeline = match (rec.source_kind, first_stored) {
        (PyramidSourceKind::Raw10, 0) => &mut rec.pipelines.base_raw10_l0,
        (PyramidSourceKind::Raw10, 1) => &mut rec.pipelines.base_raw10,
        (PyramidSourceKind::Raw10, _) => &mut rec.pipelines.base_raw10_l2,
        (PyramidSourceKind::SampledR16, 0) => &mut rec.pipelines.base_r16_l0,
        (PyramidSourceKind::SampledR16, 1) => &mut rec.pipelines.base_r16,
        (PyramidSourceKind::SampledR16, _) => &mut rec.pipelines.base_r16_l2,
        (PyramidSourceKind::UnpackedU16, 0) => &mut rec.pipelines.base_u16_l0,
        (PyramidSourceKind::UnpackedU16, 1) => &mut rec.pipelines.base_u16,
        (PyramidSourceKind::UnpackedU16, _) => &mut rec.pipelines.base_u16_l2,
    };
    base_pipeline.bind(
        rec.frame_slot,
        &[
            BindingWrite {
                binding: 0,
                resource: rec.raw_binding,
            },
            BindingWrite {
                binding: 1,
                resource: rec.out_buffer.read_write_binding(),
            },
            BindingWrite {
                binding: 2,
                resource: rec.params_buffer.binding(),
            },
            BindingWrite {
                binding: 3,
                resource: rec.noise_hist_buffer.binding(),
            },
        ],
    )?;

    let l0 = &rec.layout.levels[0];
    let base_groups = WorkgroupCount::covering(
        l0.width.div_ceil(2).max(1),
        l0.height.div_ceil(2).max(1),
        rec.pipelines.local_16x16,
    );
    base_pipeline.record_dispatch(command_buffer, rec.frame_slot, &[], base_groups)?;

    let level_count = rec.layout.levels.len();
    let mut src_level = if first_stored >= 2 { 2 } else { 1 };
    if src_level + 1 < level_count {
        record_compute_pass_dependency(rec.context, command_buffer);
        rec.pipelines.downsample.bind(
            rec.frame_slot,
            &[BindingWrite {
                binding: 0,
                resource: rec.out_buffer.read_write_binding(),
            }],
        )?;

        while src_level + 1 < level_count {
            let steps = (level_count - 1 - src_level).min(4);
            let push = encode_downsample_push(rec.layout, src_level, steps);
            let dst1 = &rec.layout.levels[src_level + 1];
            let groups = downsample_groups(dst1.width, dst1.height, rec.pipelines.local_16x16);
            rec.pipelines
                .downsample
                .record_dispatch(command_buffer, rec.frame_slot, &push, groups)?;
            src_level += steps;
            if src_level + 1 < level_count {
                record_compute_pass_dependency(rec.context, command_buffer);
            }
        }
    }

    rec.noise_hist_buffer.record_compute_write_to_host_read(command_buffer);
    Ok(())
}

/// Размер dispatch для `pyramid_downsample`: покрывает уровень `src_level + 1`.
pub(crate) fn downsample_groups(dst1_w: u32, dst1_h: u32, local: LocalSize) -> WorkgroupCount {
    WorkgroupCount::covering(dst1_w.max(1), dst1_h.max(1), local)
}

/// Декодирует шумы всех плиток уровня 0 из гистограмм `noise_hist_buffer`.
pub(crate) fn decode_tile_noises(hist_buffer: &HostBuffer, tile_count: usize) -> Result<Vec<f64>, MotionVulkanError> {
    let bytes = hist_buffer.read_bytes(0, tile_count * HISTOGRAM_BINS * 4)?;
    let mut bins = [0_u32; HISTOGRAM_BINS];
    let mut sigmas = Vec::with_capacity(tile_count);
    for tile in 0..tile_count {
        let base = tile * HISTOGRAM_BINS * 4;
        for (i, bin) in bins.iter_mut().enumerate() {
            let off = base + i * 4;
            *bin = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        }
        sigmas.push(base_noise_sigma_from_histogram(&bins));
    }
    Ok(sigmas)
}

/// Извлекает геометрию входа и `MosaicOrigin` из `PyramidInput`.
pub(crate) fn input_dimensions(input: &PyramidInput<'_>) -> Result<(u32, u32, MosaicOrigin), MotionVulkanError> {
    match input {
        PyramidInput::PackedRaw10 { source, .. } | PyramidInput::SampledR16 { source, .. } => {
            let (_, _, width, height, _) = validate_mosaic_source(source)?;
            Ok((width, height, MosaicOrigin::BUFFER_CORNER))
        }
        PyramidInput::UnpackedU16(view) => Ok((view.width, view.height, view.origin)),
    }
}
