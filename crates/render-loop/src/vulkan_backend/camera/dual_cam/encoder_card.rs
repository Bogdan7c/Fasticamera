//! Карточка `Dual-Cam` PiP для файла при прямой записи: основной ISP пишет кадр задней камеры прямо в картинку кодера,
//! а карточка с фронталкой (скругление, рамка, тень) рисуется поверх него уже в этой картинке.
//!
//! Дочерний модуль [`super`] (читает закрытые поля [`DualCamCoordinator`]). Свап слоёв (фронталка на фоне, задняя в
//! окошке) сюда не входит: там фоном стоит кадр второй цепочки, растянутый на весь кадр файла, — это путь с переносом.

use ash::vk;
use camera_contract::geometry::SensorOrientation;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use video_contract::DualCamWindowSource;

use super::DualCamCoordinator;
use super::compose::project_pip_for_encoder;
use super::paired::EncoderFront;

/// Какой слой файла пишет основной ISP в этом шаге, по режиму `Dual-Cam`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum EncoderBaseLayer {
    /// `Dual-Cam` выключен.
    NoSecondLayer,
    /// Фон файла — задняя камера (её и пишет основной ISP), фронталка — карточка.
    RearCamera,
    /// Фон файла — фронталка (свап слоёв), задняя — карточка.
    FrontCamera,
}

impl DualCamCoordinator {
    /// Какая камера стоит фоном файла сейчас.
    pub(in crate::vulkan_backend::camera) fn encoder_base_layer(&self) -> EncoderBaseLayer {
        if !self.config.enabled {
            return EncoderBaseLayer::NoSecondLayer;
        }
        match self.config.pip.window_source {
            DualCamWindowSource::FrontInPip => EncoderBaseLayer::RearCamera,
            DualCamWindowSource::RearInPip => EncoderBaseLayer::FrontCamera,
        }
    }

    /// Карточка PiP (слой фронталки и оформление в пикселях файла) для рисования поверх кадра задней, уже записанного
    /// прямой записью. `None` — карточки нет: `Dual-Cam` выключен, стоит свап слоёв или кадр фронталки ещё не готов
    /// (тогда в файле только кадр задней, как и на пути с переносом).
    pub(in crate::vulkan_backend::camera) fn resolve_encoder_card(
        &self,
        encoder_extent: vk::Extent2D,
        primary_initial_orientation: SensorOrientation,
        front: EncoderFront,
    ) -> Option<(PipLayerSource, PipCardStyle)> {
        if self.encoder_base_layer() != EncoderBaseLayer::RearCamera {
            return None;
        }
        let chain = self.isp_chain.as_ref()?;
        let mirror = self.config.mirror_front_in_output;
        let (image, window) = match front {
            EncoderFront::Latest => chain.encoder_source(primary_initial_orientation, mirror)?,
            EncoderFront::Retained(slot) => chain.retained_encoder_source(slot, primary_initial_orientation, mirror)?,
        };
        let card = project_pip_for_encoder(encoder_extent, primary_initial_orientation, &self.config.pip);
        Some((
            PipLayerSource {
                image,
                // Та же подрезка по пропорциям карточки, что у двухслойной композиции (`resolve_pip_layers`).
                window: window.crop_to_aspect_fill(card.rect.width, card.rect.height),
                blur_radius_px: 0.0,
            },
            card,
        ))
    }
}
