//! Ответы видеокарты и суммы кадров экрана на уровне показа (только ПК, `sim-10`).
//!
//! # Ответы
//! В пошаговом режиме отправки в очередь дожидаются конца в самом вызове (`GpuContext::await_every_submit`), поэтому
//! здесь не ожидание GPU, а УЧЁТ готовых ответов: собрать слоты шагов, отдать отложенное кодеру и экрану, забрать
//! копии кадров. Новых кадров камеры ничто отсюда не берёт.
//!
//! # Чего здесь нет нарочно
//! * Движок снимка не двигается: его шаг берёт новые кадры кольца и меняет такт снимка; его опросы и так отвечают
//!   одинаково (служебный поток мастерской дожидаются по-настоящему).
//! * Слоты показа не собираются досрочно: они собираются при переиспользовании — тот же порядок в каждом прогоне.

use gpu_vulkan::swapchain::{DisplayTarget, PresentOutcome as GpuPresentOutcome, SwapchainError};
use isp_vulkan::viewfinder::VariantPrewarm;

use super::{AttachedDisplay, LOG_TARGET, Painter};
use crate::vulkan_backend::VulkanDisplayBackend;

impl AttachedDisplay {
    /// Учитывает все ответы GPU на уже отданную работу показа.
    fn await_frame_answers(&mut self) {
        if let Err(error) = self.context.wait_idle() {
            tracing::error!(target: LOG_TARGET, %error, "пошаговый режим: GPU не дождались");
            return;
        }
        if let Some(chain) = self.chain.as_mut()
            && let Painter::Camera { pipelines, session } = &mut chain.painter
        {
            session.await_frame_answers(pipelines);
        }
        // Отложенный показ экрана уходит: его GPU уже закончил.
        self.release_screen_present_between_frames();
        if let Some(chain) = self.chain.as_mut()
            && let Some(sums) = self.frame_sums.as_mut()
        {
            sums.deliver(chain.target.take_frame_readbacks());
        }
    }

    /// Кадр экрана принят на показ: запоминает, что на нём, и отдаёт суммы уже прочитываемых копий (без ожидания).
    pub(super) fn note_screen_frame_for_sum(
        &mut self,
        presented: &Result<GpuPresentOutcome, SwapchainError>,
        tick: u64,
    ) {
        let Some(sums) = self.frame_sums.as_mut() else {
            return;
        };
        let Some(chain) = self.chain.as_mut() else {
            return;
        };
        if let Ok(
            GpuPresentOutcome::Presented { present_id }
            | GpuPresentOutcome::Deferred { present_id }
            | GpuPresentOutcome::Suboptimal { present_id },
        ) = presented
        {
            let shown = match &chain.painter {
                Painter::Camera { session, .. } => session.screen_shown_sequence(),
                Painter::TestPattern(_) => None,
            };
            sums.note_drawn(*present_id, tick, shown);
        }
        sums.deliver(chain.target.take_frame_readbacks());
    }

    /// Перед разбором цепочки: копии последних кадров экрана отдаются приёмнику, пока цель жива.
    pub(super) fn flush_screen_sums(&mut self, target: &mut DisplayTarget) {
        let Some(sums) = self.frame_sums.as_mut() else {
            return;
        };
        if let Err(error) = self.context.wait_idle() {
            tracing::error!(target: LOG_TARGET, %error, "последние кадры экрана остались без сумм: GPU не дождались");
            return;
        }
        sums.deliver(target.take_frame_readbacks());
    }
}

impl VulkanDisplayBackend {
    /// Все ответы GPU на отданную работу получены и учтены (показ не присоединён — ждём только саму очередь).
    pub(in crate::vulkan_backend) fn await_attached_frame_answers(&mut self) {
        match self.attached.as_mut() {
            Some(display) => display.await_frame_answers(),
            None => {
                if let Err(error) = self.context.wait_idle() {
                    tracing::error!(target: LOG_TARGET, %error, "пошаговый режим: GPU не дождались");
                }
            }
        }
    }

    /// Пошаговый режим: ответы видеокарты готовы всегда, а всё, что строилось «когда успеет», строится на месте.
    pub(in crate::vulkan_backend) fn enter_step_mode(&mut self) {
        self.context.await_every_submit();
        // Варианты шейдеров — те же, но строит их сам поток рендера: картинка не меняется, порядок не зависит от ПК.
        if self.config.viewfinder.isp.variant_prewarm == VariantPrewarm::InBackground {
            self.config.viewfinder.isp.variant_prewarm = VariantPrewarm::OnRenderThread;
        }
    }
}
