//! Копии всех показанных кадров в память процессора (только ПК, `sim-10`): суммы кадров и, позже, выгрузка.
//!
//! В отличие от снимка экрана ([`super::screen_capture`], один кадр по запросу) копируется КАЖДЫЙ кадр, пока копии
//! включены. Буфер приёма — на слот кольца кадров: слот не переиспользуется, пока GPU не закончил его сабмит, а
//! непрочитанная копия перед повторной записью уходит в очередь готовых — кадр не теряется.

use ash::vk;

use crate::context::GpuContext;
use crate::error::GpuError;
use crate::frame_ring::SlotIndex;
use crate::image_readback::{ImageBeforeCopy, ImageBytes, ImageReadback};

/// Копия одного показанного кадра.
#[derive(Debug)]
pub struct FrameReadback {
    /// Номер кадра цели ([`super::DisplayFrame::frame_index`]).
    pub frame_index: u32,
    /// Байты картинки или причина, по которой копии нет.
    pub image: Result<ImageBytes, GpuError>,
}

/// Буфер слота кольца и номер кадра, чья копия в нём лежит.
#[derive(Default)]
struct SlotReadback {
    slot: Option<SlotIndex>,
    frame_index: u32,
    readback: ImageReadback,
}

/// Копии кадров цели показа (живут в состоянии цели, пока их не выключили вместе с целью).
#[derive(Default)]
pub(super) struct FrameReadbacks {
    slots: Vec<SlotReadback>,
    ready: Vec<FrameReadback>,
}

/// Что копировать: картинка кадра и где она лежит в кольце.
#[derive(Clone, Copy)]
pub(super) struct ReadbackImage {
    pub slot: SlotIndex,
    pub frame_index: u32,
    pub image: vk::Image,
    pub extent: vk::Extent2D,
    pub format: vk::Format,
}

impl FrameReadbacks {
    /// Дописывает копию кадра в его командный буфер. Слот уже дождался своего прошлого сабмита (иначе он не выдан),
    /// поэтому прошлую копию этого слота можно прочитать здесь же.
    pub(super) fn record(
        &mut self,
        context: &GpuContext,
        command_buffer: vk::CommandBuffer,
        frame: ReadbackImage,
        before: ImageBeforeCopy,
    ) -> Result<(), GpuError> {
        let position = match self.slots.iter().position(|entry| entry.slot == Some(frame.slot)) {
            Some(position) => position,
            None => {
                self.slots.push(SlotReadback {
                    slot: Some(frame.slot),
                    ..SlotReadback::default()
                });
                self.slots.len() - 1
            }
        };
        let Some(entry) = self.slots.get_mut(position) else {
            return Err(GpuError::InvalidState {
                what: "слот копии кадра не создан".to_owned(),
            });
        };
        if let Some(image) = entry.readback.take() {
            self.ready.push(FrameReadback {
                frame_index: entry.frame_index,
                image,
            });
        }
        entry
            .readback
            .record(context, command_buffer, frame.image, frame.extent, frame.format, before)?;
        entry.frame_index = frame.frame_index;
        Ok(())
    }

    /// Сабмит кадра `frame_index` не принят: его копии не будет.
    pub(super) fn submit_rejected(&mut self, frame_index: u32) {
        for entry in &mut self.slots {
            if entry.frame_index == frame_index {
                entry.readback.discard_pending();
            }
        }
    }

    /// Готовые копии по порядку кадров; без ожидания. `slot_finished` отвечает, закончил ли GPU сабмит слота.
    pub(super) fn take_finished(
        &mut self,
        mut slot_finished: impl FnMut(SlotIndex) -> Result<bool, GpuError>,
    ) -> Vec<FrameReadback> {
        for entry in &mut self.slots {
            let Some(slot) = entry.slot else { continue };
            if !entry.readback.has_pending() {
                continue;
            }
            let image = match slot_finished(slot) {
                Ok(false) => continue,
                Ok(true) => entry.readback.take(),
                Err(error) => {
                    // Опрос fence сломан: копию бросаем, ждущий узнаёт причину.
                    entry.readback.discard_pending();
                    Some(Err(error))
                }
            };
            if let Some(image) = image {
                self.ready.push(FrameReadback {
                    frame_index: entry.frame_index,
                    image,
                });
            }
        }
        self.ready.sort_by_key(|copy| copy.frame_index);
        std::mem::take(&mut self.ready)
    }
}
