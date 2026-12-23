//! Половина записи кадра «проход ISP» (без компоновки на экран): общая для тика показа и шага видео (D1).
//!
//! Тик показа пишет её перед компоновкой в свой командный буфер; шаг видео — в свой сабмит без swapchain, а
//! компоновку выхода цепочки на экран делает ближайший тик показа (взведённый видеопуть показывает выход
//! цепочки без нового кадра камеры).
//!
//! Порядок: (возврат прежнего кадра мозаики) → приём RAW для compute → проход (видеоцепочка или ISP
//! видоискателя) → дополнительный читатель → возврат RAW в этом же сабмите. Приём и возврат пишутся ВСЕГДА,
//! даже при отказе прохода: кадр камеры поглощается своим сабмитом.

use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use isp_vulkan::viewfinder::ViewfinderError;

use super::{AcquiredSourceReader, CameraPipelines, IspTarget, NewIspFrame};

impl CameraPipelines {
    /// Записывает проход ISP нового кадра в `target`. `extra_reader` (стенд V4) читает тот же кадр после прохода;
    /// `release_displayed` — прежний кадр отладочной мозаики, который возвращается этим сабмитом.
    pub(in crate::vulkan_backend::camera) fn record_isp_pass(
        &mut self,
        target: &IspTarget,
        input: &NewIspFrame<'_>,
        extra_reader: Option<&mut dyn AcquiredSourceReader>,
        release_displayed: Option<MosaicSource>,
    ) -> Result<(), ViewfinderError> {
        let command_buffer = target.command_buffer;
        if let Some(displayed) = release_displayed {
            // Кадр отладочной мозаики читался фрагментным шейдером.
            displayed.record_release_for(&self.context, command_buffer, ConsumerStage::Fragment);
        }
        input
            .source
            .record_acquire_for(&self.context, command_buffer, ConsumerStage::Compute);
        let isp = if self.video_chain.is_active() {
            self.mosaic_path
                .record_video_frame(&mut self.video_chain, target, input, &mut self.step_gpu_timer)
        } else {
            self.mosaic_path.record_frame(&mut self.isp, target, input)
        };
        if let Some(reader) = extra_reader {
            reader.record_while_acquired(command_buffer, target.ring_slot, input.source);
        }
        // RAW больше не нужен: возврат в этом же сабмите, до экспорта его release-fence.
        input
            .source
            .record_release_for(&self.context, command_buffer, ConsumerStage::Compute);
        if isp.is_ok() {
            // Картинка ISP теперь содержит кадр с этим зеркалом (перекомпоновка зеркалит её так же).
            self.view.live_mirror = input.mirror;
        }
        isp
    }

    /// Шаг видео: только проход ISP/видеоцепочки, без стенда V4, без мозаики, без экрана.
    pub(in crate::vulkan_backend::camera) fn record_video_step(
        &mut self,
        target: &IspTarget,
        input: &NewIspFrame<'_>,
    ) -> Result<(), ViewfinderError> {
        self.record_isp_pass(target, input, None, None)
    }

    /// Подключение кодера к взведённой цепочке: ориентация нового файла — у текущей камеры.
    /// Картинка видеоцепочки с кадром `sequence` — источник кадра-эталона; `None` — в ней не он.
    pub(in crate::vulkan_backend::camera) fn chain_picture_of(
        &self,
        sequence: u64,
    ) -> Option<&gpu_vulkan::storage_image::StorageImage> {
        self.video_chain.output_picture_of(sequence)
    }

    pub(in crate::vulkan_backend::camera) fn relatch_video_file_orientation(&mut self) {
        self.video_chain.relatch_file_orientation();
    }

    /// Режим `View Assist`, которым сейчас компонуется экран (проверка восстановления после пересоздания).
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn screen_view_assist(&self) -> crate::viewfinder::VideoViewAssistMode {
        self.screen_view.view_assist
    }
}
