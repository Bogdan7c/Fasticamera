//! Откуда цель кодера берёт картинки: swapchain поверхности или (только ПК) свои собственные.
//!
//! Всё, что пишет в картинку (компоновщики, карточка PiP, прямая запись ISP, копии), от источника не зависит: оно
//! работает с картинкой и представлением из [`super::resources::Resources`] и спрашивает у источника лишь раскладку,
//! в которой картинку оставить ([`ImageSource::ready_layout`]). Различаются только получение картинки, то, что с ней
//! происходит после записи (показ или отдача байтами), и ожидание перед уничтожением.

use std::time::Duration;

use ash::vk;

use super::VideoEncoderError;
use super::target::{AcquiredEncoderImage, EncoderImageSync, VideoEncoderAcquire};
use crate::context::GpuContext;
use crate::error::GpuError;
use crate::live_objects::{OwnedSemaphore, OwnedSurface, OwnedSwapchain};
use crate::swapchain::SwapchainError;
use crate::swapchain::display_timing;
use crate::swapchain::present_fences::{PresentTracking, PresentsDone};

/// Картинки swapchain на поверхности кодера. Порядок полей = порядок уничтожения:
/// трекер показов → swapchain → семафоры → surface.
pub(super) struct SwapchainImages {
    pub(super) present_tracking: PresentTracking,
    pub(super) swapchain: OwnedSwapchain,
    pub(super) acquire_semaphores: Vec<OwnedSemaphore>,
    pub(super) render_finished: Vec<OwnedSemaphore>,
    pub(super) _surface: OwnedSurface,
}

impl SwapchainImages {
    /// Неблокирующий `vkAcquireNextImageKHR(timeout = 0)`.
    fn acquire(&self, context: &GpuContext, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        let Some(acquire_sem) = self.acquire_semaphores.get(frame_slot) else {
            return Err(VideoEncoderError::InvalidFrameSlot {
                slot: frame_slot,
                capacity: self.acquire_semaphores.len(),
            });
        };
        let loader = context.swapchain_loader()?;
        // SAFETY: swapchain и семафор живы; fence слота экрана гарантирует завершение прошлого сабмита этого слота.
        let acquired =
            unsafe { loader.acquire_next_image(self.swapchain.handle(), 0, acquire_sem.handle(), vk::Fence::null()) };
        let image_index = match acquired {
            Ok((idx, _suboptimal)) => idx,
            Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => return Ok(VideoEncoderAcquire::Busy),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Err(VideoEncoderError::SurfaceOutOfDate),
            Err(code) => return Err(SwapchainError::from_vulkan(code, "vkAcquireNextImageKHR(video_probe)").into()),
        };
        let render_finished = self.render_finished_of(image_index)?;
        Ok(VideoEncoderAcquire::Ready(AcquiredEncoderImage {
            image_index,
            frame_slot,
            sync: EncoderImageSync::Swapchain {
                acquire: acquire_sem.handle(),
                render_finished,
            },
        }))
    }

    fn render_finished_of(&self, image_index: u32) -> Result<vk::Semaphore, GpuError> {
        self.render_finished
            .get(image_index as usize)
            .map(OwnedSemaphore::handle)
            .ok_or_else(|| GpuError::InvalidState {
                what: format!(
                    "индекс картинки видеокодера {image_index} вне 0..{}",
                    self.render_finished.len()
                ),
            })
    }

    /// Ставит картинку в очередь показа кодера с меткой времени сенсора (`VK_GOOGLE_display_timing`).
    pub(super) fn queue_present(
        &mut self,
        context: &GpuContext,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let loader = context.swapchain_loader()?;
        let wait_semaphores = [self.render_finished_of(acquired.image_index)?];
        let swapchains = [self.swapchain.handle()];
        let image_indices = [acquired.image_index];
        let desired_ns = u64::try_from(sensor_timestamp_ns).unwrap_or(0);
        let present_times = [vk::PresentTimeGOOGLE {
            present_id,
            desired_present_time: desired_ns,
        }];
        let mut times_info = vk::PresentTimesInfoGOOGLE::default().times(&present_times);
        let present_fence = self.present_tracking.begin_present()?;
        let present_fences = present_fence.map(|fence| [fence]);
        let mut fence_info = vk::SwapchainPresentFenceInfoEXT::default();
        if let Some(fences) = &present_fences {
            fence_info = fence_info.fences(fences);
        }
        let mut present_info = vk::PresentInfoKHR::default()
            .wait_semaphores(&wait_semaphores)
            .swapchains(&swapchains)
            .image_indices(&image_indices);
        if present_fences.is_some() {
            present_info = present_info.push_next(&mut fence_info);
        }
        if display_timing::is_supported(context) && desired_ns > 0 {
            present_info = present_info.push_next(&mut times_info);
        }
        // SAFETY: очередь под замком контекста; swapchain, семафор и массивы живы до конца вызова.
        let result = context.with_queue(|queue| unsafe { loader.queue_present(queue, &present_info) });
        match result {
            Ok(_) => Ok(()),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.present_tracking.present_failed(present_fence);
                Err(VideoEncoderError::SurfaceOutOfDate)
            }
            Err(code) => {
                self.present_tracking.present_failed(present_fence);
                Err(SwapchainError::from_vulkan(code, "vkQueuePresentKHR(video_probe)").into())
            }
        }
    }
}

/// Источник картинок цели кодера.
pub(super) enum ImageSource {
    Swapchain(SwapchainImages),
    /// Свои картинки: ни поверхности, ни семафоров, ни показа; готовый кадр отдаётся байтами.
    #[cfg(not(target_os = "android"))]
    Own(Box<super::own_images::OwnImages>),
}

impl ImageSource {
    /// Раскладка, в которой картинка остаётся после записи кадра и из которой её читают. `PRESENT_SRC_KHR` законна
    /// только для показываемых картинок swapchain; свои картинки читает compute-шейдер перевода.
    pub(super) fn ready_layout(&self) -> vk::ImageLayout {
        match self {
            Self::Swapchain(_) => vk::ImageLayout::PRESENT_SRC_KHR,
            #[cfg(not(target_os = "android"))]
            Self::Own(_) => super::own_images::OWN_READY_LAYOUT,
        }
    }

    /// В каком состоянии картинка перед копией в память процессора (после всей записи кадра).
    #[cfg(not(target_os = "android"))]
    pub(super) fn before_copy(&self) -> crate::image_readback::ImageBeforeCopy {
        match self {
            Self::Swapchain(_) => crate::image_readback::ImageBeforeCopy::PresentReady,
            Self::Own(_) => crate::image_readback::ImageBeforeCopy::ReadyForSampling,
        }
    }

    /// Получает картинку под следующий кадр. Swapchain не ждёт никогда; свои картинки ждут буфер приёмника, только
    /// если приёмник это просил.
    pub(super) fn acquire(
        &mut self,
        context: &GpuContext,
        frame_slot: usize,
    ) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        match self {
            Self::Swapchain(swapchain) => swapchain.acquire(context, frame_slot),
            #[cfg(not(target_os = "android"))]
            Self::Own(own) => own.acquire(frame_slot),
        }
    }

    /// Ожидание перед явным разбором цели (`detach`): всё, что видеокарта и показ делают с картинками, закончено.
    /// `tainted` — сабмит или показ сорвался, семафорам верить нельзя.
    pub(super) fn wait_released(
        &mut self,
        context: &GpuContext,
        timeout: Duration,
        tainted: bool,
    ) -> Result<(), GpuError> {
        match self {
            Self::Swapchain(swapchain) => {
                if tainted {
                    return context.wait_idle();
                }
                match swapchain.present_tracking.wait_presents_done(timeout) {
                    Ok(PresentsDone::Confirmed) => Ok(()),
                    Ok(PresentsDone::DeviceWideWaitRequired) => context
                        .wait_idle()
                        .and_then(|()| swapchain.present_tracking.settle_after_device_idle()),
                    Err(error) => Err(error),
                }
            }
            // Показов нет: достаточно простоя устройства. Буферы у приёмника здесь не ждутся — они переживают цель.
            #[cfg(not(target_os = "android"))]
            Self::Own(_) => context.wait_idle(),
        }
    }

    /// То же для уничтожения без `detach` (`Drop`).
    pub(super) fn wait_released_on_drop(
        &mut self,
        context: &GpuContext,
        timeout: Duration,
        tainted: bool,
    ) -> Result<(), GpuError> {
        match self {
            Self::Swapchain(swapchain) => match swapchain.present_tracking.wait_presents_done(timeout) {
                Ok(PresentsDone::Confirmed) if !tainted => Ok(()),
                Ok(_) => context.wait_idle(),
                Err(error) => Err(error),
            },
            #[cfg(not(target_os = "android"))]
            Self::Own(_) => context.wait_idle(),
        }
    }
}
