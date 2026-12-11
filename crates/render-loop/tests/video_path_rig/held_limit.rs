//! Подставной кодер с ограничением телефона: «одновременно можно держать N захваченных картинок».
//!
//! # Зачем
//! По правилам Vulkan приложение держит захваченными одновременно не больше `выдано − minImageCount + 1` картинок.
//! На телефоне `minImageCount = 18` и выдано 18, то есть ровно ОДНА картинка. Headless RADV этого ограничения не
//! знает, поэтому стенд не видел дефектов, которые на телефоне убивают запись (картинка получена и забыта — второй
//! получить нельзя, кодер остаётся без входа). [`HeldImagesLimit`] оборачивает любой приёмник и отвечает `Busy`, пока
//! удержано `limit` картинок; «удержана» — получена и ещё не поставлена в показ (`queue_present`).
//!
//! Итог ([`HeldImagesLog`]): сколько картинок удержано сейчас (к концу теста — утёкшие), наибольшее число
//! одновременно удержанных и сколько раз ответили `Busy` из-за предела.

use std::sync::{Arc, Mutex};

use ash::vk;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, EncoderDirectImage, VideoEncoderAcquire, VideoEncoderError,
};
use render_loop::viewfinder::VideoProbeTargetExtent;
use render_loop::vulkan_backend::VideoProbeSinkBackend;

/// Сколько картинок одновременно держит телефон (`выдано − minImageCount + 1` при 18 из 18).
pub const PHONE_HELD_IMAGES: usize = 1;

/// Сколько картинок одновременно держит приложение при запасе продукта (`PRODUCT_ENCODER_IMAGE_RESERVE`): `1 + запас`.
pub const PRODUCT_HELD_IMAGES: usize = 1 + render_loop::config::PRODUCT_ENCODER_IMAGE_RESERVE as usize;

/// Предел стендов по умолчанию: запас продукта; переменная `FASTICAMERA_TEST_HELD_IMAGES` (целое) подменяет его.
pub fn default_held_images() -> usize {
    std::env::var("FASTICAMERA_TEST_HELD_IMAGES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(PRODUCT_HELD_IMAGES)
}

/// Счётчики ограничителя (общие с тестом через `Arc`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HeldImagesLog {
    /// Картинки, получены и ещё не показаны. К концу теста, после показов, это УТЁКШИЕ картинки.
    pub held_now: usize,
    /// Наибольшее число одновременно удержанных картинок за прогон.
    pub max_held: usize,
    /// Сколько раз acquire отвечен `Busy` из-за предела (картинка у драйвера не бралась).
    pub refused_at_limit: usize,
}

/// Обёртка над приёмником кодера: ограничивает число одновременно удержанных картинок.
pub struct HeldImagesLimit {
    inner: Box<dyn VideoProbeSinkBackend>,
    limit: usize,
    log: Arc<Mutex<HeldImagesLog>>,
}

impl HeldImagesLimit {
    /// Оборачивает `inner`: одновременно допускается не больше `limit` захваченных картинок.
    pub fn new(inner: Box<dyn VideoProbeSinkBackend>, limit: usize) -> (Self, Arc<Mutex<HeldImagesLog>>) {
        let log = Arc::new(Mutex::new(HeldImagesLog::default()));
        (
            Self {
                inner,
                limit,
                log: Arc::clone(&log),
            },
            log,
        )
    }
}

impl VideoProbeSinkBackend for HeldImagesLimit {
    fn target_extent(&self) -> VideoProbeTargetExtent {
        self.inner.target_extent()
    }

    fn display_timing_supported(&self) -> bool {
        self.inner.display_timing_supported()
    }

    fn acquire_nonblocking(&mut self, lane: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        {
            let mut log = self.log.lock().expect("журнал ограничителя");
            if log.held_now >= self.limit {
                log.refused_at_limit += 1;
                return Ok(VideoEncoderAcquire::Busy);
            }
        }
        let acquisition = self.inner.acquire_nonblocking(lane)?;
        if matches!(acquisition, VideoEncoderAcquire::Ready(_)) {
            let mut log = self.log.lock().expect("журнал ограничителя");
            log.held_now += 1;
            log.max_held = log.max_held.max(log.held_now);
        }
        Ok(acquisition)
    }

    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.inner
            .record_compose(command_buffer, acquired, source, source_window)
    }

    fn record_compose_with_view(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
        view: &CompositeViewOptions,
    ) -> Result<(), GpuError> {
        self.inner
            .record_compose_with_view(command_buffer, acquired, source, source_window, view)
    }

    fn record_compose_pip(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        base: PipLayerSource,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        self.inner
            .record_compose_pip(command_buffer, acquired, base, pip, pip_card)
    }

    fn record_pip_card_over(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        self.inner.record_pip_card_over(command_buffer, acquired, pip, pip_card)
    }

    fn collect_slot(&mut self, lane: usize) -> Result<(), GpuError> {
        self.inner.collect_slot(lane)
    }

    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let result = self.inner.queue_present(acquired, present_id, sensor_timestamp_ns);
        // Картинка поставлена в показ (или показ отвергнут): приложение её больше не держит.
        let mut log = self.log.lock().expect("журнал ограничителя");
        log.held_now = log.held_now.saturating_sub(1);
        result
    }

    fn mark_acquire_tainted(&mut self) {
        self.inner.mark_acquire_tainted();
    }

    fn supports_direct_write(&self) -> bool {
        self.inner.supports_direct_write()
    }

    fn direct_write_image(&mut self, acquired: AcquiredEncoderImage) -> Result<EncoderDirectImage, GpuError> {
        self.inner.direct_write_image(acquired)
    }

    fn detach(self: Box<Self>) -> Result<(), String> {
        self.inner.detach()
    }

    fn surface_facts(&self) -> Option<render_loop::path_timing::EncoderSurfaceFacts> {
        self.inner.surface_facts()
    }
}
