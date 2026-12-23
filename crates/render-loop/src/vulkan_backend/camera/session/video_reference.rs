//! Кадр-эталон шага видео (FR124): склейка сессии с владельцем эталонов.

use ash::vk;
use isp_vulkan::viewfinder::gamut_for_display;

use super::CameraSession;
use crate::reference_frames::ReferenceKey;
use crate::vulkan_backend::camera::continuity::Composed;
use crate::vulkan_backend::camera::pipelines::CameraPipelines;
use crate::vulkan_backend::camera::video_color_view::reference_color_for_video_mode;

impl CameraSession {
    /// Шаг видео записал кадр `key`. Экран его показывает — настал срок эталона, копия картинки цепочки уходит тем
    /// же командным буфером. Скрытый кадр эталоном не становится (в файл он не попал бы): срок ждёт показанного.
    pub(super) fn record_reference_copy(
        &mut self,
        pipelines: &CameraPipelines,
        slot: usize,
        command_buffer: vk::CommandBuffer,
        key: ReferenceKey,
        composed: Composed,
    ) {
        if composed != Composed::Live {
            self.reference.note_hidden(key);
            return;
        }
        let picture = self.video_path.chain_color_mode().and_then(|color_mode| {
            let color = reference_color_for_video_mode(color_mode, gamut_for_display(self.step_display.0));
            pipelines.chain_picture_of(key.sequence).map(|image| (image, color))
        });
        self.reference.record(&self.context, command_buffer, slot, key, picture);
    }

    /// Байты приёмных буферов эталонов (тестовый шов: память обязана уходить вместе с заявкой и видеопутём).
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn reference_buffer_bytes(&self) -> u64 {
        self.reference.buffer_bytes()
    }
}
