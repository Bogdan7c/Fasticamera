//! GPU-ресурсы слитого шумодава (`FusedDenoiser`):
//! * две пары ping-pong опорной памяти (`RGBA16F` DN + `R8_UINT` счёт/насыщение);
//! * буфер упаковки текущего кадра (`current_dn` `RGBA16F` + `current_flags` `R8_UINT`, где биты 4..7 — обрезка);
//! * карта накопления в координатах текущего кадра (`frame_counts` `R8_UINT`);
//! * битовая маска статических дефектов;
//! * опциональный выход [`StorageImage`] (`RGBA16F`, `DN 0..1024`) для прямого пути RAW → `CellImageDn`.

use ash::vk;
use camera_contract::geometry::PixelSize;
use denoise_model::hot_pixels::StaticDefectMap;
use gpu_vulkan::byte_image::ByteStorageImage;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::storage_image::{
    StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};

use super::FusedCreateError;

pub(crate) const HOT_PATCH_HEADER_BYTES: u64 = 16;
const MAX_HOT_PATCHES: u64 = 65_536;
const HOT_PATCH_ENTRY_BYTES: u64 = 32;
const HOT_PATCH_BUFFER_BYTES: u64 = HOT_PATCH_HEADER_BYTES + MAX_HOT_PATCHES * HOT_PATCH_ENTRY_BYTES;

pub(crate) struct FusedHistoryPair {
    pub values_dn: StorageImage,
    pub counts: ByteStorageImage,
    pub values_prev_use: StorageImagePreviousUse,
    pub counts_prev_use: StorageImagePreviousUse,
}

pub(crate) struct FusedResources {
    pub plane_extent: vk::Extent2D,
    pub cell_extent: vk::Extent2D,
    pub pairs: [FusedHistoryPair; 2],
    pub current_dn: StorageImage,
    pub current_flags: ByteStorageImage,
    pub current_dn_prev_use: StorageImagePreviousUse,
    pub current_flags_prev_use: StorageImagePreviousUse,
    pub frame_counts: ByteStorageImage,
    pub frame_counts_prev_use: StorageImagePreviousUse,
    pub defect_mask_buffer: DeviceBuffer,
    pub hot_patch_buffer: DeviceBuffer,
    pub static_map_active: bool,
    pub cell_output: Option<StorageImage>,
    pub cell_output_prev_use: StorageImagePreviousUse,
}

impl FusedResources {
    pub(crate) fn new(
        context: &GpuContext,
        plane_extent: vk::Extent2D,
        static_defect_map: Option<&StaticDefectMap>,
        allocate_cell_output: bool,
    ) -> Result<Self, FusedCreateError> {
        let cell_extent = vk::Extent2D {
            width: plane_extent.width / 2,
            height: plane_extent.height / 2,
        };
        let rgba_desc = StorageImageDesc {
            extent: cell_extent,
            format_policy: StorageFormatPolicy::HalfFloatOnly,
            usage: StorageImageUsage::ComputeWriteSampledRead,
        };
        let make_pair = || -> Result<FusedHistoryPair, GpuError> {
            Ok(FusedHistoryPair {
                values_dn: StorageImage::new(context, &rgba_desc)?,
                counts: ByteStorageImage::new(context, cell_extent)?,
                values_prev_use: StorageImagePreviousUse::NotUsedYet,
                counts_prev_use: StorageImagePreviousUse::NotUsedYet,
            })
        };

        let (static_map_active, mask_bytes) = match static_defect_map {
            Some(map) if !map.is_empty() => {
                let words = map.pack_bitmask(PixelSize::new(plane_extent.width, plane_extent.height))?;
                let mut bytes = Vec::with_capacity(words.len() * 4);
                for word in words {
                    bytes.extend_from_slice(&word.to_le_bytes());
                }
                (true, bytes)
            }
            _ => (false, vec![0_u8; 4]),
        };
        let defect_mask_buffer = DeviceBuffer::new(context, mask_bytes.len() as u64)?;
        defect_mask_buffer.upload_blocking(&mask_bytes)?;

        let cell_output = if allocate_cell_output {
            Some(StorageImage::new(context, &rgba_desc)?)
        } else {
            None
        };
        let hot_patch_buffer = DeviceBuffer::new(context, HOT_PATCH_BUFFER_BYTES)?;

        Ok(Self {
            plane_extent,
            cell_extent,
            pairs: [make_pair()?, make_pair()?],
            current_dn: StorageImage::new(context, &rgba_desc)?,
            current_flags: ByteStorageImage::new(context, cell_extent)?,
            current_dn_prev_use: StorageImagePreviousUse::NotUsedYet,
            current_flags_prev_use: StorageImagePreviousUse::NotUsedYet,
            frame_counts: ByteStorageImage::new(context, cell_extent)?,
            frame_counts_prev_use: StorageImagePreviousUse::NotUsedYet,
            defect_mask_buffer,
            hot_patch_buffer,
            static_map_active,
            cell_output,
            cell_output_prev_use: StorageImagePreviousUse::NotUsedYet,
        })
    }

    pub(crate) fn cells(&self) -> (u32, u32) {
        (self.cell_extent.width, self.cell_extent.height)
    }

    pub(crate) fn image_bytes(&self) -> u64 {
        let pairs_bytes: u64 = self
            .pairs
            .iter()
            .map(|p| p.values_dn.size_bytes() + p.counts.size_bytes())
            .sum();
        let temp_bytes =
            self.current_dn.size_bytes() + self.current_flags.size_bytes() + self.frame_counts.size_bytes();
        let cell_out_bytes = self.cell_output.as_ref().map_or(0, StorageImage::size_bytes);
        pairs_bytes
            + temp_bytes
            + cell_out_bytes
            + self.defect_mask_buffer.size_bytes()
            + self.hot_patch_buffer.size_bytes()
    }
}
