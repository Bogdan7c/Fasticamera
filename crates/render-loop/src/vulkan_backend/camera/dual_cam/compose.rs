//! Чистая геометрия композиции `Dual-Cam` PiP для экрана и одного выходного видеофайла (`VD17`, сессия 09).
//!
//! Отвечает за три инварианта:
//! 1. Прямоугольник карточки PiP (`Card3x4` по умолчанию или `MatchFrame`) считается в прямом
//!    пространстве кадра через `video_contract::compute_pip_rect`, а для видеокодера (`Identity` в
//!    альбомном буфере с `tkhd`-поворотом) проецируется в координаты буфера так, чтобы в плеере
//!    положение, пропорции карточки и направление тени совпадали с экраном.
//! 2. Перед композицией оба слоя (`base` и `pip`) подрезаются по центру (`crop_to_aspect_fill`) под
//!    фактические пропорции своих прямоугольников без растягивания.
//! 3. Зеркалирование фронтальной камеры в файле (`FrontMirror::LikePreview`) учитывает, что для
//!    портретных углов (`Degrees90` / `Degrees270`) горизонталь кадра лежит вдоль оси `Y` буфера.

use ash::vk;
use camera_contract::geometry::SensorOrientation;
use gpu_vulkan::compositor::LogicalRect;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::source_window::{HorizontalMirror, SourceRotation, SourceWindow};
use gpu_vulkan::storage_image::SampledImageView;
use video_contract::{DualCamWindowSource, PipGeometry, PipRectNormalized, PipSafeMargins, compute_pip_rect};

/// Один готовый слой для сборки запроса `PipCompositeRequest`.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct PreparedLayer {
    pub image: SampledImageView,
    pub window: SourceWindow,
    pub blur_radius_px: f32,
}

/// Упорядоченная пара слоёв `(base, pip)` для `PipCompositor`.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct ResolvedPipPair {
    pub base: PipLayerSource,
    pub pip: PipLayerSource,
}

/// Число четвертей оборота по часовой стрелке для `SensorOrientation`.
pub(in crate::vulkan_backend::camera) const fn orientation_quarter_turns(orientation: SensorOrientation) -> u8 {
    match orientation {
        SensorOrientation::Degrees0 => 0,
        SensorOrientation::Degrees90 => 1,
        SensorOrientation::Degrees180 => 2,
        SensorOrientation::Degrees270 => 3,
    }
}

/// Переводит число четвертей оборота (`0..=3`) в `SourceRotation`.
pub(in crate::vulkan_backend::camera) const fn rotation_from_quarter_turns(turns: u8) -> SourceRotation {
    match turns % 4 {
        0 => SourceRotation::Identity,
        1 => SourceRotation::Rotate90Cw,
        2 => SourceRotation::Rotate180,
        _ => SourceRotation::Rotate270Cw,
    }
}

/// Вычисляет относительный поворот и зеркало для фронтальной камеры внутри буфера видеокодера
/// с фиксированной стартовой ориентацией `primary_initial`.
///
/// При поворотах `90°`/`270°` горизонталь зрителя идёт по оси `Y` буфера; поскольку флаг зеркала
/// шейдера отражает локальную ось `X` до поворота источника, поворот источника сдвигается на `180°`.
pub(in crate::vulkan_backend::camera) fn encoder_secondary_window(
    window: SourceWindow,
    secondary_orientation: SensorOrientation,
    primary_initial: SensorOrientation,
    mirror_in_output: bool,
) -> SourceWindow {
    let sec_turns = orientation_quarter_turns(secondary_orientation);
    let init_turns = orientation_quarter_turns(primary_initial);
    let rel_turns = (sec_turns + 4 - init_turns) % 4;
    if !mirror_in_output {
        return window
            .with_rotation(rotation_from_quarter_turns(rel_turns))
            .with_mirror(HorizontalMirror::Off);
    }
    let mirrored_turns = if init_turns % 2 == 1 {
        (rel_turns + 2) % 4
    } else {
        rel_turns
    };
    window
        .with_rotation(rotation_from_quarter_turns(mirrored_turns))
        .with_mirror(HorizontalMirror::On)
}

/// Считает стиль и прямоугольник карточки PiP в логических координатах области показа `destination`.
pub(in crate::vulkan_backend::camera) fn project_pip_for_display(
    destination: LogicalRect,
    pip: &PipGeometry,
) -> PipCardStyle {
    let norm = compute_pip_rect(
        pip,
        destination.width.max(1) as f32,
        destination.height.max(1) as f32,
        PipSafeMargins::default(),
    );
    let card_w = (norm.width * destination.width as f32).round().max(4.0) as u32;
    let card_h = (norm.height * destination.height as f32).round().max(4.0) as u32;
    let card_x = destination.x + (norm.left * destination.width as f32).round().max(0.0) as u32;
    let card_y = destination.y + (norm.top * destination.height as f32).round().max(0.0) as u32;
    let clamped_w = card_w.min(destination.width.max(4));
    let clamped_h = card_h.min(destination.height.max(4));
    let clamped_x = card_x.clamp(
        destination.x,
        destination.x + destination.width.saturating_sub(clamped_w),
    );
    let clamped_y = card_y.clamp(
        destination.y,
        destination.y + destination.height.saturating_sub(clamped_h),
    );
    PipCardStyle::ios_default(LogicalRect {
        x: clamped_x,
        y: clamped_y,
        width: clamped_w,
        height: clamped_h,
    })
}

/// Считает стиль и прямоугольник карточки PiP в координатах буфера видеокодера (`SurfaceTransform::Identity`),
/// обращая стартовый поворот `primary_initial` так, чтобы в плеере (после поворота `tkhd`) карточка и её
/// тень лежали в нужном месте прямого кадра.
pub(in crate::vulkan_backend::camera) fn project_pip_for_encoder(
    encoder_extent: vk::Extent2D,
    primary_initial: SensorOrientation,
    pip: &PipGeometry,
) -> PipCardStyle {
    let turns = orientation_quarter_turns(primary_initial);
    let swaps = turns % 2 == 1;
    let (upright_w, upright_h) = if swaps {
        (encoder_extent.height.max(1) as f32, encoder_extent.width.max(1) as f32)
    } else {
        (encoder_extent.width.max(1) as f32, encoder_extent.height.max(1) as f32)
    };
    let norm = compute_pip_rect(pip, upright_w, upright_h, PipSafeMargins::default());
    let buf_norm = project_norm_rect_to_buffer(norm, turns);

    let bx = (buf_norm.left * encoder_extent.width as f32).round().max(0.0) as u32;
    let by = (buf_norm.top * encoder_extent.height as f32).round().max(0.0) as u32;
    let bw = ((buf_norm.width * encoder_extent.width as f32).round() as u32)
        .max(4)
        .min(encoder_extent.width.max(4));
    let bh = ((buf_norm.height * encoder_extent.height as f32).round() as u32)
        .max(4)
        .min(encoder_extent.height.max(4));
    let rect = LogicalRect {
        x: bx.min(encoder_extent.width.saturating_sub(bw)),
        y: by.min(encoder_extent.height.saturating_sub(bh)),
        width: bw,
        height: bh,
    };

    let mut style = PipCardStyle::ios_default(rect);
    let [sx, sy] = style.shadow_offset_px;
    style.shadow_offset_px = match turns {
        1 => [sy, -sx],
        2 => [-sx, -sy],
        3 => [-sy, sx],
        _ => [sx, sy],
    };
    style
}

fn project_norm_rect_to_buffer(norm: PipRectNormalized, turns: u8) -> PipRectNormalized {
    let x0 = norm.left;
    let y0 = norm.top;
    let x1 = norm.right();
    let y1 = norm.bottom();
    match turns % 4 {
        1 => PipRectNormalized {
            left: y0,
            top: (1.0 - x1).max(0.0),
            width: norm.height,
            height: norm.width,
        },
        2 => PipRectNormalized {
            left: (1.0 - x1).max(0.0),
            top: (1.0 - y1).max(0.0),
            width: norm.width,
            height: norm.height,
        },
        3 => PipRectNormalized {
            left: (1.0 - y1).max(0.0),
            top: x0,
            width: norm.height,
            height: norm.width,
        },
        _ => norm,
    }
}

/// Упорядочивает `primary` и `secondary` по `window_source` (`FrontInPip ↔ RearInPip`) и применяет
/// центральную подрезку `crop_to_aspect_fill` под точные пропорции `base_rect` и `pip_rect`.
pub(in crate::vulkan_backend::camera) fn resolve_pip_layers(
    primary: PreparedLayer,
    secondary: PreparedLayer,
    window_source: DualCamWindowSource,
    base_rect: LogicalRect,
    pip_rect: LogicalRect,
) -> ResolvedPipPair {
    let (base_raw, pip_raw) = match window_source {
        DualCamWindowSource::FrontInPip => (primary, secondary),
        DualCamWindowSource::RearInPip => (secondary, primary),
    };
    ResolvedPipPair {
        base: PipLayerSource {
            image: base_raw.image,
            window: base_raw.window.crop_to_aspect_fill(base_rect.width, base_rect.height),
            blur_radius_px: base_raw.blur_radius_px,
        },
        pip: PipLayerSource {
            image: pip_raw.image,
            window: pip_raw.window.crop_to_aspect_fill(pip_rect.width, pip_rect.height),
            blur_radius_px: pip_raw.blur_radius_px,
        },
    }
}

#[cfg(test)]
mod tests {
    use video_contract::{NormalizedCoord, PipAspectRatio, PipScale};

    use super::*;

    fn pip_at(cx: f32, cy: f32, scale: f32, aspect: PipAspectRatio) -> PipGeometry {
        PipGeometry {
            center_x: NormalizedCoord::try_new(cx).expect("cx"),
            center_y: NormalizedCoord::try_new(cy).expect("cy"),
            width_fraction: PipScale::try_new(scale).expect("scale"),
            aspect,
            window_source: DualCamWindowSource::FrontInPip,
        }
    }

    #[test]
    fn encoder_pip_projection_preserves_upright_aspect_and_top_left_corner_for_portrait_90() {
        let extent = vk::Extent2D {
            width: 1920,
            height: 1080,
        };
        let pip = pip_at(0.15, 0.20, 0.30, PipAspectRatio::Card3x4);
        let card = project_pip_for_encoder(extent, SensorOrientation::Degrees90, &pip);
        // В портрете `9:16` при повороте `Degrees90` вертикальная карточка `3:4` становится альбомной `4:3` в буфере.
        let buf_aspect = card.rect.width as f32 / card.rect.height as f32;
        assert!((buf_aspect - (4.0 / 3.0)).abs() < 0.03, "aspect={buf_aspect}");
        // Верхний левый угол прямого кадра лежит ближе к правому краю Y буфера и левому краю X буфера.
        assert!(card.rect.x < 500, "x={}", card.rect.x);
        assert!(card.rect.y > 500, "y={}", card.rect.y);
        assert!(card.shadow_offset_px[0] > 0.0 && card.shadow_offset_px[1].abs() < 1e-4);
    }

    #[test]
    fn encoder_secondary_mirror_uses_upright_horizontal_across_orientations() {
        let content = vk::Extent2D {
            width: 160,
            height: 120,
        };
        let base = SourceWindow::of_content(content);

        // Портрет 90° (тыл) + 270° (фронт): без зеркала -> Rotate180, с зеркалом -> Identity + MirrorOn.
        let unmirrored =
            encoder_secondary_window(base, SensorOrientation::Degrees270, SensorOrientation::Degrees90, false);
        assert_eq!(unmirrored.rotation(), SourceRotation::Rotate180);
        assert_eq!(unmirrored.mirror(), HorizontalMirror::Off);

        let mirrored =
            encoder_secondary_window(base, SensorOrientation::Degrees270, SensorOrientation::Degrees90, true);
        let (m, flags) = mirrored.compositor_mapping();
        // При `(ux=0, uy=0)` (в буфере `90°`: `bx=0, by=1`): должны читать левый-нижний угол прямого фронта (sx=1, sy=0)?
        // Нет, при зеркале `ux=0 -> sx=content.width-0.5, sy=content.height-0.5`? По факту `bx=0, by=1`:
        // зеркалим по вертикали буфера Y (= горизонтали в портрете): читает `(0.5, 0.5)` вместо `(159.5, 0.5)`.
        assert_ne!(
            m.texel_at_with_flags([0.0, 1.0], flags),
            unmirrored
                .compositor_mapping()
                .0
                .texel_at_with_flags([0.0, 1.0], unmirrored.compositor_mapping().1),
            "зеркало должно менять правый и левый край прямого портрета местами"
        );
        // Точка верха-низа по оси `uy` (вдоль X буфера) не должна отражаться!
        assert!(
            (m.texel_at_with_flags([0.0, 0.5], flags)[0] - 159.5).abs() < 1e-3,
            "верх прямого кадра остался верхом: {:?}",
            m.texel_at_with_flags([0.0, 0.5], flags)
        );
    }

    #[test]
    fn resolve_pip_layers_swaps_and_crops_layers_for_rear_in_pip() {
        let image = SampledImageView {
            view: vk::ImageView::null(),
            extent: vk::Extent2D {
                width: 160,
                height: 120,
            },
            format: vk::Format::R8G8B8A8_UNORM,
        };
        let primary = PreparedLayer {
            image,
            window: SourceWindow::of_content(vk::Extent2D { width: 160, height: 90 })
                .with_rotation(SourceRotation::Rotate90Cw),
            blur_radius_px: 5.0,
        };
        let secondary = PreparedLayer {
            image,
            window: SourceWindow::of_content(vk::Extent2D {
                width: 160,
                height: 120,
            })
            .with_rotation(SourceRotation::Rotate270Cw),
            blur_radius_px: 0.0,
        };
        let base_rect = LogicalRect {
            x: 0,
            y: 0,
            width: 900,
            height: 1600,
        };
        let pip_rect = LogicalRect {
            x: 50,
            y: 50,
            width: 300,
            height: 400,
        };
        let resolved = resolve_pip_layers(primary, secondary, DualCamWindowSource::RearInPip, base_rect, pip_rect);
        assert_eq!(resolved.base.blur_radius_px, 0.0);
        assert_eq!(resolved.pip.blur_radius_px, 5.0);
        // Фронт 4:3 в базе 9:16 должен подрезаться по оси ширины (буферный Y).
        assert!(resolved.base.window.mapping().step[1] < 120.0);
        // Тыл 16:9 в карточке 3:4 тоже должен подрезаться без растягивания (по высоте -> ось X буфера).
        assert!(resolved.pip.window.mapping().step[0] < 160.0);
    }
}
