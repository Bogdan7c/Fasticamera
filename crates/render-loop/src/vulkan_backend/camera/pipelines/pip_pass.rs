//! Ленивый двухслойный проход `PipCompositor` на экран внутри `CameraPipelines` (сессия 09).
//!
//! Не выделяет объектов GPU до первого кадра в режиме `Dual-Cam` и уничтожает их при смене
//! формата цели (после простоя GPU) либо вместе с `CameraPipelines`.

use gpu_vulkan::compositor::{BackgroundColor, CompositeViewOptions, LogicalRect};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipCompositeRequest, PipCompositor, PipLayerSource};
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use video_contract::PipGeometry;

use super::FrameTarget;
use crate::vulkan_backend::camera::dual_cam::compose::{PreparedLayer, project_pip_for_display, resolve_pip_layers};

/// Входные данные второго слоя для одного рисуемого кадра экрана.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct StagedDisplayPip {
    pub secondary_image: SampledImageView,
    pub secondary_window: SourceWindow,
    pub pip: PipGeometry,
    pub primary_blur_px: f32,
}

/// Записывает двухслойную композицию `Dual-Cam` PiP в `frame.pattern_target` за один фрагментный проход.
pub(super) fn record_display_pip(
    slot_holder: &mut Option<PipCompositor>,
    frame: &FrameTarget,
    destination: LogicalRect,
    primary_image: SampledImageView,
    primary_window: SourceWindow,
    staged: StagedDisplayPip,
    view: &CompositeViewOptions,
) -> Result<(), GpuError> {
    let Some(compositor) = slot_holder.as_mut() else {
        return Err(GpuError::InvalidState {
            what: "PipCompositor не инициализирован".to_owned(),
        });
    };
    let pip_card: PipCardStyle = project_pip_for_display(destination, &staged.pip);
    let pair = resolve_pip_layers(
        PreparedLayer {
            image: primary_image,
            window: primary_window,
            blur_radius_px: staged.primary_blur_px,
        },
        PreparedLayer {
            image: staged.secondary_image,
            window: staged.secondary_window,
            blur_radius_px: 0.0,
        },
        staged.pip.window_source,
        destination,
        pip_card.rect,
    );
    let base: PipLayerSource = pair.base;
    let pip: PipLayerSource = pair.pip;
    compositor.record(
        frame.command_buffer,
        frame.pattern_target,
        &PipCompositeRequest {
            transform: frame.transform,
            destination,
            background: BackgroundColor::BLACK,
            frame_slot: frame.ring_slot,
            base,
            pip,
            pip_card,
            view: *view,
        },
    )
}
