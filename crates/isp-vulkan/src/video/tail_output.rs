//! Варианты выхода видео-хвоста: только превью-картинка цепочки или превью плюс прямая запись в картинку кодера.
//!
//! Обычный вариант пишет только в [`super::VideoOutputImage`] (`rgb10_a2`) и работает на любом устройстве. Прямой вариант
//! тот же шейдер с ещё одной привязкой в конце списка — картинкой swapchain кодера без формата (нужна
//! `shaderStorageImageWriteWithoutFormat`, поэтому прямые пайплайны собираются только когда устройство её включило).

use gpu_vulkan::compute::{BindingKind, DescriptorResource};

use super::placement::EncoderBindings;
use crate::shaders::blobs;

/// Какой вариант шейдеров хвоста строит набор пайплайнов: обычный (всегда) или его «двойник со сводкой»
/// (flight-recorder 01a: та же картинка плюс последняя привязка — буфер сводки; строится только по запросу).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TailPassFlavor {
    /// Обычные шейдеры (прежние пайплайны, байт в байт).
    Plain,
    /// Шейдеры `*_summary.comp` (только цветовые хвосты `DualLut65` и `ACEScct`; точный хвост сводки не имеет).
    WithSummary,
}

/// Привязки сверх основных, которые кадр дописывает в набор дескрипторов: картинки кодера (прямой вариант) и буфер
/// сводки (двойник со сводкой). Порядок номеров: основные → картинки кодера (две) → сводка.
#[derive(Default)]
pub(super) struct TailExtraBindings {
    /// Картинки кодера прямого варианта (`None` — вариант без прямой записи).
    pub encoder: Option<EncoderBindings>,
    /// Буфер сводки (`None` — обычный вариант).
    pub summary: Option<DescriptorResource>,
}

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
    /// SPIR-V хвостов этого варианта выхода в выбранном исполнении.
    ///
    /// У [`TailPassFlavor::WithSummary`] точные хвосты (`*_exact`) — те же обычные: двойник со сводкой их не строит
    /// (цветовой режим `Exact` со сводкой отвергается при запросе), поля нужны лишь для общей формы [`TailSpirv`].
    pub(super) fn spirv(self, flavor: TailPassFlavor) -> TailSpirv {
        let plain = self.plain_spirv();
        match flavor {
            TailPassFlavor::Plain => plain,
            TailPassFlavor::WithSummary => {
                let (ha_dual_lut, warp_dual_lut, ha_acescct, warp_acescct) = match self {
                    Self::PreviewOnly => (
                        blobs::VIDEO_FUSED_HA_DUAL_LUT_RGB10A2_SUMMARY_COMP,
                        blobs::VIDEO_FUSED_WARP_DUAL_LUT_RGB10A2_SUMMARY_COMP,
                        blobs::VIDEO_FUSED_HA_ACESCCT_RGB10A2_SUMMARY_COMP,
                        blobs::VIDEO_FUSED_WARP_ACESCCT_RGB10A2_SUMMARY_COMP,
                    ),
                    Self::HalfPreviewAndEncoderImage => (
                        blobs::VIDEO_FUSED_HA_DUAL_LUT_RGB10A2_DIRECT_HALF_SUMMARY_COMP,
                        blobs::VIDEO_FUSED_WARP_DUAL_LUT_RGB10A2_DIRECT_HALF_SUMMARY_COMP,
                        blobs::VIDEO_FUSED_HA_ACESCCT_RGB10A2_DIRECT_HALF_SUMMARY_COMP,
                        blobs::VIDEO_FUSED_WARP_ACESCCT_RGB10A2_DIRECT_HALF_SUMMARY_COMP,
                    ),
                    Self::PreviewAndEncoderImage => (
                        blobs::VIDEO_FUSED_HA_DUAL_LUT_RGB10A2_DIRECT_SUMMARY_COMP,
                        blobs::VIDEO_FUSED_WARP_DUAL_LUT_RGB10A2_DIRECT_SUMMARY_COMP,
                        blobs::VIDEO_FUSED_HA_ACESCCT_RGB10A2_DIRECT_SUMMARY_COMP,
                        blobs::VIDEO_FUSED_WARP_ACESCCT_RGB10A2_DIRECT_SUMMARY_COMP,
                    ),
                };
                TailSpirv {
                    ha_dual_lut,
                    warp_dual_lut,
                    ha_acescct,
                    warp_acescct,
                    ..plain
                }
            }
        }
    }

    /// SPIR-V обычных хвостов этого варианта выхода.
    fn plain_spirv(self) -> TailSpirv {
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
    /// основная и дубль (дубль включается словом размещения кадра, см. `placement`), плюс, для двойника со сводкой,
    /// последняя привязка — буфер сводки (`SHADER_SUMMARY_BINDING` обёртки = число привязок до неё).
    pub(super) fn bindings(self, base: &[BindingKind], flavor: TailPassFlavor) -> Vec<BindingKind> {
        let mut bindings = base.to_vec();
        if self != Self::PreviewOnly {
            bindings.push(BindingKind::StorageImageWrite);
            bindings.push(BindingKind::StorageImageWrite);
        }
        if flavor == TailPassFlavor::WithSummary {
            bindings.push(BindingKind::ReadWriteStorageBuffer);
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
        assert_eq!(
            TailOutputKind::PreviewOnly.bindings(&base, TailPassFlavor::Plain),
            base.to_vec()
        );
        let direct = TailOutputKind::PreviewAndEncoderImage.bindings(&base, TailPassFlavor::Plain);
        assert_eq!(direct.len(), base.len() + 2);
        assert_eq!(&direct[..base.len()], &base);
        assert_eq!(&direct[base.len()..], &[BindingKind::StorageImageWrite; 2]);
    }

    #[test]
    fn the_two_variants_use_different_shader_binaries() {
        let plain = TailOutputKind::PreviewOnly.spirv(TailPassFlavor::Plain);
        let direct = TailOutputKind::PreviewAndEncoderImage.spirv(TailPassFlavor::Plain);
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

    #[test]
    fn the_summary_twin_appends_exactly_one_read_write_buffer_after_the_encoder_images() {
        let base = [
            BindingKind::SampledImage,
            BindingKind::UniformBuffer,
            BindingKind::StorageImageWrite,
        ];
        // Обычный вариант: сводка — сразу за основными (номер = число основных привязок, как в `*_summary.comp`).
        let preview = TailOutputKind::PreviewOnly.bindings(&base, TailPassFlavor::WithSummary);
        assert_eq!(preview.len(), base.len() + 1);
        assert_eq!(preview.last(), Some(&BindingKind::ReadWriteStorageBuffer));
        // Прямой вариант: сначала две картинки кодера, потом сводка (номер = основные + 2).
        let direct = TailOutputKind::PreviewAndEncoderImage.bindings(&base, TailPassFlavor::WithSummary);
        assert_eq!(direct.len(), base.len() + 3);
        assert_eq!(
            &direct[base.len()..],
            &[
                BindingKind::StorageImageWrite,
                BindingKind::StorageImageWrite,
                BindingKind::ReadWriteStorageBuffer
            ]
        );
    }

    #[test]
    fn summary_twins_use_their_own_binaries_and_keep_the_exact_tails_plain() {
        for kind in [
            TailOutputKind::PreviewOnly,
            TailOutputKind::PreviewAndEncoderImage,
            TailOutputKind::HalfPreviewAndEncoderImage,
        ] {
            let plain = kind.spirv(TailPassFlavor::Plain);
            let twin = kind.spirv(TailPassFlavor::WithSummary);
            for (plain, twin) in [
                (plain.ha_dual_lut, twin.ha_dual_lut),
                (plain.warp_dual_lut, twin.warp_dual_lut),
                (plain.ha_acescct, twin.ha_acescct),
                (plain.warp_acescct, twin.warp_acescct),
            ] {
                assert_ne!(plain, twin, "{kind:?}: двойник со сводкой обязан быть другим шейдером");
            }
            assert_eq!(plain.ha_exact, twin.ha_exact);
            assert_eq!(plain.warp_exact, twin.warp_exact);
        }
    }
}
