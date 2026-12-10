//! Кольцо обработанных кадров фронталки `Dual-Cam` (пакет P3): каждый кадр второй камеры доживает в своей ячейке
//! до выхода задней камеры, с которым он в паре.
//!
//! Зачем: у `VideoFastIsp` один выход, а выход задней появляется только после look-ahead стабилизатора (до 8
//! кадров). Без кольца карточка PiP показывала бы кадр фронталки, снятый на look-ahead позже задней, — камеры в
//! файле разъезжались бы по времени. Какая ячейка в паре и какую можно перезаписать, решает
//! [`super::pairing::FrontPairing`]; здесь — только картинки GPU и их раскладки.
//!
//! Перезапись ячейки, которую ещё читает отправленный шаг, безопасна: все шаги и показ идут в одну очередь, а
//! копия ждёт прошлых читателей ячейки барьером (`SampledRead(Fragment)` → запись копированием).

use camera_contract::geometry::SensorOrientation;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::{
    SampledImageView, StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};
use isp_vulkan::video::VideoFastIsp;

use super::pairing::FrontSlot;

/// Читатель ячеек: компоновщики экрана и кодера (фрагментный шейдер).
const RING_READER: ConsumerStage = ConsumerStage::Fragment;

/// Одна ячейка: картинка и то, как её читать.
struct RetainedFront {
    image: StorageImage,
    previous_use: StorageImagePreviousUse,
    /// Окно содержимого и поворот сенсора кадра, скопированного в ячейку (`None` — ячейка ещё пуста).
    content: Option<(SourceWindow, SensorOrientation)>,
}

/// Кольцо обработанных кадров фронталки.
pub(super) struct FrontOutputRing {
    cells: Vec<RetainedFront>,
    /// Состояние ячейки до последней копии: если сабмит шага не принят, GPU копию не выполнил.
    undo: Option<RetainUndo>,
}

/// Что вернуть ячейке, если копия не попала в очередь.
struct RetainUndo {
    slot: FrontSlot,
    previous_use: StorageImagePreviousUse,
    content: Option<(SourceWindow, SensorOrientation)>,
}

impl FrontOutputRing {
    /// Выделяет `slots` ячеек размера и формата выхода `video_isp`.
    pub(super) fn new(
        context: &GpuContext,
        video_isp: &VideoFastIsp,
        format_policy: StorageFormatPolicy,
        slots: usize,
    ) -> Result<Self, GpuError> {
        let extent = video_isp.output_image().extent();
        let cells = (0..slots.max(1))
            .map(|_| {
                StorageImage::new(
                    context,
                    &StorageImageDesc {
                        extent,
                        format_policy,
                        usage: StorageImageUsage::ComputeWriteSampledReadTransferDst,
                    },
                )
                .map(|image| RetainedFront {
                    image,
                    previous_use: StorageImagePreviousUse::NotUsedYet,
                    content: None,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { cells, undo: None })
    }

    /// Число ячеек.
    pub(super) fn len(&self) -> usize {
        self.cells.len()
    }

    /// Копирует текущий выход `video_isp` в ячейку `slot`.
    pub(super) fn retain(
        &mut self,
        command_buffer: ash::vk::CommandBuffer,
        video_isp: &mut VideoFastIsp,
        slot: FrontSlot,
        orientation: SensorOrientation,
    ) -> Result<(), GpuError> {
        let Some(cell) = self.cells.get_mut(slot.0) else {
            return Err(GpuError::InvalidArgument {
                what: format!("ячейки {} нет в кольце фронталки из {}", slot.0, self.cells.len()),
            });
        };
        video_isp.record_output_copy_to(command_buffer, &cell.image, cell.previous_use, RING_READER)?;
        self.undo = Some(RetainUndo {
            slot,
            previous_use: cell.previous_use,
            content: cell.content,
        });
        cell.previous_use = StorageImagePreviousUse::SampledRead(RING_READER);
        cell.content = Some((video_isp.output_image().content_window(), orientation));
        Ok(())
    }

    /// Картинка, окно содержимого и поворот кадра в ячейке `slot` (`None` — ячейка пуста).
    pub(super) fn cell(&self, slot: FrontSlot) -> Option<(SampledImageView, SourceWindow, SensorOrientation)> {
        let cell = self.cells.get(slot.0)?;
        let (window, orientation) = cell.content?;
        Some((cell.image.sampled_view(), window, orientation))
    }

    /// Сабмит шага с копией в `slot` не принят: ячейка возвращается к состоянию до копии.
    pub(super) fn rollback(&mut self, slot: FrontSlot) {
        let Some(undo) = self.undo.take_if(|undo| undo.slot == slot) else {
            return;
        };
        if let Some(cell) = self.cells.get_mut(slot.0) {
            cell.previous_use = undo.previous_use;
            cell.content = undo.content;
        }
    }

    /// Поток фронталки сменился: содержимое ячеек больше не относится к нему.
    pub(super) fn forget_contents(&mut self) {
        for cell in &mut self.cells {
            cell.content = None;
        }
    }
}
