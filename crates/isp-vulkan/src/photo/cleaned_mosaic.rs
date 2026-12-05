//! Очищенная шумодавом мозаика снимка (`CleanedPhotoMosaic`, `RGBA16F`, шаг ячейки 2×2) и проход её распаковки.
//!
//! # Контракт данных
//! Картинка хранит линейные сбалансированные значения с уже применённым виньетированием и защитой насыщения
//! в единицах DN `0..1024` (формат выхода `FusedDenoiser::cell_output`, сессия 08b):
//! порядок компонент в текселе `RGBA16F` по ячейке 2×2 полезной области — `(0,0)=.x, (1,0)=.y, (0,1)=.z, (1,1)=.w`.

use std::sync::Arc;

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::compute::{BindingKind, BindingWrite, LocalSize};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::storage_image::{StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImageUsage};
use isp_model::cfa::BayerPattern;

use super::error::PhotoError;
use crate::quality::pass::{PassPushConstants, QualityPass};
use crate::shaders::blobs;

/// Единственный слот наборов дескрипторов проявителя.
const SLOT: usize = 0;

/// Привязки распаковки `photo_unpack_cleaned_cells.comp`: очищенные ячейки (чтение без сэмплера) и мозаика f32.
const UNPACK_BINDINGS: [BindingKind; 2] = [BindingKind::SampledImage, BindingKind::ReadWriteStorageBuffer];

/// Снимок очищенной мозаики `RGBA16F` на GPU (половина полезной области по каждой оси).
///
/// Владелец — вызывающий (`StillDenoiseGpu`); проявка читает картинку как sampled image и держит
/// `Arc<StorageImage>`, пока GPU дописывает полосы.
#[derive(Debug, Clone)]
pub struct CleanedPhotoMosaic {
    image: Arc<StorageImage>,
    valid_size: PixelSize,
    cfa: BayerPattern,
}

impl CleanedPhotoMosaic {
    /// Выделяет `RGBA16F`-картинку под полезную область `valid_size` (чётная по обеим осям, ≥ 2×2).
    pub fn new(context: &GpuContext, valid_size: PixelSize, cfa: BayerPattern) -> Result<Self, PhotoError> {
        if valid_size.width < 2
            || valid_size.height < 2
            || !valid_size.width.is_multiple_of(2)
            || !valid_size.height.is_multiple_of(2)
        {
            return Err(PhotoError::InvalidInput {
                what: format!(
                    "CleanedPhotoMosaic {}x{}: нужен чётный размер не меньше 2×2",
                    valid_size.width, valid_size.height
                ),
            });
        }
        let image = StorageImage::new(
            context,
            &StorageImageDesc {
                extent: vk::Extent2D {
                    width: valid_size.width / 2,
                    height: valid_size.height / 2,
                },
                format_policy: StorageFormatPolicy::HalfFloatOnly,
                usage: StorageImageUsage::ComputeWriteSampledReadTransferDst,
            },
        )?;
        Ok(Self {
            image: Arc::new(image),
            valid_size,
            cfa,
        })
    }

    /// Картинка `RGBA16F` (приёмник копии `cell_output`, источник для проявления).
    pub fn image(&self) -> &Arc<StorageImage> {
        &self.image
    }

    /// Размер полезной области в отсчётах мозаики (равен `2 × image.extent()`).
    pub fn valid_size(&self) -> PixelSize {
        self.valid_size
    }

    /// Раскладка CFA полезной области.
    pub fn cfa(&self) -> BayerPattern {
        self.cfa
    }

    /// Размер картинки на GPU, байт.
    pub fn size_bytes(&self) -> u64 {
        self.image.size_bytes()
    }
}

/// Проход распаковки `CleanedPhotoMosaic` в плоскость мозаики f32 полосы проявления.
pub(crate) struct PhotoUnpackCleanedCells {
    pass: QualityPass,
}

impl PhotoUnpackCleanedCells {
    pub(crate) fn new(context: &GpuContext, local: LocalSize) -> Result<Self, PhotoError> {
        let pass = QualityPass::new(
            context,
            "isp-photo-unpack-cleaned",
            blobs::PHOTO_UNPACK_CLEANED_CELLS_COMP,
            &UNPACK_BINDINGS,
            local,
            1,
        )?;
        Ok(Self { pass })
    }

    pub(crate) fn bind(&mut self, cells: &StorageImage, mosaic_plane: &DeviceBuffer) -> Result<(), PhotoError> {
        self.pass.bind(
            SLOT,
            &[
                BindingWrite {
                    binding: 0,
                    resource: cells.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: mosaic_plane.read_write_binding(),
                },
            ],
        )?;
        Ok(())
    }

    pub(crate) fn check(&self, push: &PassPushConstants) -> Result<(), PhotoError> {
        self.pass.check(SLOT, push)?;
        Ok(())
    }

    pub(crate) fn record(&self, command_buffer: vk::CommandBuffer, push: &PassPushConstants) -> Result<(), PhotoError> {
        self.pass.record(command_buffer, SLOT, push)?;
        Ok(())
    }

    pub(crate) fn release_slot_after_fence(&self) -> Result<(), PhotoError> {
        self.pass.release_slot_after_fence(SLOT)?;
        Ok(())
    }
}
