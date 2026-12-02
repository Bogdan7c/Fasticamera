//! GPU-ресурсы опорной памяти (`RGBA16F` + `R8_UINT` в полуразрешении `W/2 × H/2`):
//! две пары ping-pong памяти + пара `current_dn`/`current_flags` для упаковки текущего кадра.
//!
//! # Инвариант раскладок
//! Каждая картинка после записи немедленно переводится в `SHADER_READ_ONLY_OPTIMAL`
//! (`ConsumerStage::Compute`), поэтому `prev_use` всегда либо `NotUsedYet` (до первой записи),
//! либо `SampledRead(ConsumerStage::Compute)`. Внешние читатели (`count_view`, readback паритета)
//! получают готовую картинку в `SHADER_READ_ONLY_OPTIMAL` без смены состояния.

use ash::vk;
use denoise_model::anchored::AnchorStep;
use gpu_vulkan::byte_image::ByteStorageImage;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::storage_image::{
    StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};

/// Одна пара опорной памяти (`RGBA16F` DN + `R8_UINT` счёт/насыщение).
pub(crate) struct AnchoredHistoryPair {
    pub values_dn: StorageImage,
    pub counts: ByteStorageImage,
    pub prev_use: StorageImagePreviousUse,
}

/// Последняя записанная опорная память для чтения (карта накопления стенда и сверка паритета).
#[derive(Debug, Clone, Copy)]
pub struct AnchoredHistoryView<'a> {
    /// Значения памяти в DN (`RGBA16F`, `W/2 × H/2`), раскладка `SHADER_READ_ONLY_OPTIMAL`.
    pub values_dn: &'a StorageImage,
    /// Однобайтовая карта счёта (`R8_UINT`, `W/2 × H/2`), раскладка `SHADER_READ_ONLY_OPTIMAL`.
    pub counts: &'a ByteStorageImage,
    /// Размер полной плоскости мозаики.
    pub plane_extent: vk::Extent2D,
    /// Размер сетки ячеек (`W/2 × H/2`).
    pub cell_extent: vk::Extent2D,
    /// Текущая раскладка обеих картинок (для `read_storage_image_rgba` и `read_bytes_blocking`).
    pub current_use: StorageImagePreviousUse,
    /// Целочисленное смещение окна якоря в ячейках от стартового кадра.
    pub origin_cells: [i32; 2],
    /// Шаг якоря последнего кадра (`None` на кадре начала памяти).
    pub last_step: Option<AnchorStep>,
}

/// Все картинки опорной памяти.
pub(crate) struct AnchoredResources {
    pub plane_extent: vk::Extent2D,
    pub cell_extent: vk::Extent2D,
    pub pairs: [AnchoredHistoryPair; 2],
    pub current_dn: StorageImage,
    pub current_flags: ByteStorageImage,
    pub current_prev_use: StorageImagePreviousUse,
    /// Карта накопления в координатах ТЕКУЩЕГО кадра (`R8_UINT`, `W/2 × H/2`),
    /// записываемая проходом `output` для пространственного слоя (сессия 06).
    pub frame_counts: ByteStorageImage,
    pub frame_counts_prev_use: StorageImagePreviousUse,
}

impl AnchoredResources {
    pub(crate) fn new(context: &GpuContext, plane_extent: vk::Extent2D) -> Result<Self, GpuError> {
        let cell_extent = vk::Extent2D {
            width: plane_extent.width / 2,
            height: plane_extent.height / 2,
        };
        let rgba_desc = StorageImageDesc {
            extent: cell_extent,
            format_policy: StorageFormatPolicy::HalfFloatOnly,
            usage: StorageImageUsage::ComputeWriteSampledRead,
        };
        let make_pair = || -> Result<AnchoredHistoryPair, GpuError> {
            Ok(AnchoredHistoryPair {
                values_dn: StorageImage::new(context, &rgba_desc)?,
                counts: ByteStorageImage::new(context, cell_extent)?,
                prev_use: StorageImagePreviousUse::NotUsedYet,
            })
        };
        Ok(Self {
            plane_extent,
            cell_extent,
            pairs: [make_pair()?, make_pair()?],
            current_dn: StorageImage::new(context, &rgba_desc)?,
            current_flags: ByteStorageImage::new(context, cell_extent)?,
            current_prev_use: StorageImagePreviousUse::NotUsedYet,
            frame_counts: ByteStorageImage::new(context, cell_extent)?,
            frame_counts_prev_use: StorageImagePreviousUse::NotUsedYet,
        })
    }

    pub(crate) fn cells(&self) -> (u32, u32) {
        (self.cell_extent.width, self.cell_extent.height)
    }

    /// Суммарный логический объём всех картинок (2 пары памяти + пара упаковки текущего кадра + карта текущего кадра).
    pub(crate) fn image_bytes(&self) -> u64 {
        let pairs_bytes: u64 = self
            .pairs
            .iter()
            .map(|pair| pair.values_dn.size_bytes() + pair.counts.size_bytes())
            .sum();
        pairs_bytes + self.current_dn.size_bytes() + self.current_flags.size_bytes() + self.frame_counts.size_bytes()
    }
}
