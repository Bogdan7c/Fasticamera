//! Двухслойный GPU-компоновщик для режима `Dual-Cam` PiP ([`PipCompositor`]).
//!
//! За один фрагментный проход (`shaders/image_compositor_pip.frag`) склеивает основной слой и
//! скруглённое окошко PiP с тонкой рамкой и мягкой тенью прямо в swapchain экрана или кодера.
//! Как и [`crate::compositor::ImageCompositor`], проверяет освобождение слотов дескрипторов и
//! per-slot uniform-буферов через [`PipCompositor::release_slot_after_fence`].

use ash::vk;

use crate::compositor::{BackgroundColor, CompositeViewOptions, LogicalRect};
use crate::compute::descriptors::DescriptorRing;
use crate::compute::{BindingKind, BindingWrite, DescriptorResource};
use crate::context::GpuContext;
use crate::error::{GpuError, run_step};
use crate::host_buffer::{HostBuffer, HostBufferUsage};
use crate::live_objects::{OwnedPipeline, OwnedPipelineLayout};
use crate::raw_mosaic_preview::{ColorBlend, create_pipeline, create_pipeline_with_blend};
use crate::shaders::blobs;
use crate::source_window::SourceWindow;
use crate::storage_image::SampledImageView;
use crate::test_pattern::{PatternTarget, SurfaceTransform};

/// Размер uniform-блока `PipCompositeUniform`: 11 × vec4/uvec4 = 176 байт.
const UNIFORM_BYTES: usize = 11 * 16;

/// Источник одного слоя в [`PipCompositeRequest`].
#[derive(Debug, Clone, Copy)]
pub struct PipLayerSource {
    /// Готовая картинка в раскладке `SHADER_READ_ONLY_OPTIMAL`.
    pub image: SampledImageView,
    /// Полезное окно, поворот и зеркало источника.
    pub window: SourceWindow,
    /// Радиус мягкого размытия (`0.0` — без размытия; используется при удержании `0.6× ↔ 1×`).
    pub blur_radius_px: f32,
}

/// Оформление карточки PiP в логических пикселях цели.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PipCardStyle {
    /// Прямоугольник карточки в логических пикселях цели.
    pub rect: LogicalRect,
    /// Радиус скругления углов, логические пиксели.
    pub corner_radius_px: f32,
    /// Толщина внутренней светлой рамки, логические пиксели.
    pub border_width_px: f32,
    /// Цвет и прозрачность рамки `[r, g, b, a]`.
    pub border_color: [f32; 4],
    /// Смещение тени `(dx, dy)`, логические пиксели.
    pub shadow_offset_px: [f32; 2],
    /// Разброс мягкой тени, логические пиксели.
    pub shadow_spread_px: f32,
    /// Пиковая непрозрачность тени `0.0..=1.0`.
    pub shadow_alpha: f32,
}

impl PipCardStyle {
    /// Стиль карточки PiP по умолчанию в духе iOS, пропорционально масштабируемый от ширины окошка.
    pub fn ios_default(rect: LogicalRect) -> Self {
        let min_side = rect.width.min(rect.height) as f32;
        Self {
            rect,
            corner_radius_px: (min_side * 0.10).clamp(10.0, 56.0),
            border_width_px: (min_side * 0.006).clamp(1.25, 4.0),
            border_color: [0.95, 0.95, 0.95, 0.42],
            shadow_offset_px: [0.0, (min_side * 0.014).clamp(2.0, 12.0)],
            shadow_spread_px: (min_side * 0.05).clamp(8.0, 36.0),
            shadow_alpha: 0.34,
        }
    }
}

/// Запрос на композицию одного кадра Dual-Cam PiP.
#[derive(Debug, Clone, Copy)]
pub struct PipCompositeRequest {
    /// Поворот дисплея (`SurfaceTransform::Identity` для кодера).
    pub transform: SurfaceTransform,
    /// Прямоугольник основного кадра в логических пикселях цели.
    pub destination: LogicalRect,
    /// Цвет letterbox вне основного кадра.
    pub background: BackgroundColor,
    /// Слот кольца кадров (набор дескрипторов и uniform-буфер этого слота переписываются).
    pub frame_slot: usize,
    /// Основной (фоновый) слой.
    pub base: PipLayerSource,
    /// Плавающий слой в окошке PiP.
    pub pip: PipLayerSource,
    /// Геометрия и оформление карточки PiP.
    pub pip_card: PipCardStyle,
    /// Экранный `View Assist` и ассистенты `VA6` (`PASSTHROUGH` для кодера).
    pub view: CompositeViewOptions,
}

/// Двухслойный компоновщик PiP под один формат цели.
///
/// Порядок полей = порядок уничтожения: пайплайн → layout → наборы → uniform-буферы.
pub struct PipCompositor {
    pipeline: OwnedPipeline,
    /// Вариант «только карточка поверх готового кадра» (предумноженное смешивание, цель загружается).
    card_over_pipeline: OwnedPipeline,
    pipeline_layout: OwnedPipelineLayout,
    descriptors: DescriptorRing,
    uniforms: Vec<HostBuffer>,
    context: GpuContext,
}

impl std::fmt::Debug for PipCompositor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "PipCompositor({:?})", self.pipeline)
    }
}

impl PipCompositor {
    /// Создаёт графический пайплайн PiP под формат `target_format` и `frame_slots` слотов.
    pub fn new(context: &GpuContext, target_format: vk::Format, frame_slots: usize) -> Result<Self, GpuError> {
        let descriptors = DescriptorRing::new(
            context,
            &[
                BindingKind::CombinedImageSampler,
                BindingKind::CombinedImageSampler,
                BindingKind::UniformBuffer,
            ],
            vk::ShaderStageFlags::FRAGMENT,
            frame_slots,
            "vkCreateDescriptorSetLayout/Pool(PiP-компоновщик)",
        )?;
        let mut uniforms = Vec::with_capacity(frame_slots);
        for _ in 0..frame_slots {
            uniforms.push(HostBuffer::new(
                context,
                UNIFORM_BYTES as u64,
                HostBufferUsage::UniformParameters,
            )?);
        }
        let set_layouts = [descriptors.set_layout()];
        let layout_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts);
        // SAFETY: устройство валидно; set_layouts жив до конца вызова.
        let pipeline_layout = OwnedPipelineLayout::from_raw(
            context,
            run_step(
                unsafe { context.device().create_pipeline_layout(&layout_info, None) },
                "vkCreatePipelineLayout(PiP-компоновщик)",
            )?,
        );
        let pipeline = create_pipeline(
            context,
            target_format,
            blobs::IMAGE_COMPOSITOR_PIP_FRAG,
            &pipeline_layout,
            "vkCreateGraphicsPipelines(PiP-компоновщик)",
        )?;
        // Карточка поверх кадра, который прямой записью уже лежит в цели: тот же layout и uniform, другой фрагментный
        // шейдер и смешивание «поверх». Собирается здесь же, чтобы на пути кадра пайплайны не компилировались.
        let card_over_pipeline = create_pipeline_with_blend(
            context,
            target_format,
            blobs::IMAGE_COMPOSITOR_PIP_CARD_OVER_FRAG,
            &pipeline_layout,
            ColorBlend::PremultipliedOver,
            "vkCreateGraphicsPipelines(PiP-карточка поверх кадра)",
        )?;
        Ok(Self {
            pipeline,
            card_over_pipeline,
            pipeline_layout,
            descriptors,
            uniforms,
            context: context.clone(),
        })
    }

    /// Число слотов кольца кадров.
    pub fn frame_slots(&self) -> usize {
        self.descriptors.slot_count()
    }

    /// Подтверждает, что fence сабмита, использовавшего `frame_slot`, сигнален.
    pub fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.descriptors.release_after_fence(frame_slot)
    }

    /// Записывает ТОЛЬКО карточку PiP (скругление, рамка, тень) поверх содержимого цели, которое там уже лежит
    /// (основной кадр записан раньше, например прямой записью ISP). Цель в `COLOR_ATTACHMENT_OPTIMAL`, содержимое
    /// сохраняется (`loadOp = LOAD`), рисуется только прямоугольник карточки с тенью. Результат равен
    /// [`Self::record`] с тем же основным слоем в пределах округления смешивания (слой `base` запроса не читается, но
    /// должен быть валиден: берите картинку окошка).
    pub fn record_card_over(
        &mut self,
        command_buffer: vk::CommandBuffer,
        target: PatternTarget,
        request: &PipCompositeRequest,
    ) -> Result<(), GpuError> {
        let area = card_over_area(target.extent, &request.pip_card);
        if area.extent.width == 0 || area.extent.height == 0 {
            // Карточка целиком вне цели: рисовать нечего (пустая область рендера недопустима).
            return Ok(());
        }
        self.record_with(command_buffer, target, request, CardPass::OverExisting(area))
    }

    /// Записывает проход композиции PiP в `command_buffer` для цели `target`.
    pub fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        target: PatternTarget,
        request: &PipCompositeRequest,
    ) -> Result<(), GpuError> {
        self.record_with(command_buffer, target, request, CardPass::WholeFrame)
    }

    fn record_with(
        &mut self,
        command_buffer: vk::CommandBuffer,
        target: PatternTarget,
        request: &PipCompositeRequest,
        pass: CardPass,
    ) -> Result<(), GpuError> {
        request.base.window.validate_within(request.base.image.extent)?;
        request.pip.window.validate_within(request.pip.image.extent)?;
        let uniform_bytes = pack_uniform_bytes(target, request)?;
        let Some(uniform_buf) = self.uniforms.get_mut(request.frame_slot) else {
            return Err(GpuError::InvalidArgument {
                what: format!(
                    "frame_slot {} вне диапазона 0..{}",
                    request.frame_slot,
                    self.uniforms.len()
                ),
            });
        };
        let uniform_binding = uniform_buf.binding();
        self.descriptors.write(
            request.frame_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: DescriptorResource::ReadOnlyImage {
                        view: request.base.image.view,
                    },
                },
                BindingWrite {
                    binding: 1,
                    resource: DescriptorResource::ReadOnlyImage {
                        view: request.pip.image.view,
                    },
                },
                BindingWrite {
                    binding: 2,
                    resource: uniform_binding,
                },
            ],
        )?;
        uniform_buf.write_bytes(0, &uniform_bytes)?;
        let set = self.descriptors.bind_for_recording(request.frame_slot)?;
        let device = self.context.device();
        // SAFETY: командный буфер открыт вне рендеринга, цель в COLOR_ATTACHMENT_OPTIMAL,
        // пайплайн/layout/набор принадлежат self.
        unsafe {
            begin_rendering(device, command_buffer, target, request.background, pass);
            let pipeline = match pass {
                CardPass::WholeFrame => self.pipeline.handle(),
                CardPass::OverExisting(_) => self.card_over_pipeline.handle(),
            };
            device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline);
            device.cmd_bind_descriptor_sets(
                command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                self.pipeline_layout.handle(),
                0,
                &[set],
                &[],
            );
            device.cmd_draw(command_buffer, 3, 1, 0, 0);
            device.cmd_end_rendering(command_buffer);
        }
        Ok(())
    }
}

/// Какой проход PiP записывается.
#[derive(Debug, Clone, Copy)]
enum CardPass {
    /// Весь кадр: очистка цели, основной слой и карточка (однопроходный вариант).
    WholeFrame,
    /// Только карточка поверх готового содержимого цели; `area` — рисуемый прямоугольник (карточка и её тень).
    OverExisting(vk::Rect2D),
}

/// Прямоугольник цели, который затрагивает карточка вместе с мягкой тенью (с запасом в пиксель на сглаживание кромки),
/// обрезанный по цели. Остальные пиксели цели карточка не меняет.
fn card_over_area(target: vk::Extent2D, style: &PipCardStyle) -> vk::Rect2D {
    let shadow_reach = if style.shadow_alpha > 0.0 {
        style.shadow_spread_px.max(1.0) + style.shadow_offset_px[0].abs().max(style.shadow_offset_px[1].abs())
    } else {
        0.0
    };
    // 1,5 пикселя шейдерной кромки + 1 запасной: граница прямоугольника не режет сглаженный край.
    let margin = (shadow_reach + 2.5).ceil() as i64;
    let left = (i64::from(style.rect.x) - margin).max(0);
    let top = (i64::from(style.rect.y) - margin).max(0);
    let right = (i64::from(style.rect.x) + i64::from(style.rect.width) + margin).min(i64::from(target.width));
    let bottom = (i64::from(style.rect.y) + i64::from(style.rect.height) + margin).min(i64::from(target.height));
    vk::Rect2D {
        offset: vk::Offset2D {
            x: i32::try_from(left).unwrap_or(0),
            y: i32::try_from(top).unwrap_or(0),
        },
        extent: vk::Extent2D {
            width: u32::try_from((right - left).max(0)).unwrap_or(0),
            height: u32::try_from((bottom - top).max(0)).unwrap_or(0),
        },
    }
}

fn pack_uniform_bytes(target: PatternTarget, request: &PipCompositeRequest) -> Result<[u8; UNIFORM_BYTES], GpuError> {
    let invalid = |what: String| GpuError::InvalidArgument { what };
    if target.extent.width == 0 || target.extent.height == 0 {
        return Err(invalid("нулевой размер цели PiP-компоновщика".to_owned()));
    }
    if request.base.image.extent.width == 0 || request.base.image.extent.height == 0 {
        return Err(invalid("нулевой размер основного слоя PiP-компоновщика".to_owned()));
    }
    if request.pip.image.extent.width == 0 || request.pip.image.extent.height == 0 {
        return Err(invalid("нулевой размер слоя окошка PiP-компоновщика".to_owned()));
    }
    if request.destination.width == 0 || request.destination.height == 0 {
        return Err(invalid(format!("пустой destination {:?}", request.destination)));
    }
    if request.pip_card.rect.width == 0 || request.pip_card.rect.height == 0 {
        return Err(invalid(format!("пустой pip_card.rect {:?}", request.pip_card.rect)));
    }
    if request.background.0.iter().any(|c| !c.is_finite()) {
        return Err(invalid(format!("нечисловой цвет фона {:?}", request.background)));
    }
    for (label, blur) in [
        ("base.blur_radius_px", request.base.blur_radius_px),
        ("pip.blur_radius_px", request.pip.blur_radius_px),
    ] {
        if !blur.is_finite() || blur < 0.0 {
            return Err(invalid(format!("недопустимый {label}: {blur}")));
        }
    }
    let style = request.pip_card;
    if !style.corner_radius_px.is_finite()
        || style.corner_radius_px < 0.0
        || !style.border_width_px.is_finite()
        || style.border_width_px < 0.0
        || style.border_color.iter().any(|c| !c.is_finite())
        || style.shadow_offset_px.iter().any(|c| !c.is_finite())
        || !style.shadow_spread_px.is_finite()
        || style.shadow_spread_px < 0.0
        || !style.shadow_alpha.is_finite()
        || !(0.0..=1.0).contains(&style.shadow_alpha)
    {
        return Err(invalid("некорректные числовые параметры стиля PiP".to_owned()));
    }
    if request.view.blur_radius_px != 0.0
        && (!request.view.blur_radius_px.is_finite() || request.view.blur_radius_px < 0.0)
    {
        return Err(invalid(format!(
            "недопустимый view.blur_radius_px: {}",
            request.view.blur_radius_px
        )));
    }
    let (assistant_mask, zebra_bits) = request.view.assistants.encode_mask_and_zebra()?;
    let display_turns = request.transform.quarter_turns()?;
    // Двухслойная композиция поворот показа не поддерживает: молча проигнорировать его значило бы показать
    // картинку без контр-вращения, которое вызывающий считает применённым. Вызывающий снимает его явно.
    for (label, layer) in [("основной слой", &request.base), ("слой окошка", &request.pip)] {
        if layer.window.display_roll().is_some() {
            return Err(invalid(format!(
                "{label} PiP-компоновщика: поворот показа не поддерживается (снимите его через SourceWindow::without_display_roll)"
            )));
        }
    }
    let (base_mapping, base_flags) = request.base.window.compositor_mapping();
    let (pip_mapping, pip_flags) = request.pip.window.compositor_mapping();
    let [bo_x, bo_y, bs_x, bs_y, bc_x, bc_y] = base_mapping.to_floats();
    let [po_x, po_y, ps_x, ps_y, pc_x, pc_y] = pip_mapping.to_floats();

    let mut out = [0_u8; UNIFORM_BYTES];
    let mut offset = 0;

    write_u32_vec4(
        &mut out,
        &mut offset,
        [target.extent.width, target.extent.height, display_turns, base_flags],
    );
    write_u32_vec4(
        &mut out,
        &mut offset,
        [
            pip_flags,
            request.view.display_transform as u32,
            assistant_mask,
            zebra_bits,
        ],
    );
    write_f32_vec4(
        &mut out,
        &mut offset,
        [
            request.destination.x as f32,
            request.destination.y as f32,
            request.destination.width as f32,
            request.destination.height as f32,
        ],
    );
    write_f32_vec4(&mut out, &mut offset, [bo_x, bo_y, bs_x, bs_y]);
    write_f32_vec4(
        &mut out,
        &mut offset,
        [bc_x, bc_y, request.base.blur_radius_px, request.pip.blur_radius_px],
    );
    write_f32_vec4(
        &mut out,
        &mut offset,
        [
            style.rect.x as f32,
            style.rect.y as f32,
            style.rect.width as f32,
            style.rect.height as f32,
        ],
    );
    write_f32_vec4(&mut out, &mut offset, [po_x, po_y, ps_x, ps_y]);
    write_f32_vec4(
        &mut out,
        &mut offset,
        [pc_x, pc_y, style.corner_radius_px, style.border_width_px],
    );
    write_f32_vec4(&mut out, &mut offset, request.background.0);
    write_f32_vec4(&mut out, &mut offset, style.border_color);
    write_f32_vec4(
        &mut out,
        &mut offset,
        [
            style.shadow_offset_px[0],
            style.shadow_offset_px[1],
            style.shadow_spread_px,
            style.shadow_alpha,
        ],
    );
    debug_assert_eq!(offset, UNIFORM_BYTES);
    Ok(out)
}

fn write_u32_vec4(out: &mut [u8; UNIFORM_BYTES], offset: &mut usize, words: [u32; 4]) {
    for word in words {
        out[*offset..*offset + 4].copy_from_slice(&word.to_ne_bytes());
        *offset += 4;
    }
}

fn write_f32_vec4(out: &mut [u8; UNIFORM_BYTES], offset: &mut usize, floats: [f32; 4]) {
    for val in floats {
        out[*offset..*offset + 4].copy_from_slice(&val.to_ne_bytes());
        *offset += 4;
    }
}

/// Начинает динамический рендеринг с очисткой цели в цвет фона.
///
/// # Safety
/// `command_buffer` в состоянии записи вне другого рендеринга; цель в `COLOR_ATTACHMENT_OPTIMAL`.
unsafe fn begin_rendering(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    target: PatternTarget,
    background: BackgroundColor,
    pass: CardPass,
) {
    let (load_op, render_area) = match pass {
        CardPass::WholeFrame => (
            vk::AttachmentLoadOp::CLEAR,
            vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: target.extent,
            },
        ),
        CardPass::OverExisting(area) => (vk::AttachmentLoadOp::LOAD, area),
    };
    let color_attachments = [vk::RenderingAttachmentInfo::default()
        .image_view(target.view)
        .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .load_op(load_op)
        .store_op(vk::AttachmentStoreOp::STORE)
        .clear_value(vk::ClearValue {
            color: vk::ClearColorValue { float32: background.0 },
        })];
    let rendering_info = vk::RenderingInfo::default()
        .render_area(render_area)
        .layer_count(1)
        .color_attachments(&color_attachments);
    let viewport = vk::Viewport {
        x: 0.0,
        y: 0.0,
        width: target.extent.width as f32,
        height: target.extent.height as f32,
        min_depth: 0.0,
        max_depth: 1.0,
    };
    // SAFETY: см. контракт функции.
    unsafe {
        device.cmd_begin_rendering(command_buffer, &rendering_info);
        device.cmd_set_viewport(command_buffer, 0, &[viewport]);
        device.cmd_set_scissor(command_buffer, 0, &[render_area]);
    }
}

#[cfg(test)]
mod card_area_tests {
    use super::*;

    fn card(x: u32, y: u32, shadow_alpha: f32) -> PipCardStyle {
        PipCardStyle {
            rect: LogicalRect {
                x,
                y,
                width: 100,
                height: 60,
            },
            corner_radius_px: 8.0,
            border_width_px: 2.0,
            border_color: [1.0; 4],
            shadow_offset_px: [0.0, 6.0],
            shadow_spread_px: 10.0,
            shadow_alpha,
        }
    }

    const TARGET: vk::Extent2D = vk::Extent2D {
        width: 1000,
        height: 500,
    };

    #[test]
    fn the_area_covers_the_card_with_its_shadow_and_a_smoothing_margin() {
        let area = card_over_area(TARGET, &card(300, 200, 0.5));
        // Тень уходит на spread + смещение (10 + 6) и ещё запас кромки 2,5 пикселя, округление вверх.
        assert_eq!(
            area.offset,
            vk::Offset2D {
                x: 300 - 19,
                y: 200 - 19
            }
        );
        assert_eq!(
            area.extent,
            vk::Extent2D {
                width: 100 + 38,
                height: 60 + 38
            }
        );
    }

    #[test]
    fn without_a_shadow_only_the_edge_margin_remains() {
        let area = card_over_area(TARGET, &card(300, 200, 0.0));
        assert_eq!(area.offset, vk::Offset2D { x: 297, y: 197 });
        assert_eq!(area.extent, vk::Extent2D { width: 106, height: 66 });
    }

    #[test]
    fn the_area_is_clamped_to_the_target_and_never_goes_negative() {
        let area = card_over_area(TARGET, &card(0, 450, 0.5));
        assert_eq!(area.offset, vk::Offset2D { x: 0, y: 450 - 19 });
        assert_eq!(area.extent.width, 100 + 19, "слева упёрлись в край цели");
        assert_eq!(area.extent.height, 500 - (450 - 19), "снизу обрезано по цели");
        let outside = card_over_area(TARGET, &card(5000, 5000, 0.5));
        assert_eq!(
            outside.extent,
            vk::Extent2D { width: 0, height: 0 },
            "карточка вне цели: рисовать нечего"
        );
    }
}
