//! Пайплайны видео-хвоста обоих вариантов выхода: обычный (всегда) и прямой в картинку кодера (если устройство умеет).
//!
//! Владелец решает, какой вариант записывать: запись в картинку кодера есть — прямой вариант, нет — обычный. Прямой
//! вариант существует только при [`VideoEncoderWriteSupport::Direct`]: иначе прямой записи нет, а вызов с картинкой
//! кодера — ошибка состояния, а не молчаливый откат.

use ash::vk;
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use isp_model::params::IspParams;

use super::config::{VideoEncoderWriteSupport, VideoTailColorMode, WarpWindowMode};
use super::tail_output::{TailExtraBindings, TailOutputKind, TailPassFlavor};
use super::tail_pass::VideoTailPass;
use crate::frame_style::FrameStyleBindings;
use crate::normalized_plane::CleanedCellImage;
use crate::quality::fast_video::{ColorLutCache, ShaperConstants, WhiteLevelRange};
use crate::quality::pass::PassPushConstants;

/// Какой вариант хвоста записывается в этом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TailOutputChoice {
    /// Только выходная картинка цепочки.
    PreviewOnly,
    /// Выходная картинка цепочки и картинка кодера; размер превью — как выбрано при создании
    /// ([`VideoEncoderWriteSupport`]).
    PreviewAndEncoderImage,
    /// Собственная ПОЛНОРАЗМЕРНАЯ картинка цепочки и картинка кодера, хотя прямые шаги обычно пишут половинное превью
    /// (фото во время записи). Пайплайны этого варианта собраны заранее, на кадре ничего не компилируется.
    FullPictureAndEncoderImage,
}

/// Оба набора пайплайнов видео-хвоста.
pub(super) struct VideoTailPasses {
    preview_only: VideoTailPass,
    /// `None` — прямые пайплайны не собирались (устройство без записи без формата или прямая запись выключена).
    with_encoder_image: Option<VideoTailPass>,
    /// Прямые пайплайны с полноразмерной собственной картинкой при половинном превью (`None` — при полном превью они и
    /// так основные, а при выключенной прямой записи их нет).
    with_encoder_image_and_full_picture: Option<VideoTailPass>,
}

impl VideoTailPasses {
    pub(super) fn new(
        context: &GpuContext,
        frame_slots: usize,
        color_mode: VideoTailColorMode,
        encoder_write: VideoEncoderWriteSupport,
        flavor: TailPassFlavor,
    ) -> Result<Self, GpuError> {
        let preview_only = VideoTailPass::new(context, frame_slots, color_mode, TailOutputKind::PreviewOnly, flavor)?;
        let direct_kind = match encoder_write {
            VideoEncoderWriteSupport::PreviewOnly => None,
            VideoEncoderWriteSupport::Direct => Some(TailOutputKind::PreviewAndEncoderImage),
            VideoEncoderWriteSupport::DirectWithHalfPreview => Some(TailOutputKind::HalfPreviewAndEncoderImage),
        };
        let with_encoder_image = match direct_kind {
            None => None,
            Some(kind) => Some(VideoTailPass::new(context, frame_slots, color_mode, kind, flavor)?),
        };
        // Половинное превью оставляет полноразмерную картинку нетронутой, а фото во время записи читает именно её:
        // второй набор прямых пайплайнов с полной картинкой собирается сразу, чтобы шаг с фото не компилировал шейдеры.
        let with_encoder_image_and_full_picture = match encoder_write {
            VideoEncoderWriteSupport::DirectWithHalfPreview => Some(VideoTailPass::new(
                context,
                frame_slots,
                color_mode,
                TailOutputKind::PreviewAndEncoderImage,
                flavor,
            )?),
            VideoEncoderWriteSupport::PreviewOnly | VideoEncoderWriteSupport::Direct => None,
        };
        Ok(Self {
            preview_only,
            with_encoder_image,
            with_encoder_image_and_full_picture,
        })
    }

    /// Собраны ли прямые пайплайны.
    pub(super) fn has_direct_variant(&self) -> bool {
        self.with_encoder_image.is_some()
    }

    /// Собран ли отдельный набор «прямая запись + полноразмерная картинка» (нужен только при половинном превью).
    pub(super) fn has_full_picture_variant(&self) -> bool {
        self.with_encoder_image_and_full_picture.is_some()
    }

    pub(super) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.preview_only.release_slot_after_fence(frame_slot)?;
        if let Some(direct) = &self.with_encoder_image {
            direct.release_slot_after_fence(frame_slot)?;
        }
        if let Some(full) = &self.with_encoder_image_and_full_picture {
            full.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }

    /// Привязывает ресурсы кадра выбранному варианту и проверяет dispatch. `extra_bindings.encoder` — картинка кодера для
    /// прямого варианта (`Some` ⇔ выбран [`TailOutputChoice::PreviewAndEncoderImage`]); `extra_bindings.summary` — буфер
    /// сводки двойника со сводкой.
    #[expect(
        clippy::too_many_arguments,
        reason = "привязка и проверка dispatch прохода видео-ISP"
    )]
    pub(super) fn prepare_and_check(
        &mut self,
        frame_slot: usize,
        params: &IspParams,
        cleaned_cell: CleanedCellImage<'_>,
        output_binding: DescriptorResource,
        frame_binding: DescriptorResource,
        style: FrameStyleBindings,
        lens_shading_binding: DescriptorResource,
        lut_cache: Option<&ColorLutCache>,
        effective_lut_params: Option<(ShaperConstants, WhiteLevelRange)>,
        target_extent: vk::Extent2D,
        crop_offset_cells: vk::Offset2D,
        warp_binding: Option<DescriptorResource>,
        output: TailOutputChoice,
        extra_bindings: TailExtraBindings,
    ) -> Result<PassPushConstants, GpuError> {
        let pass = self.pass_mut(output)?;
        pass.prepare_and_check(
            frame_slot,
            params,
            cleaned_cell,
            output_binding,
            frame_binding,
            style,
            lens_shading_binding,
            lut_cache,
            effective_lut_params,
            target_extent,
            crop_offset_cells,
            warp_binding,
            extra_bindings,
        )
    }

    pub(super) fn record(
        &self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        params: &IspParams,
        push: &PassPushConstants,
        warp_mode: WarpWindowMode,
        output: TailOutputChoice,
    ) -> Result<(), GpuError> {
        let pass = match output {
            TailOutputChoice::PreviewOnly => &self.preview_only,
            TailOutputChoice::PreviewAndEncoderImage => {
                self.with_encoder_image.as_ref().ok_or_else(|| GpuError::InvalidState {
                    what: "прямые пайплайны видео-хвоста не собраны".to_owned(),
                })?
            }
            TailOutputChoice::FullPictureAndEncoderImage => self
                .with_encoder_image_and_full_picture
                .as_ref()
                .ok_or_else(|| GpuError::InvalidState {
                    what: "прямые пайплайны с полноразмерной картинкой не собраны".to_owned(),
                })?,
        };
        pass.record(command_buffer, frame_slot, params, push, warp_mode)
    }

    /// Набор пайплайнов выбранного варианта (изменяемый: привязка ресурсов кадра).
    fn pass_mut(&mut self, output: TailOutputChoice) -> Result<&mut VideoTailPass, GpuError> {
        match output {
            TailOutputChoice::PreviewOnly => Ok(&mut self.preview_only),
            TailOutputChoice::PreviewAndEncoderImage => {
                self.with_encoder_image.as_mut().ok_or_else(|| GpuError::InvalidState {
                    what: "запись в картинку кодера запрошена, но прямые пайплайны видео-хвоста не собраны".to_owned(),
                })
            }
            TailOutputChoice::FullPictureAndEncoderImage => self
                .with_encoder_image_and_full_picture
                .as_mut()
                .ok_or_else(|| GpuError::InvalidState {
                    what: "прямые пайплайны с полноразмерной картинкой не собраны".to_owned(),
                }),
        }
    }
}
