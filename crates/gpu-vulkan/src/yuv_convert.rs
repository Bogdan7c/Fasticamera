//! Перевод готовой картинки кодера RGB → YUV 4:2:0 compute-шейдером (только ПК, `sim-12`).
//!
//! Выход — плотный буфер NV12 или P010 ровно той раскладки, что описана в [`ReadyFramePixels`], в кэшируемой памяти
//! процессора: читать его целиком должен приёмник. Диапазон ограниченный (яркость 16–235, цвет 16–240 в 8 битах,
//! вчетверо больше в 10), матрица — [`ReadyFrameMatrix`]. Значения картинки берутся как есть (перенос гаммы уже сделан
//! ISP), без цветовых преобразований.
//!
//! Цвет прорежен вдвое с положением отсчёта «left» (его подразумевает HEVC, когда в потоке нет своей метки): подробности
//! в шейдере `shaders/rgb_to_yuv420.comp`.

use ash::vk;
use shell_contract::ready_frame::{ReadyFrameMatrix, ReadyFramePixels};

use crate::compute::WorkgroupCount;
use crate::compute::{BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, DescriptorResource, LocalSize};
use crate::context::GpuContext;
use crate::error::GpuError;
use crate::host_buffer::{HostBuffer, HostBufferUsage};
use crate::shaders::blobs;
use crate::storage_image::SampledImageView;

/// Ширина «строки» dispatch в словах: кадр 4K — миллионы слов, по одной оси столько групп запустить нельзя.
const WORDS_PER_ROW: u32 = 4096;
/// Нитей в группе по X — то же число, что `local_size_x` в шейдере.
const LOCAL_WIDTH: u32 = 64;
/// Размер push-констант шейдера: три `vec4` и пять `uint`.
const PUSH_BYTES: u32 = 3 * 16 + 5 * 4;

/// Веса яркости `Kr`, `Kb` матрицы (вес зелёного — остаток до единицы).
/// Источники: ITU-R BT.709-6, п. 3.2; ITU-R BT.2020-2, таблица 4 (непостоянная яркость).
fn luma_weights(matrix: ReadyFrameMatrix) -> (f32, f32) {
    match matrix {
        ReadyFrameMatrix::Bt709 => (0.2126, 0.0722),
        ReadyFrameMatrix::Bt2020NonConstant => (0.2627, 0.0593),
    }
}

/// Строки перевода в коды ограниченного диапазона: `[вес R, вес G, вес B, смещение]` для Y, Cb, Cr.
fn code_rows(matrix: ReadyFrameMatrix, pixels: ReadyFramePixels) -> [[f32; 4]; 3] {
    let (kr, kb) = luma_weights(matrix);
    let kg = 1.0 - kr - kb;
    // Коды 10 бит — те же уровни, что 8 бит, умноженные на четыре (BT.709/BT.2020, квантование).
    let step = match pixels {
        ReadyFramePixels::Nv12 => 1.0,
        ReadyFramePixels::P010 => 4.0,
    };
    let (luma_span, chroma_span) = (219.0 * step, 224.0 * step);
    let blue_scale = chroma_span / (2.0 * (1.0 - kb));
    let red_scale = chroma_span / (2.0 * (1.0 - kr));
    [
        [kr * luma_span, kg * luma_span, kb * luma_span, 16.0 * step],
        [
            -kr * blue_scale,
            -kg * blue_scale,
            (1.0 - kb) * blue_scale,
            128.0 * step,
        ],
        [(1.0 - kr) * red_scale, -kg * red_scale, -kb * red_scale, 128.0 * step],
    ]
}

/// Переводчик картинки заданного размера в заданную раскладку: пайплайн и готовые push-константы.
pub(crate) struct YuvConverter {
    pipeline: ComputePipeline,
    push_constants: Vec<u8>,
    groups: WorkgroupCount,
    /// Длина кадра, байт (без добивки до целого слова).
    frame_bytes: usize,
    /// Слов в буфере результата.
    words: u32,
}

impl YuvConverter {
    /// `sets` — сколько переводов может одновременно лежать в отправленных буферах команд (по набору дескрипторов).
    pub(crate) fn new(
        context: &GpuContext,
        extent: vk::Extent2D,
        pixels: ReadyFramePixels,
        matrix: ReadyFrameMatrix,
        sets: usize,
    ) -> Result<Self, GpuError> {
        let invalid = || GpuError::InvalidArgument {
            what: format!(
                "кадр {}x{} не переводится в {pixels:?}: стороны обязаны быть чётными и ненулевыми",
                extent.width, extent.height
            ),
        };
        let frame_bytes = pixels.frame_bytes(extent.width, extent.height).ok_or_else(invalid)?;
        let words = u32::try_from(frame_bytes.div_ceil(4)).map_err(|_| invalid())?;
        let sample_count = u32::try_from(frame_bytes / pixels.bytes_per_sample()).map_err(|_| invalid())?;
        let bytes_per_sample = u32::try_from(pixels.bytes_per_sample()).map_err(|_| invalid())?;
        let mut push_constants: Vec<u8> = code_rows(matrix, pixels)
            .iter()
            .flatten()
            .flat_map(|value| value.to_ne_bytes())
            .collect();
        for word in [
            extent.width,
            extent.height,
            bytes_per_sample,
            sample_count,
            WORDS_PER_ROW,
        ] {
            push_constants.extend(word.to_ne_bytes());
        }
        let pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "rgb-to-yuv420",
                spirv: blobs::RGB_TO_YUV420_COMP,
                bindings: &[BindingKind::SampledImage, BindingKind::ReadWriteStorageBuffer],
                push_constant_bytes: PUSH_BYTES,
                specialization: &[],
                frame_slots: sets,
            },
        )?;
        let local = LocalSize::new(LOCAL_WIDTH, 1)?;
        let groups = WorkgroupCount::covering(WORDS_PER_ROW, words.div_ceil(WORDS_PER_ROW), local);
        Ok(Self {
            pipeline,
            push_constants,
            groups,
            frame_bytes,
            words,
        })
    }

    /// Длина кадра, байт.
    pub(crate) fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// Новый буфер под результат: кэшируемая память (из некэшируемой процессор читает в 12–14 раз медленнее).
    pub(crate) fn create_buffer(&self, context: &GpuContext) -> Result<HostBuffer, GpuError> {
        HostBuffer::new_for_cpu_reads(context, u64::from(self.words) * 4, HostBufferUsage::ReadWriteStorage)
    }

    /// Дописывает перевод `source` в `destination` и делает результат видимым процессору после fence сабмита.
    ///
    /// Контракт: `source` в раскладке `SHADER_READ_ONLY_OPTIMAL`, записи в него уже сделаны видимыми compute-шейдеру;
    /// набор `set` не занят отправленным буфером ([`Self::release_set_after_fence`]).
    pub(crate) fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        set: usize,
        source: SampledImageView,
        destination: &HostBuffer,
    ) -> Result<(), GpuError> {
        self.pipeline.bind(
            set,
            &[
                BindingWrite {
                    binding: 0,
                    resource: DescriptorResource::ReadOnlyImage { view: source.view },
                },
                BindingWrite {
                    binding: 1,
                    resource: destination.storage_binding()?,
                },
            ],
        )?;
        self.pipeline
            .record_dispatch(command_buffer, set, &self.push_constants, self.groups)?;
        destination.record_compute_write_to_host_read(command_buffer);
        Ok(())
    }

    /// Fence сабмита, в который записан перевод набора `set`, пройден: набор можно переписывать.
    pub(crate) fn release_set_after_fence(&self, set: usize) -> Result<(), GpuError> {
        self.pipeline.release_slot_after_fence(set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Коды пикселя по строкам перевода с тем же округлением, что в шейдере.
    fn codes(matrix: ReadyFrameMatrix, pixels: ReadyFramePixels, rgb: [f32; 3]) -> [u32; 3] {
        code_rows(matrix, pixels).map(|[r, g, b, offset]| (r * rgb[0] + g * rgb[1] + b * rgb[2] + offset + 0.5) as u32)
    }

    #[test]
    fn black_white_and_primaries_get_the_published_limited_range_codes() {
        use ReadyFrameMatrix::{Bt709, Bt2020NonConstant};
        use ReadyFramePixels::{Nv12, P010};
        for matrix in [Bt709, Bt2020NonConstant] {
            assert_eq!(codes(matrix, Nv12, [0.0, 0.0, 0.0]), [16, 128, 128]);
            assert_eq!(codes(matrix, Nv12, [1.0, 1.0, 1.0]), [235, 128, 128]);
            assert_eq!(codes(matrix, P010, [0.0, 0.0, 0.0]), [64, 512, 512]);
            assert_eq!(codes(matrix, P010, [1.0, 1.0, 1.0]), [940, 512, 512]);
        }
        // Чистые цвета BT.709 8 бит и BT.2020 10 бит (значения таблиц цветных полос ITU).
        assert_eq!(codes(Bt709, Nv12, [1.0, 0.0, 0.0]), [63, 102, 240]);
        assert_eq!(codes(Bt709, Nv12, [0.0, 1.0, 0.0]), [173, 42, 26]);
        assert_eq!(codes(Bt709, Nv12, [0.0, 0.0, 1.0]), [32, 240, 118]);
        assert_eq!(codes(Bt2020NonConstant, P010, [1.0, 0.0, 0.0]), [294, 387, 960]);
        assert_eq!(codes(Bt2020NonConstant, P010, [0.0, 1.0, 0.0]), [658, 189, 100]);
        assert_eq!(codes(Bt2020NonConstant, P010, [0.0, 0.0, 1.0]), [116, 960, 476]);
    }
}
