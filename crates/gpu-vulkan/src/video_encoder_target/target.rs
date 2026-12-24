//! Фасад [`VideoEncoderSurfaceTarget`]: многокадровый swapchain на поверхности кодера,
//! неблокирующий acquire, композиция и `VK_GOOGLE_display_timing`.

use ash::vk;

mod card_over;
#[cfg(not(target_os = "android"))]
mod readback;
#[cfg(not(target_os = "android"))]
mod ready;

use super::direct_write::{DirectWriteSupport, EncoderDirectImage};
use super::image_source::ImageSource;
use super::plan::compose_layout_for_encoder;
use super::resources::{Resources, build_resources};
use super::{VideoEncoderColorMode, VideoEncoderError, VideoEncoderTargetConfig};
use crate::compositor::{BackgroundColor, CompositeRequest, CompositeViewOptions, LogicalRect};
use crate::context::GpuContext;
use crate::error::GpuError;
use crate::pip_compositor::{PipCardStyle, PipCompositeRequest, PipCompositor, PipLayerSource};
use crate::source_window::SourceWindow;
use crate::storage_image::SampledImageView;
use crate::swapchain::surface::PresentationSurface;
use crate::sync::QueueSubmission;
use crate::test_pattern::PatternTarget;

/// Снимок параметров созданного swapchain видеокодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoEncoderInfo {
    pub format: vk::Format,
    pub color_space: vk::ColorSpaceKHR,
    pub extent: vk::Extent2D,
    pub usage: vk::ImageUsageFlags,
    pub image_count: usize,
    pub display_timing_supported: bool,
    /// Что поверхность кодера сообщила о себе до выбора числа картинок (для журнала и статуса измерителя).
    pub surface: VideoEncoderSurfaceFacts,
    /// Сколько заняли стадии подключения цели (одно значение на подключение).
    pub attach_timings: super::VideoEncoderAttachTimings,
}

/// Факты о поверхности кодера, снятые при подключении: границы числа картинок и поддержанные usage-флаги
/// (есть ли помимо `COLOR_ATTACHMENT` ещё `STORAGE` и прочее — от этого зависят пути записи в картинку кодера).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoEncoderSurfaceFacts {
    /// `minImageCount` поверхности.
    pub min_image_count: u32,
    /// `maxImageCount` поверхности; `0` — без верхней границы.
    pub max_image_count: u32,
    /// `supportedUsageFlags` поверхности.
    pub supported_usage: vk::ImageUsageFlags,
    /// Запрос числа картинок, с которым выбрано `image_count`.
    pub image_count_request: super::VideoEncoderImageCountRequest,
    /// Можно ли писать в картинки кодера из compute (и если нет — почему). `STORAGE` в swapchain запрошен ровно при
    /// [`DirectWriteSupport::Available`].
    pub direct_write: DirectWriteSupport,
}

/// Чем сабмит кадра синхронизируется с тем, кто дал картинку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderImageSync {
    /// Картинка swapchain: сабмит ждёт `acquire` и сигналит `render_finished`, которого ждёт показ.
    Swapchain {
        acquire: vk::Semaphore,
        render_finished: vk::Semaphore,
    },
    /// Своя картинка цели (или подставной приёмник): семафоров нет, порядок задают барьеры, а готовность кадра —
    /// fence сабмита.
    NoSemaphores,
}

/// Полученная на кадр картинка цели кодера.
#[derive(Debug, Clone, Copy)]
pub struct AcquiredEncoderImage {
    pub image_index: u32,
    pub frame_slot: usize,
    pub sync: EncoderImageSync,
}

impl AcquiredEncoderImage {
    /// Добавляет в сабмит кадра всё, чего требует эта картинка: ожидание на `wait_stage` (первая запись в картинку) и
    /// сигнал на `signal_stage` (вся запись закончена). Своей картинке добавлять нечего.
    #[must_use]
    pub fn synchronize_submission<'resources>(
        &self,
        submission: QueueSubmission<'resources>,
        wait_stage: vk::PipelineStageFlags2,
        signal_stage: vk::PipelineStageFlags2,
    ) -> QueueSubmission<'resources> {
        match self.sync {
            EncoderImageSync::Swapchain {
                acquire,
                render_finished,
            } => submission
                .wait_binary_handle(acquire, wait_stage)
                .signal_binary_handle(render_finished, signal_stage),
            EncoderImageSync::NoSemaphores => submission,
        }
    }
}

/// Ответ неблокирующего `acquire_nonblocking`.
#[derive(Debug, Clone, Copy)]
pub enum VideoEncoderAcquire {
    Ready(AcquiredEncoderImage),
    /// Кодер держит все картинки: кадр пропускается без ожидания.
    Busy,
}

/// Сбой подключения swapchain кодера: поверхность возвращается вызывающему.
#[derive(Debug)]
pub struct VideoEncoderAttachError {
    pub error: VideoEncoderError,
    pub surface: PresentationSurface,
}

/// Сбой разбора цели кодера: поверхность возвращается; при нехватке простоя объекты утекают намеренно.
#[derive(Debug, thiserror::Error)]
#[error("ошибка отсоединения цели видеокодера: {error}")]
pub struct VideoEncoderDetachError {
    pub error: GpuError,
    pub surface: PresentationSurface,
}

/// Многокадровая цель на входной `Surface` видеокодера.
pub struct VideoEncoderSurfaceTarget {
    context: GpuContext,
    resources: Option<Resources>,
    presentation: Option<PresentationSurface>,
    info: VideoEncoderInfo,
    config: VideoEncoderTargetConfig,
    tainted: bool,
}

impl VideoEncoderSurfaceTarget {
    /// Подключает swapchain к `surface` с форматом `color_mode` и `frame_slots` слотами дескрипторов.
    pub fn attach(
        context: &GpuContext,
        surface: PresentationSurface,
        extent: vk::Extent2D,
        color_mode: VideoEncoderColorMode,
        frame_slots: usize,
    ) -> Result<Self, VideoEncoderAttachError> {
        Self::attach_with_config(
            context,
            surface,
            extent,
            color_mode,
            frame_slots,
            VideoEncoderTargetConfig::default(),
        )
    }

    pub fn attach_with_config(
        context: &GpuContext,
        surface: PresentationSurface,
        extent: vk::Extent2D,
        color_mode: VideoEncoderColorMode,
        frame_slots: usize,
        config: VideoEncoderTargetConfig,
    ) -> Result<Self, VideoEncoderAttachError> {
        if frame_slots == 0 {
            return Err(VideoEncoderAttachError {
                error: VideoEncoderError::Gpu(GpuError::InvalidArgument {
                    what: "VideoEncoderSurfaceTarget без слотов".to_owned(),
                }),
                surface,
            });
        }
        match build_resources(context, &surface, extent, color_mode, frame_slots, &config) {
            Ok((resources, info)) => Ok(Self {
                context: context.clone(),
                resources: Some(resources),
                presentation: Some(surface),
                info,
                config,
                tainted: false,
            }),
            Err(error) => Err(VideoEncoderAttachError { error, surface }),
        }
    }

    pub fn info(&self) -> VideoEncoderInfo {
        self.info
    }

    /// Получает картинку под следующий кадр: у swapchain — неблокирующий `vkAcquireNextImageKHR(timeout = 0)`
    /// (занятость кодера — `Busy`); у своих картинок — свободная картинка и свободный буфер готового кадра (буфер
    /// приёмника ждётся, только если приёмник сам это просил).
    pub fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        if self.tainted {
            return Err(VideoEncoderError::SemaphoreTainted);
        }
        let Some(res) = self.resources.as_mut() else {
            return Err(VideoEncoderError::Gpu(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            }));
        };
        res.source.acquire(&self.context, frame_slot)
    }

    /// Отдаёт картинку `acquired` под прямую запись compute ([`EncoderDirectImage`]). Только для цели, у которой
    /// swapchain создан с `STORAGE`; иначе — `InvalidState` (вызывающий обязан спросить [`VideoEncoderInfo::surface`]).
    pub fn direct_write_image(&self, acquired: AcquiredEncoderImage) -> Result<EncoderDirectImage, GpuError> {
        let Some(res) = self.resources.as_ref() else {
            return Err(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            });
        };
        if !self.info.surface.direct_write.is_available() {
            return Err(GpuError::InvalidState {
                what: format!(
                    "прямая запись в картинки кодера недоступна: {:?}",
                    self.info.surface.direct_write
                ),
            });
        }
        let idx = acquired.image_index as usize;
        let (Some(&image), Some(view)) = (res.images.get(idx), res.views.get(idx)) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс картинки видеокодера {idx} вне границ"),
            });
        };
        Ok(EncoderDirectImage::new(
            image,
            view.handle(),
            self.info.extent,
            self.info.format,
            res.source.ready_layout(),
        ))
    }

    /// Записывает перенос `source` (в `source_window`) в картинку кодера и переходы раскладки.
    pub fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.record_compose_with_view(
            command_buffer,
            acquired,
            source,
            source_window,
            &CompositeViewOptions::PASSTHROUGH,
        )
    }

    /// Записывает перенос `source` в картинку кодера с заданными опциями композитора (например, мягким размытием `A2`).
    pub fn record_compose_with_view(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
        view_options: &CompositeViewOptions,
    ) -> Result<(), GpuError> {
        let Some(res) = self.resources.as_mut() else {
            return Err(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            });
        };
        let idx = acquired.image_index as usize;
        let Some(&image) = res.images.get(idx) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс картинки видеокодера {idx} вне границ"),
            });
        };
        let Some(view) = res.views.get(idx) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс view видеокодера {idx} вне границ"),
            });
        };
        let ready_layout = res.source.ready_layout();
        let (transform, destination) = compose_layout_for_encoder(source_window.content(), self.info.extent);
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::NONE,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        );
        res.compositor.record_windowed_with_view(
            command_buffer,
            PatternTarget {
                view: view.handle(),
                extent: self.info.extent,
            },
            &CompositeRequest {
                source,
                transform,
                destination,
                background: BackgroundColor::BLACK,
                frame_slot: acquired.frame_slot,
            },
            &source_window,
            view_options,
        )?;
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            PRESENT_TRANSITION_DST_STAGE,
            vk::AccessFlags2::NONE,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ready_layout,
        );
        Ok(())
    }

    /// Записывает композицию `Dual-Cam` (основной слой + скруглённое окошко PiP) прямо в swapchain кодера.
    pub fn record_compose_pip(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        base: PipLayerSource,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        let Some(res) = self.resources.as_mut() else {
            return Err(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            });
        };
        let idx = acquired.image_index as usize;
        let Some(&image) = res.images.get(idx) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс картинки видеокодера {idx} вне границ"),
            });
        };
        let Some(view) = res.views.get(idx) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс view видеокодера {idx} вне границ"),
            });
        };
        if res.pip_compositor.is_none() {
            let slots = res.compositor.frame_slots();
            res.pip_compositor = Some(PipCompositor::new(&self.context, self.info.format, slots)?);
        }
        let pip_compositor = res.pip_compositor.as_mut().ok_or_else(|| GpuError::InvalidState {
            what: "PipCompositor не создан".to_owned(),
        })?;
        let ready_layout = res.source.ready_layout();
        let destination = LogicalRect::covering(self.info.extent);
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::NONE,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        );
        pip_compositor.record(
            command_buffer,
            PatternTarget {
                view: view.handle(),
                extent: self.info.extent,
            },
            &PipCompositeRequest {
                transform: crate::test_pattern::SurfaceTransform::Identity,
                destination,
                background: BackgroundColor::BLACK,
                frame_slot: acquired.frame_slot,
                base,
                pip,
                pip_card,
                view: CompositeViewOptions::PASSTHROUGH,
            },
        )?;
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            PRESENT_TRANSITION_DST_STAGE,
            vk::AccessFlags2::NONE,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ready_layout,
        );
        Ok(())
    }

    /// Подтверждает прохождение fence слота для дескрипторов внутреннего компоновщика.
    pub fn collect_slot(&mut self, frame_slot: usize) -> Result<(), GpuError> {
        if let Some(res) = self.resources.as_mut() {
            res.compositor.release_slot_after_fence(frame_slot)?;
            if let Some(pip) = res.pip_compositor.as_ref() {
                pip.release_slot_after_fence(frame_slot)?;
            }
        }
        Ok(())
    }

    /// Ставит картинку swapchain в очередь показа кодера с меткой времени сенсора (`VK_GOOGLE_display_timing`).
    /// Свои картинки не показываются — их отдаёт `deliver_ready_frame` (ошибка состояния).
    pub fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let Some(res) = self.resources.as_mut() else {
            return Err(VideoEncoderError::Gpu(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            }));
        };
        match &mut res.source {
            ImageSource::Swapchain(swapchain) => {
                swapchain.queue_present(&self.context, acquired, present_id, sensor_timestamp_ns)
            }
            #[cfg(not(target_os = "android"))]
            ImageSource::Own(_) => Err(VideoEncoderError::Gpu(GpuError::InvalidState {
                what: "у цели со своими картинками нет показа".to_owned(),
            })),
        }
    }

    /// Помечает семафор acquire как «висящий» после сбоя сабмита экрана до отправки в очередь. У своих картинок
    /// семафоров нет, но цель так же считается сломанной: новых картинок она не выдаёт.
    pub fn mark_acquire_tainted(&mut self) {
        self.tainted = true;
    }

    /// Дожидается окончания показов/GPU и освобождает картинки (swapchain и `VkSurfaceKHR` или свои), возвращая
    /// поверхность. Буферы готовых кадров, которые ещё держит приёмник, не ждутся и остаются живыми до их возврата.
    pub fn detach(mut self) -> Result<PresentationSurface, VideoEncoderDetachError> {
        let Some(mut res) = self.resources.take() else {
            return Ok(self.presentation.take().unwrap_or(PresentationSurface::Headless));
        };
        let presentation = self.presentation.take().unwrap_or(PresentationSurface::Headless);
        let wait_result = res
            .source
            .wait_released(&self.context, self.config.teardown_timeout, self.tainted);
        match wait_result {
            Ok(()) => {
                drop(res);
                Ok(presentation)
            }
            Err(error) => {
                tracing::error!(
                    target: "fasticamera::gpu::video_encoder",
                    %error,
                    "GPU/показ не освободились: swapchain и surface видеокодера намеренно оставлены в утечке"
                );
                std::mem::forget(res);
                Err(VideoEncoderDetachError {
                    error,
                    surface: presentation,
                })
            }
        }
    }
}

impl Drop for VideoEncoderSurfaceTarget {
    fn drop(&mut self) {
        let Some(mut res) = self.resources.take() else { return };
        let wait_result = res
            .source
            .wait_released_on_drop(&self.context, self.config.teardown_timeout, self.tainted);
        if let Err(error) = wait_result {
            tracing::error!(
                target: "fasticamera::gpu::video_encoder",
                %error,
                "освобождение VideoEncoderSurfaceTarget в Drop не удалось: оставляем ресурсы в утечке"
            );
            std::mem::forget(res);
        }
    }
}

/// Стадия-получатель перехода картинки кодера в раскладку готового кадра. На телефоне пустая (дальше только показ,
/// видимость даёт семафор). На ПК за переходом могут идти копия картинки в память процессора (`target/readback.rs`) и
/// перевод в байты (`target/ready.rs`): чтобы их барьеры встали за переходом, стадии должны пересекаться.
pub(super) const PRESENT_TRANSITION_DST_STAGE: vk::PipelineStageFlags2 = if cfg!(target_os = "android") {
    vk::PipelineStageFlags2::NONE
} else {
    vk::PipelineStageFlags2::ALL_COMMANDS
};

#[expect(clippy::too_many_arguments, reason = "все поля vk::ImageMemoryBarrier2")]
pub(super) fn record_image_barrier(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    src_stage: vk::PipelineStageFlags2,
    src_access: vk::AccessFlags2,
    dst_stage: vk::PipelineStageFlags2,
    dst_access: vk::AccessFlags2,
    old_layout: vk::ImageLayout,
    new_layout: vk::ImageLayout,
) {
    let barrier = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(src_stage)
        .src_access_mask(src_access)
        .dst_stage_mask(dst_stage)
        .dst_access_mask(dst_access)
        .old_layout(old_layout)
        .new_layout(new_layout)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })];
    let dep = vk::DependencyInfo::default().image_memory_barriers(&barrier);
    // SAFETY: командный буфер открыт для записи, image — живая картинка цели кодера.
    unsafe { device.cmd_pipeline_barrier2(command_buffer, &dep) };
}
