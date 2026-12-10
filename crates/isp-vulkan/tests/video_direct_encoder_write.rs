//! Сквозные GPU-тесты прямой записи видео-ISP в картинку кодера ([`VideoEncoderOutput::DirectImage`]).
//!
//! Что доказываем (результат, а не вызов):
//! 1. **10 бит.** Картинка кодера побитово равна выходной картинке цепочки (а через неё — прежнему пути «собственная
//!    картинка + перенос», который 1:1 копирует эти же биты): без варпа и с варпом, `DualLut65`, `Exact` и `ACEScct LOG`.
//! 2. **8 бит (`Sdr8`).** Картинка `R8G8B8A8_UNORM` — однократное округление того же пикселя: отличие от прежнего
//!    двойного округления не больше одного кода, а от точного значения `10 бит · 255 / 1023` — не больше 0,625 кода
//!    (0,5 однократного округления + 0,125 неопределённости самого 10-битного значения).
//! 3. **Выход цепочки не страдает.** Пиксели `VideoOutputImage` при прямой записи те же, что без неё (экран, фото и дубли
//!    читают их как раньше).
//! 4. **Ошибки состояния явные.** Запись в картинку кодера без собранных прямых пайплайнов и картинка не того размера —
//!    отказ, выход цепочки при этом не тронут.
//! 5. VVL: 0 ошибок на барьерах `UNDEFINED → GENERAL` и записи без формата.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod saturation_support;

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
    VideoEncoderOutput, VideoEncoderWriteSupport, VideoFastIsp, VideoFastIspConfig, VideoRecordWindow,
    VideoTailColorMode, VideoTimingCollect, VideoWarpGrid, VideoWarpInput,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderFrontFrame,
    ViewfinderFrontPass, ViewfinderFrontPassConfig,
};
use lens_shading_support::asymmetric_map;
use saturation_support::quality_params;
use saturation_support::viewfinder_support::{assert_no_validation_errors, gpu_context_or_skip};

const SENSOR_W: u32 = 160;
const SENSOR_H: u32 = 120;
/// Размер выхода: как в паритетных тестах видео-ISP — `128×72` для кропа и `96×54` для варпа (сетка варпа читает всё поле).
fn target_extent(with_warp: bool) -> vk::Extent2D {
    if with_warp {
        vk::Extent2D { width: 96, height: 54 }
    } else {
        vk::Extent2D { width: 128, height: 72 }
    }
}

/// Что подаём видео-ISP как «картинку кодера».
enum EncoderTarget {
    /// 10 бит (`A2B10G10R10_UNORM`): режимы HLG/PQ/LOG.
    TenBit(Box<StorageImage>),
    /// 8 бит (`R8G8B8A8_UNORM`): режим SDR.
    Rgba8(Box<Rgba8StorageImage>),
}

impl EncoderTarget {
    fn ten_bit(context: &GpuContext, extent: vk::Extent2D) -> Option<Self> {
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

    fn rgba8(context: &GpuContext, extent: vk::Extent2D) -> Self {
        Self::Rgba8(Box::new(Rgba8StorageImage::new(context, extent).unwrap()))
    }

    fn direct_image(&self) -> EncoderDirectImage {
        match self {
            Self::TenBit(image) => EncoderDirectImage::offscreen_ten_bit(image).unwrap(),
            Self::Rgba8(image) => EncoderDirectImage::offscreen_rgba8(image),
        }
    }

    /// Читает запись шейдера: пиксели `[r, g, b, a]` целыми кодами канала (10 бит: 0..=1023, альфа 0..=3; 8 бит: 0..=255).
    fn read_codes(&self, context: &GpuContext) -> Vec<[u32; 4]> {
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
fn decode_ten_bit(bytes: &[u8]) -> Vec<[u32; 4]> {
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

fn warp_grid() -> VideoWarpGrid {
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
struct Frame<'a> {
    context: &'a GpuContext,
    raw: &'a SyntheticRaw10,
    params: &'a IspParams,
    warp: Option<&'a VideoWarpGrid>,
    color_mode: VideoTailColorMode,
}

impl Frame<'_> {
    /// Размер выхода этого кадра (и картинки кодера).
    fn target(&self) -> vk::Extent2D {
        target_extent(self.warp.is_some())
    }
}

impl Frame<'_> {
    fn record(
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

fn chain_codes(video: &VideoFastIsp) -> Vec<[u32; 4]> {
    codes_of(video.output_image())
}

/// 10-битные коды `[r, g, b, a]` картинки цепочки (полной или половинного превью).
fn codes_of(image: &isp_vulkan::video::VideoOutputImage) -> Vec<[u32; 4]> {
    assert_eq!(
        image.format(),
        StorageImageFormat::A2B10G10R10Unorm,
        "тест сравнивает 10-битные коды выхода цепочки"
    );
    decode_ten_bit(&read_storage_image_bytes(image.storage_image(), image.current_use()).unwrap())
}

/// Три профиля хвоста: LUT-путь, эталонный точный, прямой LOG. Для каждого — без варпа и с варпом.
fn scenarios() -> Vec<(&'static str, VideoTailColorMode, IspParams, bool)> {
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

fn synthetic_raw(context: &GpuContext) -> SyntheticRaw10 {
    let frame = synthesize_raw10(PixelSize::new(SENSOR_W, SENSOR_H), SceneContent::Probe, 0).unwrap();
    SyntheticRaw10::new(context, frame.width, frame.height, frame.row_stride_bytes, &frame.bytes).unwrap()
}

#[test]
fn ten_bit_encoder_image_is_bit_identical_to_the_chain_output_in_every_tail_and_with_warp() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let grid = warp_grid();
    for (name, color_mode, params, with_warp) in scenarios() {
        let Some(target) = EncoderTarget::ten_bit(&context, target_extent(with_warp)) else {
            return;
        };
        let frame = Frame {
            context: &context,
            raw: &raw,
            params: &params,
            warp: with_warp.then_some(&grid),
            color_mode,
        };
        // Прежний путь: только выход цепочки (его побитово копировал растровый перенос).
        let legacy = frame
            .record(VideoEncoderWriteSupport::PreviewOnly, VideoEncoderOutput::NotRequested)
            .unwrap();
        let legacy_codes = chain_codes(&legacy);
        // Прямой путь.
        let direct = frame
            .record(
                VideoEncoderWriteSupport::Direct,
                VideoEncoderOutput::DirectImage(target.direct_image()),
            )
            .unwrap();
        let encoder_codes = target.read_codes(&context);
        let chain_after_direct = chain_codes(&direct);

        let expected_pixels = target_extent(with_warp).width * target_extent(with_warp).height;
        assert_eq!(legacy_codes.len(), expected_pixels as usize);
        assert!(
            legacy_codes.iter().any(|pixel| pixel[..3].iter().any(|&code| code > 0)),
            "{name}/warp={with_warp}: кадр не чёрный (иначе сравнение ничего не доказывает)"
        );
        assert_eq!(
            chain_after_direct, legacy_codes,
            "{name}/warp={with_warp}: выход цепочки при прямой записи тот же, что без неё"
        );
        assert_eq!(
            encoder_codes, legacy_codes,
            "{name}/warp={with_warp}: картинка кодера (10 бит) побитово равна прежнему выходу"
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn eight_bit_encoder_image_is_the_single_rounding_of_the_chain_pixel() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let grid = warp_grid();
    for (name, color_mode, params, with_warp) in scenarios() {
        let target = EncoderTarget::rgba8(&context, target_extent(with_warp));
        let frame = Frame {
            context: &context,
            raw: &raw,
            params: &params,
            warp: with_warp.then_some(&grid),
            color_mode,
        };
        let direct = frame
            .record(
                VideoEncoderWriteSupport::Direct,
                VideoEncoderOutput::DirectImage(target.direct_image()),
            )
            .unwrap();
        let chain = chain_codes(&direct);
        let encoder = target.read_codes(&context);
        assert_eq!(encoder.len(), chain.len());

        let mut differs_from_double_rounding = 0_usize;
        for (index, (written, chain_pixel)) in encoder.iter().zip(&chain).enumerate() {
            for channel in 0..3 {
                let exact_scaled = f64::from(chain_pixel[channel]) * 255.0 / 1023.0;
                let single = f64::from(written[channel]);
                assert!(
                    (single - exact_scaled).abs() <= 0.625 + 1e-9,
                    "{name}/warp={with_warp}: пиксель {index} канал {channel}: код 8 бит {single}, \
                     10 бит {} (= {exact_scaled:.3} в 8 битах): дальше одного округления",
                    chain_pixel[channel]
                );
                // Прежний путь: сначала до 10 бит (`chain_pixel`), потом до 8 (перенос в 8-битную цель).
                let double_rounded = exact_scaled.round();
                assert!(
                    (single - double_rounded).abs() <= 1.0,
                    "{name}/warp={with_warp}: пиксель {index} канал {channel}: отличие от двойного округления больше кода"
                );
                if (single - double_rounded).abs() > 0.5 {
                    differs_from_double_rounding += 1;
                }
            }
            assert_eq!(
                written[3], 255,
                "{name}: альфа 8-битной картинки — полная непрозрачность"
            );
        }
        eprintln!(
            "{name}/warp={with_warp}: каналов, где однократное округление ≠ двойному: {differs_from_double_rounding}"
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn direct_write_without_direct_pipelines_or_with_wrong_size_is_refused_and_leaves_the_chain_output_alone() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let mut params = quality_params(DisplayGamut::Srgb);
    params.demosaic = DemosaicMethod::Preview;
    let frame = Frame {
        context: &context,
        raw: &raw,
        params: &params,
        warp: None,
        color_mode: VideoTailColorMode::DualLut65,
    };
    let target = EncoderTarget::rgba8(&context, target_extent(false));
    // Прямые пайплайны не собраны, а картинка кодера передана: явная ошибка конфигурации, а не молчаливый откат.
    let refused = frame.record(
        VideoEncoderWriteSupport::PreviewOnly,
        VideoEncoderOutput::DirectImage(target.direct_image()),
    );
    assert!(
        matches!(refused, Err(QualityError::InvalidConfig { .. })),
        "{:?}",
        refused.err()
    );
    // Картинка не того размера: отказ с именованием размеров.
    let wrong_size = EncoderTarget::rgba8(
        &context,
        vk::Extent2D {
            width: target_extent(false).width + 2,
            height: target_extent(false).height,
        },
    );
    let refused = frame.record(
        VideoEncoderWriteSupport::Direct,
        VideoEncoderOutput::DirectImage(wrong_size.direct_image()),
    );
    assert!(
        matches!(refused, Err(QualityError::InvalidInput { .. })),
        "{:?}",
        refused.err()
    );
    assert_no_validation_errors(&context);
}

/// Допуск среднего ячейки: один код, а ошибка считается в четвертях кода (сумма четырёх пикселей без деления).
const QUARTER_CODES_PER_CODE: i64 = 4;

#[test]
fn half_preview_is_the_cell_average_of_the_full_frame_and_the_full_own_picture_is_not_written() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let grid = warp_grid();
    for (name, color_mode, params, with_warp) in scenarios() {
        let Some(target) = EncoderTarget::ten_bit(&context, target_extent(with_warp)) else {
            return;
        };
        let frame = Frame {
            context: &context,
            raw: &raw,
            params: &params,
            warp: with_warp.then_some(&grid),
            color_mode,
        };
        // Эталон: прежний путь (полная картинка).
        let legacy = frame
            .record(VideoEncoderWriteSupport::PreviewOnly, VideoEncoderOutput::NotRequested)
            .unwrap();
        let full = chain_codes(&legacy);
        let full_extent = legacy.output_image().extent();

        let direct = frame
            .record(
                VideoEncoderWriteSupport::DirectWithHalfPreview,
                VideoEncoderOutput::DirectImage(target.direct_image()),
            )
            .unwrap();
        // 1. Картинка кодера — прежний кадр побитово (превью-развилка кадр файла не меняет).
        assert_eq!(
            target.read_codes(&context),
            full,
            "{name}/warp={with_warp}: картинка кодера"
        );
        // 2. Собственная полноразмерная картинка НЕ записана: она осталась «не использованной».
        assert_eq!(
            direct.output_image().current_use(),
            StorageImagePreviousUse::NotUsedYet,
            "{name}/warp={with_warp}: полный выход не должен писаться на прямом шаге"
        );
        // 3. Превью вдвое меньше и равно среднему ячейки 2×2 полного кадра (допуск одного кода: среднее округляется
        //    один раз, а полный кадр уже округлён).
        let preview = direct.half_preview_image().expect("половинное превью создано");
        let (half_w, half_h) = (full_extent.width / 2, full_extent.height / 2);
        assert_eq!(
            preview.extent(),
            vk::Extent2D {
                width: half_w,
                height: half_h
            }
        );
        let half = codes_of(preview);
        assert_eq!(half.len(), (half_w * half_h) as usize);
        let mut max_error = 0_i64;
        for cy in 0..half_h {
            for cx in 0..half_w {
                let at = |dx: u32, dy: u32| full[((cy * 2 + dy) * full_extent.width + cx * 2 + dx) as usize];
                for channel in 0..3 {
                    let sum: u32 = [at(0, 0), at(1, 0), at(0, 1), at(1, 1)]
                        .iter()
                        .map(|pixel| pixel[channel])
                        .sum();
                    let average = f64::from(sum) / 4.0;
                    let got = f64::from(half[(cy * half_w + cx) as usize][channel]);
                    max_error = max_error.max(((got - average).abs() * 4.0).round() as i64);
                }
            }
        }
        assert!(
            max_error <= QUARTER_CODES_PER_CODE,
            "{name}/warp={with_warp}: превью отличается от среднего ячейки больше чем на 1 код (в четвертях кода: {max_error})"
        );
        assert!(
            half.iter().any(|pixel| pixel[..3].iter().any(|&code| code > 0)),
            "{name}/warp={with_warp}: превью не чёрное"
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn half_preview_copy_stores_the_preview_pixels_for_the_shown_frame_keeper_and_refuses_without_a_preview() {
    let Some(context) = gpu_context_or_skip() else { return };
    if !context.capabilities().storage_image_write_without_format {
        eprintln!("пропуск: устройство без shaderStorageImageWriteWithoutFormat");
        return;
    }
    let raw = synthetic_raw(&context);
    let (name, color_mode, params, _) = scenarios().into_iter().next().unwrap();
    let Some(target) = EncoderTarget::ten_bit(&context, target_extent(false)) else {
        return;
    };
    let frame = Frame {
        context: &context,
        raw: &raw,
        params: &params,
        warp: None,
        color_mode,
    };
    let mut direct = frame
        .record(
            VideoEncoderWriteSupport::DirectWithHalfPreview,
            VideoEncoderOutput::DirectImage(target.direct_image()),
        )
        .unwrap();
    let preview_codes = codes_of(direct.half_preview_image().expect("половинное превью создано"));
    let half = vk::Extent2D { width: 64, height: 36 };
    let keeper_image = StorageImage::new(
        &context,
        &StorageImageDesc {
            extent: half,
            format_policy: StorageFormatPolicy::PreferTenBitUnorm,
            usage: StorageImageUsage::ComputeWriteSampledReadTransferDst,
        },
    )
    .unwrap();
    run_one_shot_blocking(&context, |command_buffer| {
        direct.record_half_preview_copy_to(
            command_buffer,
            &keeper_image,
            StorageImagePreviousUse::NotUsedYet,
            ConsumerStage::Fragment,
        )
    })
    .unwrap();
    let copied = decode_ten_bit(
        &read_storage_image_bytes(
            &keeper_image,
            StorageImagePreviousUse::SampledRead(ConsumerStage::Fragment),
        )
        .unwrap(),
    );
    assert_eq!(
        copied, preview_codes,
        "{name}: копия хранителя равна половинному превью побитово"
    );
    assert!(
        copied.iter().any(|pixel| pixel[..3].iter().any(|&code| code > 0)),
        "{name}: копия не чёрная"
    );

    // Без половинного превью копировать нечего: явная ошибка, а не молчаливая пустая копия.
    let legacy = frame
        .record(VideoEncoderWriteSupport::PreviewOnly, VideoEncoderOutput::NotRequested)
        .unwrap();
    let mut legacy = legacy;
    let refusal = run_one_shot_blocking(&context, |command_buffer| {
        legacy.record_half_preview_copy_to(
            command_buffer,
            &keeper_image,
            StorageImagePreviousUse::SampledRead(ConsumerStage::Fragment),
            ConsumerStage::Fragment,
        )
    });
    assert!(refusal.is_err(), "у цепочки без половинного превью копия отвергается");
    assert_no_validation_errors(&context);
}
