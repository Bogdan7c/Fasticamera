//! Общие помощники сквозных тестов прямой записи видео-ISP в картинку кодера: один прогон видео-ISP на синтетическом
//! RAW с произвольной целью кодера и чтение картинок в целые коды каналов.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    dead_code,
    reason = "в тестах падение и есть способ сообщить о провале; каждый тест использует свою часть помощников"
)]

use crate::lens_shading_support::asymmetric_map;
use crate::saturation_support::quality_params;
use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_bytes, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw10;
use gpu_vulkan::rgba8_image::Rgba8StorageImage;
use gpu_vulkan::storage_image::{
    StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImageFormat, StorageImagePreviousUse, StorageImageUsage,
};
use gpu_vulkan::swapchain::DisplayColorSpace;
use gpu_vulkan::video_encoder_target::EncoderDirectImage;
use isp_model::demosaic::DemosaicMethod;
use isp_model::image::DisplayGamut;
use isp_model::lens_shading::LensShadingStep;
use isp_model::output::OutputProfile;
use isp_model::params::IspParams;
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::{QualityError, StreamGeneration};
use isp_vulkan::saturation::{SceneContent, synthesize_raw10};
use isp_vulkan::video::{
    TailSummary, VideoEncoderOutput, VideoEncoderWriteSupport, VideoFastIsp, VideoFastIspConfig, VideoRecordWindow,
    VideoTailColorMode, VideoTimingCollect, VideoWarpGrid, VideoWarpInput,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderFrontFrame,
    ViewfinderFrontPass, ViewfinderFrontPassConfig,
};

pub const SENSOR_W: u32 = 160;
pub const SENSOR_H: u32 = 120;
/// Размер выхода: как в паритетных тестах видео-ISP — `128×72` для кропа и `96×54` для варпа (сетка варпа читает всё поле).
pub fn target_extent(with_warp: bool) -> vk::Extent2D {
    if with_warp {
        vk::Extent2D { width: 96, height: 54 }
    } else {
        vk::Extent2D { width: 128, height: 72 }
    }
}

/// Что подаём видео-ISP как «картинку кодера».
pub enum EncoderTarget {
    /// 10 бит (`A2B10G10R10_UNORM`): режимы HLG/PQ/LOG.
    TenBit(Box<StorageImage>),
    /// 8 бит (`R8G8B8A8_UNORM`): режим SDR.
    Rgba8(Box<Rgba8StorageImage>),
}

impl EncoderTarget {
    pub fn ten_bit(context: &GpuContext, extent: vk::Extent2D) -> Option<Self> {
        let image = StorageImage::new(
            context,
            &StorageImageDesc {
                extent,
                format_policy: StorageFormatPolicy::PreferTenBitUnorm,
                usage: StorageImageUsage::ComputeWriteSampledRead,
            },
        )
        .unwrap();
        // На устройстве без 10-битного storage картинка выйдет fp16: прямой записи в 10 бит здесь не проверить.
        (image.format() == StorageImageFormat::A2B10G10R10Unorm).then(|| Self::TenBit(Box::new(image)))
    }

    pub fn rgba8(context: &GpuContext, extent: vk::Extent2D) -> Self {
        Self::Rgba8(Box::new(Rgba8StorageImage::new(context, extent).unwrap()))
    }

    pub fn direct_image(&self) -> EncoderDirectImage {
        match self {
            Self::TenBit(image) => EncoderDirectImage::offscreen_ten_bit(image).unwrap(),
            Self::Rgba8(image) => EncoderDirectImage::offscreen_rgba8(image),
        }
    }

    /// Читает запись шейдера: пиксели `[r, g, b, a]` целыми кодами канала (10 бит: 0..=1023, альфа 0..=3; 8 бит: 0..=255).
    pub fn read_codes(&self, context: &GpuContext) -> Vec<[u32; 4]> {
        match self {
            Self::TenBit(image) => {
                decode_ten_bit(&read_storage_image_bytes(image, StorageImagePreviousUse::ComputeWrite).unwrap())
            }
            Self::Rgba8(image) => {
                run_one_shot_blocking(context, |cb| {
                    image.record_compute_write_to_transfer_read(cb);
                    Ok(())
                })
                .unwrap();
                image
                    .read_back_blocking()
                    .unwrap()
                    .chunks_exact(4)
                    .map(|texel| {
                        [
                            u32::from(texel[0]),
                            u32::from(texel[1]),
                            u32::from(texel[2]),
                            u32::from(texel[3]),
                        ]
                    })
                    .collect()
            }
        }
    }
}

/// `A2B10G10R10` (младшие биты — красный) в коды `[r, g, b, a]`.
pub fn decode_ten_bit(bytes: &[u8]) -> Vec<[u32; 4]> {
    bytes
        .chunks_exact(4)
        .map(|word| {
            let packed = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            [
                packed & 0x3FF,
                (packed >> 10) & 0x3FF,
                (packed >> 20) & 0x3FF,
                packed >> 30,
            ]
        })
        .collect()
}

pub fn warp_grid() -> VideoWarpGrid {
    let (cols, rows) = (9_u32, 9_u32);
    let mut nodes = Vec::new();
    for iy in 0..rows {
        for ix in 0..cols {
            // Небольшой поворот и сдвиг: каждая выборка уходит от центра ячейки, но остаётся внутри кадра.
            let u = ix as f32 / (cols - 1) as f32;
            let v = iy as f32 / (rows - 1) as f32;
            nodes.push([
                (0.5 + (u - 0.5) * 0.7 + (v - 0.5) * 0.05 + 0.01).clamp(0.02, 0.98),
                (0.5 + (v - 0.5) * 0.7 - (u - 0.5) * 0.05).clamp(0.02, 0.98),
            ]);
        }
    }
    VideoWarpGrid::new(cols, rows, nodes).unwrap()
}

/// Один прогон видео-ISP: чистый вход, один кадр, при желании с записью в картинку кодера. Возвращает
/// видео-ISP (по нему читается выход цепочки) или ошибку записи.
pub struct Frame<'a> {
    pub context: &'a GpuContext,
    pub raw: &'a SyntheticRaw10,
    pub params: &'a IspParams,
    pub warp: Option<&'a VideoWarpGrid>,
    pub color_mode: VideoTailColorMode,
}

impl Frame<'_> {
    /// Размер выхода этого кадра (и картинки кодера).
    pub fn target(&self) -> vk::Extent2D {
        target_extent(self.warp.is_some())
    }
}

impl Frame<'_> {
    pub fn record(
        &self,
        encoder_write: VideoEncoderWriteSupport,
        output: VideoEncoderOutput,
    ) -> Result<VideoFastIsp, QualityError> {
        let context = self.context;
        let target = self.target();
        let valid_area = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(SENSOR_W, SENSOR_H),
        };
        // Те же планы, что в паритетных тестах видео-ISP: без варпа — центральный кроп 16:9, с варпом — весь сенсор.
        let (crop, policy) = if self.warp.is_some() {
            (
                ViewfinderCrop::FULL_SENSOR,
                PreviewResolutionPolicy::VideoWarp {
                    target_extent: target,
                    stab_margin_cells: vk::Extent2D { width: 32, height: 32 },
                },
            )
        } else {
            (
                ViewfinderCrop {
                    aspect: CropAspect::SIXTEEN_BY_NINE,
                    ..ViewfinderCrop::FULL_SENSOR
                },
                PreviewResolutionPolicy::VideoCrop {
                    target_extent: target,
                    stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
                },
            )
        };
        let plan = PreviewGridPlan::resolve(valid_area, &crop, SensorOrientation::Degrees90, policy).unwrap();
        let mut front = ViewfinderFrontPass::new(
            context,
            &ViewfinderFrontPassConfig {
                frame_slots: 1,
                output_storage: FrontPassOutputStorage::CellImageDn,
                ..ViewfinderFrontPassConfig::default()
            },
        )
        .unwrap();
        let mut video = VideoFastIsp::new(
            context,
            &VideoFastIspConfig {
                color_mode: self.color_mode,
                ..VideoFastIspConfig::product(1, target).with_encoder_write(encoder_write)
            },
        )
        .unwrap();
        let source = self.raw.source();
        let front_frame = ViewfinderFrontFrame {
            source: &source,
            params: self.params,
            geometry: plan.isp_geometry,
            awb_mode: FrontPassAwbMode::Skip,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: 0,
        };
        let cell_crop_offset = if self.warp.is_some() {
            vk::Offset2D { x: 0, y: 0 }
        } else {
            vk::Offset2D {
                x: ((plan.output_cells.width - target.width / 2) / 2) as i32,
                y: ((plan.output_cells.height - target.height / 2) / 2) as i32,
            }
        };
        let window = VideoRecordWindow {
            valid_area_size: plan.isp_geometry.valid_area.size,
            output_origin_in_valid: if self.warp.is_some() {
                vk::Offset2D { x: 0, y: 0 }
            } else {
                vk::Offset2D {
                    x: plan.cell_image_origin_in_valid.x + cell_crop_offset.x * 2,
                    y: plan.cell_image_origin_in_valid.y + cell_crop_offset.y * 2,
                }
            },
            cell_crop_offset,
        };
        let warp = self.warp.map_or(VideoWarpInput::None, VideoWarpInput::Grid);
        let mut failure = None;
        run_one_shot_blocking(context, |cb| {
            source.record_acquire_for(context, cb, ConsumerStage::Compute);
            front.record_preview_grid(cb, &front_frame, &plan).unwrap();
            let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
                panic!("передний проход должен отдать CleanedMosaic::Ready");
            };
            let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage else {
                panic!("передний проход должен писать CellImageDn");
            };
            if let Err(error) = video.record_from_cleaned_mosaic_to_outputs(
                cb,
                0,
                cell_img,
                self.params,
                DisplayColorSpace::Srgb,
                window,
                warp,
                output,
                TailSummary::Off,
            ) {
                failure = Some(error);
            }
            source.record_release_for(context, cb, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        let _ = front.collect(0).unwrap();
        if let Some(error) = failure {
            return Err(error);
        }
        assert!(matches!(video.collect_slot(0).unwrap(), VideoTimingCollect::Ready(_)));
        Ok(video)
    }
}

pub fn chain_codes(video: &VideoFastIsp) -> Vec<[u32; 4]> {
    codes_of(video.output_image())
}

/// 10-битные коды `[r, g, b, a]` картинки цепочки (полной или половинного превью).
pub fn codes_of(image: &isp_vulkan::video::VideoOutputImage) -> Vec<[u32; 4]> {
    assert_eq!(
        image.format(),
        StorageImageFormat::A2B10G10R10Unorm,
        "тест сравнивает 10-битные коды выхода цепочки"
    );
    decode_ten_bit(&read_storage_image_bytes(image.storage_image(), image.current_use()).unwrap())
}

/// Три профиля хвоста: LUT-путь, эталонный точный, прямой LOG. Для каждого — без варпа и с варпом.
pub fn scenarios() -> Vec<(&'static str, VideoTailColorMode, IspParams, bool)> {
    let mut cases = Vec::new();
    for with_warp in [false, true] {
        let mut lut = quality_params(DisplayGamut::Srgb);
        lut.demosaic = DemosaicMethod::Preview;
        lut.lens_shading = LensShadingStep::Apply(asymmetric_map(12, 9));
        cases.push(("DualLut65", VideoTailColorMode::DualLut65, lut.clone(), with_warp));
        cases.push(("Exact", VideoTailColorMode::Exact, lut, with_warp));
        let mut log = quality_params(DisplayGamut::Srgb);
        log.demosaic = DemosaicMethod::Preview;
        log.output_profile = OutputProfile::log_acescct_ap1();
        cases.push(("ACEScct", VideoTailColorMode::DualLut65, log, with_warp));
    }
    cases
}

pub fn synthetic_raw(context: &GpuContext) -> SyntheticRaw10 {
    let frame = synthesize_raw10(PixelSize::new(SENSOR_W, SENSOR_H), SceneContent::Probe, 0).unwrap();
    SyntheticRaw10::new(context, frame.width, frame.height, frame.row_stride_bytes, &frame.bytes).unwrap()
}
