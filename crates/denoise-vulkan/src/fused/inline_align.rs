//! Точка встраивания GPU-совмещения между Проходом 1 и Проходом 2 [`super::FusedDenoiser`].
//!
//! Позволяет `motion-vulkan` прочитать уже упакованный кадр `RGBA16F` (`current_dn` / `values_dn`)
//! в том же командном буфере, уточнить гомографию прямо на GPU и при успехе перезаписать матрицы
//! переноса (или флаг динамического рестарта) в `FusedFrame` до запуска Прохода 2 — без единого
//! ожидания `vkWaitForFences` на потоке рендера.

use ash::vk;
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::device_buffer::record_compute_pass_dependency;
#[cfg(any(test, feature = "test-support"))]
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use isp_vulkan::quality::QualityError;

use super::FusedDenoiser;

/// Факты кадра `FusedDenoiser` сразу после Прохода 1a/1b/1c (до Прохода 2 `anchor_update`).
#[derive(Debug, Clone, Copy)]
pub struct InlineAlignmentStage {
    /// Активный командный буфер записи кадра (вне render pass).
    pub command_buffer: vk::CommandBuffer,
    /// Слот кадра в кольце дескрипторов/буферов.
    pub frame_slot: usize,
    /// Был ли этот кадр уже объявлен перезапуском (`Restart`) на CPU.
    pub is_restart: bool,
    /// Активный размер сетки ячеек `2×2` (`cw, ch`).
    pub active_cells: vk::Extent2D,
    /// Готовый образ ячеек `RGBA16F` (`0..1024 DN`) в раскладке `SHADER_READ_ONLY_OPTIMAL`.
    pub packed_cell_dn: DescriptorResource,
    /// Привязка `FusedFrame` как `STORAGE_BUFFER` для пропатчивания матриц/флага рестарта.
    pub fused_frame_storage: DescriptorResource,
    /// Текущее смещение окна якоря (ячейки `2×2`), уже сдвинутое под этот кадр (для `AnchorFrame`).
    pub anchor_origin_cells: [i32; 2],
}

/// Были ли изменены поля `FusedFrame` встроенным проходом совмещения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineAlignPatch {
    /// Буфер `FusedFrame` не менялся; дополнительный барьер перед Проходом 2 не нужен.
    Unchanged,
    /// Compute-шейдер записал новые матрицы/флаг в `FusedFrame`: нужен барьер `STORAGE_WRITE -> UNIFORM_READ`.
    PatchedFusedFrame,
}

/// Обработчик встроенного прохода GPU-совмещения между Проходом 1 и Проходом 2 [`FusedDenoiser`].
pub type InlineAlignmentHook<'a> = &'a mut dyn FnMut(&InlineAlignmentStage) -> Result<InlineAlignPatch, QualityError>;

impl FusedDenoiser {
    /// Запускает опциональный встроенный проход совмещения между Проходом 1 и Проходом 2.
    pub(super) fn run_inline_alignment_stage(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        is_restart: bool,
        target: usize,
        active_cells: (u32, u32),
        inline_align: Option<InlineAlignmentHook<'_>>,
    ) -> Result<(), QualityError> {
        let Some(hook) = inline_align else {
            return Ok(());
        };
        let packed_cell_dn = if is_restart {
            self.resources.pairs[target].values_dn.read_only_binding()
        } else {
            self.resources.current_dn.read_only_binding()
        };
        let fused_frame_storage = self.fused_uniforms[slot].storage_binding().map_err(QualityError::Gpu)?;
        let stage = InlineAlignmentStage {
            command_buffer,
            frame_slot: slot,
            is_restart,
            active_cells: vk::Extent2D {
                width: active_cells.0,
                height: active_cells.1,
            },
            packed_cell_dn,
            fused_frame_storage,
            anchor_origin_cells: self.tracker.origin_cells(),
        };
        if hook(&stage)? == InlineAlignPatch::PatchedFusedFrame {
            self.fused_uniforms[slot].record_compute_write_to_uniform_read(command_buffer);
            record_compute_pass_dependency(&self.context, command_buffer);
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl FusedDenoiser {
    /// Тестовый шов: блоки `FusedFrame` всех слотов пересоздаются с `TRANSFER_DST`, чтобы тест мог перезаписать слово
    /// блока командой передачи внутри [`InlineAlignmentHook`] (так воспроизводится «GPU пропатчил режим кадра после записи
    /// CPU»). Продуктовые блоки `TRANSFER_DST` не имеют, в сборку продукта этот метод не входит. Вызывать до первого
    /// кадра: содержимое блоков не переносится (CPU пишет блок заново на каждом кадре).
    pub fn make_frame_blocks_gpu_updatable_for_tests(&mut self) -> Result<(), QualityError> {
        let slots = self.fused_uniforms.len();
        self.fused_uniforms = (0..slots)
            .map(|_| {
                HostBuffer::new(
                    &self.context,
                    super::uniforms::FUSED_UNIFORM_BYTES,
                    HostBufferUsage::UniformAndStorageUpdatableForTests,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(())
    }
}
