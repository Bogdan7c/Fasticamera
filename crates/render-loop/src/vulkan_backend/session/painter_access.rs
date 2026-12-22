//! Запросы и команды присоединённого показа к маляру камеры: всё, что доходит до сессии камеры и её пайплайнов и не
//! касается цепочки показа. Без камеры (тестовый паттерн) каждый метод честно отвечает «нет» или ничего не делает.

#[cfg(feature = "test-support")]
use gpu_vulkan::error::GpuError;

use super::{AttachedDisplay, Painter};
use crate::camera_diagnostics::CameraStreamDiagnostics;
use crate::viewfinder::ViewfinderDiagnostics;
#[cfg(feature = "test-support")]
use crate::vulkan_backend::ViewfinderReadback;
use crate::vulkan_backend::camera::{StillFeed, ViewfinderSettings};

impl AttachedDisplay {
    /// Счётчики показа кадров камеры (`None` — показывается тестовый паттерн).
    pub(in crate::vulkan_backend) fn camera_diagnostics(&self) -> Option<CameraStreamDiagnostics> {
        match &self.chain.as_ref()?.painter {
            Painter::Camera { session, .. } => Some(session.diagnostics()),
            Painter::TestPattern(_) => None,
        }
    }

    /// Лента для снимков за прошлые кадры (`None` — камеры нет).
    pub(in crate::vulkan_backend) fn take_still_feed(&mut self) -> Option<StillFeed> {
        match &mut self.chain.as_mut()?.painter {
            Painter::Camera { session, .. } => Some(session.take_still_feed()),
            Painter::TestPattern(_) => None,
        }
    }

    /// Общее кольцо гироскопа живого видоискателя для шумодава снимков (без второй подписки на датчик).
    pub(in crate::vulkan_backend) fn denoise_gyro_ring(
        &self,
    ) -> Option<std::sync::Arc<shell_contract::motion::MotionRing>> {
        match &self.chain.as_ref()?.painter {
            Painter::Camera { pipelines, .. } => pipelines.denoise_gyro_ring(),
            Painter::TestPattern(_) => None,
        }
    }

    /// Диагностика видоискателя (`None` — показывается тестовый паттерн).
    pub(in crate::vulkan_backend) fn viewfinder_diagnostics(&mut self) -> Option<ViewfinderDiagnostics> {
        match &mut self.chain.as_mut()?.painter {
            Painter::Camera { session, pipelines } => {
                // Приращения приборов последних записанных кадров ещё в цепочке: забираем перед снимком.
                session.note_scope_events(&pipelines.take_scope_events());
                let mut diagnostics = session.viewfinder_diagnostics();
                diagnostics.scopes.residency = pipelines.scope_residency();
                diagnostics.scopes.float32_controls = pipelines.scope_float32_controls();
                let (denoise_bytes, alignment_bytes) = pipelines.denoise_memory_bytes();
                diagnostics.denoise.denoise_gpu_bytes = denoise_bytes;
                diagnostics.denoise.alignment_gpu_bytes = alignment_bytes;
                Some(diagnostics)
            }
            Painter::TestPattern(_) => None,
        }
    }

    /// Создать рендер UI заранее (между кадрами), если показ идёт с камерой; иначе ничего.
    pub(in crate::vulkan_backend) fn prepare_ui_overlay(&mut self) -> Result<(), ui_render_vulkan::UiRenderError> {
        match self.chain.as_mut().map(|chain| &mut chain.painter) {
            Some(Painter::Camera { pipelines, .. }) => pipelines.prepare_ui_overlay(),
            _ => Ok(()),
        }
    }

    /// Готовит объекты цветовых приборов МЕЖДУ кадрами под желание `demand` (см. `ScopePass`): создание набора и
    /// картинки не должно происходить внутри записи кадра. Без камеры ничего не делает.
    pub(in crate::vulkan_backend) fn prepare_scopes(&mut self, demand: Option<scope_contract::ScopeRequest>) {
        if let Some(Painter::Camera { pipelines, .. }) = self.chain.as_mut().map(|chain| &mut chain.painter) {
            pipelines.prepare_scopes_between_frames(demand);
        }
    }

    /// После паузы показанный кадр неизвестен.
    pub(in crate::vulkan_backend) fn forget_shown_frame(&mut self) {
        if let Some(Painter::Camera { session, .. }) = self.chain.as_mut().map(|c| &mut c.painter) {
            session.forget_shown_frame();
        }
    }

    /// Сообщает шумодаву о жизненном сбросе (выход из фона / потеря поверхности).
    pub(in crate::vulkan_backend) fn note_denoise_lifecycle_reset(&mut self, cause: denoise_model::MemoryResetCause) {
        if let Some(Painter::Camera { pipelines, .. }) = self.chain.as_mut().map(|c| &mut c.painter) {
            pipelines.note_denoise_lifecycle_reset(cause);
        }
    }

    /// Новые настройки видоискателя для живой сессии показа.
    pub(in crate::vulkan_backend) fn apply_viewfinder_settings(&mut self, settings: ViewfinderSettings) {
        if let Some(Painter::Camera { session, pipelines }) = self.chain.as_mut().map(|chain| &mut chain.painter) {
            pipelines.sync_denoise_mode(
                settings.effective_denoise_mode(),
                settings.denoise_alignment,
                settings.effective_denoise_policy(),
                settings.denoise_strength,
            );
            session.apply_settings(settings);
        }
    }

    /// Переводит видоискатель во временный bypass на время быстрой серии снимков (`StillBurst`).
    pub(in crate::vulkan_backend) fn notify_still_burst_bypass(&mut self) {
        if let Some(Painter::Camera { pipelines, .. }) = self.chain.as_mut().map(|chain| &mut chain.painter) {
            pipelines.notify_still_burst_bypass();
        }
    }

    /// Читает содержимое изображения видоискателя (тестовый шов): размер кадра и пиксели `[r, g, b, a]`
    /// построчно сверху вниз. `Ok(None)` — камеры нет или ISP ещё не записал ни одного кадра.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn read_viewfinder_image(&self) -> Result<Option<ViewfinderReadback>, GpuError> {
        match self.chain.as_ref().map(|chain| &chain.painter) {
            Some(Painter::Camera { pipelines, .. }) => pipelines.read_live_picture(),
            _ => Ok(None),
        }
    }

    /// Читает содержимое удержанного кадра (тестовый шов). `Ok(None)` — удержания нет.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn read_held_image(&self) -> Result<Option<ViewfinderReadback>, GpuError> {
        match self.chain.as_ref().map(|chain| &chain.painter) {
            Some(Painter::Camera { pipelines, .. }) => pipelines.read_held_picture(),
            _ => Ok(None),
        }
    }
}
