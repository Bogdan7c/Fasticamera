//! Варианты выхода видео-хвоста: только превью-картинка цепочки или превью плюс прямая запись в картинку кодера.
//!
//! Обычный вариант пишет только в [`super::VideoOutputImage`] (`rgb10_a2`) и работает на любом устройстве. Прямой вариант
//! тот же шейдер с ещё одной привязкой в конце списка — картинкой swapchain кодера без формата (нужна
//! `shaderStorageImageWriteWithoutFormat`, поэтому прямые пайплайны собираются только когда устройство её включило).

use gpu_vulkan::compute::BindingKind;

use crate::shaders::blobs;

/// Какие картинки пишет вариант хвоста.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TailOutputKind {
    /// Только выходная картинка цепочки (превью экрана, фото, дубль).
    PreviewOnly,
    /// Выходная картинка цепочки и картинка swapchain кодера (одним проходом, без переноса).
    PreviewAndEncoderImage,
    /// То же, но превью — вдвое меньшая картинка (одно значение на ячейку 2×2).
    HalfPreviewAndEncoderImage,
}

/// SPIR-V шести хвостов одного варианта выхода.
pub(super) struct TailSpirv {
    pub ha_dual_lut: &'static [u8],
    pub warp_dual_lut: &'static [u8],
    pub ha_acescct: &'static [u8],
    pub warp_acescct: &'static [u8],
    pub ha_exact: &'static [u8],
    pub warp_exact: &'static [u8],
}

impl TailOutputKind {
    /// SPIR-V хвостов этого варианта.
    pub(super) fn spirv(self) -> TailSpirv {
        match self {
            Self::PreviewOnly => TailSpirv {
                ha_dual_lut: blobs::VIDEO_FUSED_HA_DUAL_LUT_RGB10A2_COMP,
                warp_dual_lut: blobs::VIDEO_FUSED_WARP_DUAL_LUT_RGB10A2_COMP,
                ha_acescct: blobs::VIDEO_FUSED_HA_ACESCCT_RGB10A2_COMP,
                warp_acescct: blobs::VIDEO_FUSED_WARP_ACESCCT_RGB10A2_COMP,
                ha_exact: blobs::VIDEO_FUSED_HA_EXACT_RGB10A2_COMP,
                warp_exact: blobs::VIDEO_FUSED_WARP_EXACT_RGB10A2_COMP,
            },
            Self::HalfPreviewAndEncoderImage => TailSpirv {
                ha_dual_lut: blobs::VIDEO_FUSED_HA_DUAL_LUT_RGB10A2_DIRECT_HALF_COMP,
                warp_dual_lut: blobs::VIDEO_FUSED_WARP_DUAL_LUT_RGB10A2_DIRECT_HALF_COMP,
                ha_acescct: blobs::VIDEO_FUSED_HA_ACESCCT_RGB10A2_DIRECT_HALF_COMP,
                warp_acescct: blobs::VIDEO_FUSED_WARP_ACESCCT_RGB10A2_DIRECT_HALF_COMP,
                ha_exact: blobs::VIDEO_FUSED_HA_EXACT_RGB10A2_DIRECT_HALF_COMP,
                warp_exact: blobs::VIDEO_FUSED_WARP_EXACT_RGB10A2_DIRECT_HALF_COMP,
            },
            Self::PreviewAndEncoderImage => TailSpirv {
                ha_dual_lut: blobs::VIDEO_FUSED_HA_DUAL_LUT_RGB10A2_DIRECT_COMP,
                warp_dual_lut: blobs::VIDEO_FUSED_WARP_DUAL_LUT_RGB10A2_DIRECT_COMP,
                ha_acescct: blobs::VIDEO_FUSED_HA_ACESCCT_RGB10A2_DIRECT_COMP,
                warp_acescct: blobs::VIDEO_FUSED_WARP_ACESCCT_RGB10A2_DIRECT_COMP,
                ha_exact: blobs::VIDEO_FUSED_HA_EXACT_RGB10A2_DIRECT_COMP,
                warp_exact: blobs::VIDEO_FUSED_WARP_EXACT_RGB10A2_DIRECT_COMP,
            },
        }
    }

    /// Привязки пайплайна этого варианта: `base` (обычные) плюс, для прямого варианта, две записи картинок кодера:
    /// основная и дубль (дубль включается словом размещения кадра, см. `placement`).
    pub(super) fn bindings(self, base: &[BindingKind]) -> Vec<BindingKind> {
        let mut bindings = base.to_vec();
        if self != Self::PreviewOnly {
            bindings.push(BindingKind::StorageImageWrite);
            bindings.push(BindingKind::StorageImageWrite);
        }
        bindings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_direct_variant_appends_the_main_and_the_duplicate_storage_write_bindings() {
        let base = [
            BindingKind::SampledImage,
            BindingKind::UniformBuffer,
            BindingKind::StorageImageWrite,
        ];
        assert_eq!(TailOutputKind::PreviewOnly.bindings(&base), base.to_vec());
        let direct = TailOutputKind::PreviewAndEncoderImage.bindings(&base);
        assert_eq!(direct.len(), base.len() + 2);
        assert_eq!(&direct[..base.len()], &base);
        assert_eq!(&direct[base.len()..], &[BindingKind::StorageImageWrite; 2]);
    }

    #[test]
    fn the_two_variants_use_different_shader_binaries() {
        let plain = TailOutputKind::PreviewOnly.spirv();
        let direct = TailOutputKind::PreviewAndEncoderImage.spirv();
        for (plain, direct) in [
            (plain.ha_dual_lut, direct.ha_dual_lut),
            (plain.warp_dual_lut, direct.warp_dual_lut),
            (plain.ha_acescct, direct.ha_acescct),
            (plain.warp_acescct, direct.warp_acescct),
            (plain.ha_exact, direct.ha_exact),
            (plain.warp_exact, direct.warp_exact),
        ] {
            assert_ne!(plain, direct);
        }
    }
}
