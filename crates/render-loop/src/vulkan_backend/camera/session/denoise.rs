//! Связь `CameraSession` с продуктовым шумодавом видоискателя (сессия 09): подготовка движения и учёт сабмита.

use raw_frame_stream::RawFrameLease;

use super::{CameraPipelines, CameraSession, Content};

impl CameraSession {
    /// Синхронизирует политику шумодава/гироскопа и (если рисуется новый кадр ISP)
    /// готовит решение политики, движение и пороговые факты шума до записи основного командного буфера.
    pub(super) fn sync_and_prepare_denoise(
        &mut self,
        pipelines: &mut CameraPipelines,
        content: &Content,
        new_lease: Option<&RawFrameLease>,
    ) {
        let denoise_mode = self.settings.effective_denoise_mode();
        let denoise_policy = self.settings.effective_denoise_policy();
        pipelines.sync_denoise_mode(
            denoise_mode,
            self.settings.denoise_alignment,
            denoise_policy,
            self.settings.denoise_strength,
        );
        if let (
            Content::IspNew {
                geometry, preview_plan, ..
            },
            Some(lease),
        ) = (content, new_lease)
        {
            pipelines.prepare_denoise_frame(
                *geometry,
                preview_plan.as_ref(),
                self.stream_generation,
                lease.passport(),
                denoise_mode,
                self.settings.denoise_alignment,
                denoise_policy,
            );
        }
    }

    /// Фиксирует память шумодава при неудавшемся сабмите (сохраняя актуальные байты в диагностике).
    pub(super) fn note_denoise_not_submitted(&mut self, pipelines: &CameraPipelines) {
        let (denoise_bytes, alignment_bytes) = pipelines.denoise_memory_bytes();
        self.viewfinder
            .denoise_mut()
            .note_memory_bytes(denoise_bytes, alignment_bytes);
    }
}
