//! Преобразования цветового профиля видео между контрактами `render-loop`, `isp-model` и `gpu-vulkan`.
//!
//! Модуль отвечает за:
//! * выбор `OutputProfile` для `VideoFastIsp` по активному `VideoProbeColorMode`;
//! * выбор режима swapchain кодера `VideoEncoderColorMode`;
//! * вычисление `CompositeViewOptions` (`View Assist` + слоты `VA6`) для экранного композитора
//!   без изменения содержимого `VideoOutputImage` и кодера.

use gpu_vulkan::compositor::{
    AssistantOverlayState, CompositeAssistantSlots, CompositeDisplayTransform, CompositeViewOptions,
};
use gpu_vulkan::swapchain::DisplayColorSpace;
use gpu_vulkan::video_encoder_target::VideoEncoderColorMode;
use isp_model::image::DisplayGamut;
use isp_model::output::OutputProfile;

use crate::reference_frames::{ReferenceColor, ReferenceGamut, ReferenceTransfer};
use crate::viewfinder::{VideoAssistantOverlayConfig, VideoProbeColorMode, VideoViewAssistMode};

/// Режим swapchain видеокодера для выбранного цветового профиля записи.
pub(in crate::vulkan_backend::camera) fn encoder_color_mode(color_mode: VideoProbeColorMode) -> VideoEncoderColorMode {
    match color_mode {
        VideoProbeColorMode::Hlg10 => VideoEncoderColorMode::TenBitHlg,
        VideoProbeColorMode::Pq10 { .. } => VideoEncoderColorMode::TenBitPq,
        VideoProbeColorMode::LogAcescct10 => VideoEncoderColorMode::TenBitLog,
        VideoProbeColorMode::Sdr8 => VideoEncoderColorMode::EightBitSdr,
    }
}

/// Профиль выхода `IspParams` / `VideoFastIsp` для активного видеопотока.
///
/// При неактивной единой видеоцепочке или в `Sdr8` сохраняется стандартный `OutputProfile::sdr(display_gamut)`.
pub(in crate::vulkan_backend::camera) fn output_profile_for_video_mode(
    color_mode: Option<VideoProbeColorMode>,
    display_gamut: DisplayGamut,
) -> OutputProfile {
    match color_mode {
        Some(VideoProbeColorMode::Hlg10) => OutputProfile::hdr_hlg_bt2020(),
        Some(VideoProbeColorMode::Pq10 { nominal_peak_nits }) => OutputProfile::hdr_pq_bt2020(nominal_peak_nits),
        Some(VideoProbeColorMode::LogAcescct10) => OutputProfile::log_acescct_ap1(),
        Some(VideoProbeColorMode::Sdr8) | None => OutputProfile::sdr(display_gamut),
    }
}

/// Цвет, в котором закодирована картинка цепочки режима `color_mode`: пара к [`output_profile_for_video_mode`],
/// записывается рядом с кадром-эталоном.
pub(in crate::vulkan_backend::camera) fn reference_color_for_video_mode(
    color_mode: VideoProbeColorMode,
    display_gamut: DisplayGamut,
) -> ReferenceColor {
    let (gamut, transfer) = match color_mode {
        VideoProbeColorMode::Hlg10 => (ReferenceGamut::Bt2020, ReferenceTransfer::Hlg),
        VideoProbeColorMode::Pq10 { .. } => (ReferenceGamut::Bt2020, ReferenceTransfer::Pq),
        VideoProbeColorMode::LogAcescct10 => (ReferenceGamut::AcesAp1, ReferenceTransfer::LogAcescct),
        VideoProbeColorMode::Sdr8 => {
            let gamut = match display_gamut {
                DisplayGamut::Srgb => ReferenceGamut::Srgb,
                DisplayGamut::DisplayP3 => ReferenceGamut::DisplayP3,
                DisplayGamut::Rec2020 => ReferenceGamut::Bt2020,
                DisplayGamut::AcesAp1 => ReferenceGamut::AcesAp1,
            };
            (gamut, ReferenceTransfer::Sdr)
        }
    };
    ReferenceColor { gamut, transfer }
}

/// Выбор шейдерного преобразования `ImageCompositor` для показа на SDR-дисплее.
pub(in crate::vulkan_backend::camera) fn display_transform_for_video(
    color_mode: VideoProbeColorMode,
    display_color_space: DisplayColorSpace,
    view_assist: VideoViewAssistMode,
) -> CompositeDisplayTransform {
    match (color_mode, display_color_space, view_assist) {
        (VideoProbeColorMode::Sdr8, _, _) => CompositeDisplayTransform::Passthrough,
        (VideoProbeColorMode::LogAcescct10, _, VideoViewAssistMode::FlatLog) => CompositeDisplayTransform::Passthrough,
        (VideoProbeColorMode::LogAcescct10, DisplayColorSpace::Srgb, VideoViewAssistMode::Rec709Preview) => {
            CompositeDisplayTransform::AcescctToSdrSrgb
        }
        (VideoProbeColorMode::LogAcescct10, DisplayColorSpace::DisplayP3, VideoViewAssistMode::Rec709Preview) => {
            CompositeDisplayTransform::AcescctToSdrDisplayP3
        }
        (VideoProbeColorMode::Hlg10, DisplayColorSpace::Srgb, _) => CompositeDisplayTransform::HdrHlgToSdrSrgb,
        (VideoProbeColorMode::Hlg10, DisplayColorSpace::DisplayP3, _) => {
            CompositeDisplayTransform::HdrHlgToSdrDisplayP3
        }
        (VideoProbeColorMode::Pq10 { .. }, DisplayColorSpace::Srgb, _) => CompositeDisplayTransform::HdrPqToSdrSrgb,
        (VideoProbeColorMode::Pq10 { .. }, DisplayColorSpace::DisplayP3, _) => {
            CompositeDisplayTransform::HdrPqToSdrDisplayP3
        }
    }
}

/// Экранные настройки показа видео в `CameraPipelines` (не влияют на `VideoOutputImage` и кодер).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(in crate::vulkan_backend::camera) struct ScreenViewState {
    pub active_video_color: Option<VideoProbeColorMode>,
    pub view_assist: VideoViewAssistMode,
    pub assistants: VideoAssistantOverlayConfig,
}

impl ScreenViewState {
    pub(super) fn composite_view_options(
        &self,
        video_chain_active: bool,
        display_color_space: DisplayColorSpace,
    ) -> CompositeViewOptions {
        let display_transform = if video_chain_active && let Some(color_mode) = self.active_video_color {
            display_transform_for_video(color_mode, display_color_space, self.view_assist)
        } else {
            CompositeDisplayTransform::Passthrough
        };
        let assistants = if video_chain_active {
            CompositeAssistantSlots {
                zebra_threshold: self.assistants.zebra_threshold,
                false_color: if self.assistants.false_color {
                    AssistantOverlayState::On
                } else {
                    AssistantOverlayState::Off
                },
                focus_peaking: if self.assistants.focus_peaking {
                    AssistantOverlayState::On
                } else {
                    AssistantOverlayState::Off
                },
            }
        } else {
            CompositeAssistantSlots::NONE
        };
        CompositeViewOptions {
            display_transform,
            assistants,
            blur_radius_px: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_view_options_map_all_four_profiles_and_view_assist() {
        let mut state = ScreenViewState::default();
        assert_eq!(
            state.composite_view_options(false, DisplayColorSpace::DisplayP3),
            CompositeViewOptions::PASSTHROUGH
        );

        state.active_video_color = Some(VideoProbeColorMode::LogAcescct10);
        assert_eq!(
            state
                .composite_view_options(true, DisplayColorSpace::Srgb)
                .display_transform,
            CompositeDisplayTransform::Passthrough
        );

        state.view_assist = VideoViewAssistMode::Rec709Preview;
        assert_eq!(
            state
                .composite_view_options(true, DisplayColorSpace::Srgb)
                .display_transform,
            CompositeDisplayTransform::AcescctToSdrSrgb
        );
        assert_eq!(
            state
                .composite_view_options(true, DisplayColorSpace::DisplayP3)
                .display_transform,
            CompositeDisplayTransform::AcescctToSdrDisplayP3
        );

        state.active_video_color = Some(VideoProbeColorMode::Pq10 {
            nominal_peak_nits: 1000,
        });
        assert_eq!(
            state
                .composite_view_options(true, DisplayColorSpace::DisplayP3)
                .display_transform,
            CompositeDisplayTransform::HdrPqToSdrDisplayP3
        );
        assert_eq!(
            output_profile_for_video_mode(state.active_video_color, DisplayGamut::Srgb),
            OutputProfile::hdr_pq_bt2020(1000)
        );
        assert_eq!(
            output_profile_for_video_mode(Some(VideoProbeColorMode::LogAcescct10), DisplayGamut::DisplayP3),
            OutputProfile::log_acescct_ap1()
        );
        assert_eq!(
            output_profile_for_video_mode(None, DisplayGamut::DisplayP3),
            OutputProfile::sdr(DisplayGamut::DisplayP3)
        );
    }
}
