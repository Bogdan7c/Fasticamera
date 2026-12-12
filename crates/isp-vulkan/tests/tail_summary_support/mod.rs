//! Стенд тестов сводки видео-хвоста: один постоянный `VideoFastIsp` + передний проход, один и тот же синтетический
//! RAW; каждый прогон пишет кадр с выбранной [`TailSummary`] и возвращает выход цепочки и собранную сводку.
//!
//! Один и тот же вход гоняется несколькими способами (обычные пайплайны, двойник со сводкой, сетки 4×4 и 16×16,
//! заголовок «выключено»), и выходы сравниваются побайтно.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    dead_code,
    reason = "в тестах падение и есть способ сообщить о провале; каждый тест использует свою часть помощников"
)]

use crate::video_direct_support::{EncoderTarget, SENSOR_H, SENSOR_W, decode_ten_bit, target_extent};
use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_bytes, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw10;
use gpu_vulkan::shader_summary::{SummaryReadout, SummaryZoneMap};
use gpu_vulkan::storage_image::StorageImageFormat;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::params::IspParams;
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::{QualityError, StreamGeneration};
use isp_vulkan::video::{
    DirectEncoderWrite, FullPictureRequest, TailSummary, TailSummaryCollect, VideoEncoderOutput,
    VideoEncoderWriteSupport, VideoFastIsp, VideoFastIspConfig, VideoRecordWindow, VideoTailColorMode,
    VideoTimingCollect, VideoWarpGrid, VideoWarpInput,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderFrontFrame,
    ViewfinderFrontPass, ViewfinderFrontPassConfig,
};

/// Что вернул один прогон стенда.
pub struct RigRun {
    /// Сырые байты выходной картинки цепочки (для побитового сравнения).
    pub bytes: Vec<u8>,
    /// Коды `[r, g, b, a]` выхода цепочки (10 бит).
    pub codes: Vec<[u32; 4]>,
    /// Итог сбора сводки; `None` — сбор не запрашивался (запрос `Off`).
    pub summary: Option<TailSummaryCollect>,
    /// Коды картинки кодера, если стенд пишет прямым шагом (`None` — прямой записи нет).
    pub encoder_codes: Option<Vec<[u32; 4]>>,
}

/// Стенд.
pub struct TailRig {
    context: GpuContext,
    raw: SyntheticRaw10,
    params: IspParams,
    warp: Option<VideoWarpGrid>,
    plan: PreviewGridPlan,
    front: ViewfinderFrontPass,
    pub video: VideoFastIsp,
    window: VideoRecordWindow,
    pub readout: SummaryReadout,
    /// Картинка кодера прямого шага (`None` — обычные пайплайны).
    direct_target: Option<EncoderTarget>,
    /// Нужна ли прямому шагу собственная полноразмерная картинка (набор пайплайнов «полная картинка + кодер»).
    full_picture: FullPictureRequest,
}

impl TailRig {
    pub fn new(
        context: &GpuContext,
        raw: SyntheticRaw10,
        params: IspParams,
        warp: Option<VideoWarpGrid>,
        color_mode: VideoTailColorMode,
    ) -> Self {
        Self::with_encoder(
            context,
            raw,
            params,
            warp,
            color_mode,
            VideoEncoderWriteSupport::PreviewOnly,
        )
    }

    /// Стенд с прямой записью в картинку кодера (10 бит). `None` — устройство без 10-битного storage или без записи без
    /// формата: прямой шаг на нём не проверить.
    pub fn with_direct_encoder(
        context: &GpuContext,
        raw: SyntheticRaw10,
        params: IspParams,
        warp: Option<VideoWarpGrid>,
        color_mode: VideoTailColorMode,
        encoder_write: VideoEncoderWriteSupport,
    ) -> Option<Self> {
        if !context.capabilities().storage_image_write_without_format {
            return None;
        }
        let target = EncoderTarget::ten_bit(context, target_extent(warp.is_some()))?;
        let mut rig = Self::with_encoder(context, raw, params, warp, color_mode, encoder_write);
        rig.direct_target = Some(target);
        Some(rig)
    }

    fn with_encoder(
        context: &GpuContext,
        raw: SyntheticRaw10,
        params: IspParams,
        warp: Option<VideoWarpGrid>,
        color_mode: VideoTailColorMode,
        encoder_write: VideoEncoderWriteSupport,
    ) -> Self {
        let target = target_extent(warp.is_some());
        let valid_area = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(SENSOR_W, SENSOR_H),
        };
        // Те же планы, что в паритетных тестах видео-ISP: без варпа — центральный кроп 16:9, с варпом — весь сенсор.
        let (crop, policy) = if warp.is_some() {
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
        let front = ViewfinderFrontPass::new(
            context,
            &ViewfinderFrontPassConfig {
                frame_slots: 1,
                output_storage: FrontPassOutputStorage::CellImageDn,
                ..ViewfinderFrontPassConfig::default()
            },
        )
        .unwrap();
        let video = VideoFastIsp::new(
            context,
            &VideoFastIspConfig {
                color_mode,
                ..VideoFastIspConfig::product(1, target).with_encoder_write(encoder_write)
            },
        )
        .unwrap();
        let cell_crop_offset = if warp.is_some() {
            vk::Offset2D { x: 0, y: 0 }
        } else {
            vk::Offset2D {
                x: ((plan.output_cells.width - target.width / 2) / 2) as i32,
                y: ((plan.output_cells.height - target.height / 2) / 2) as i32,
            }
        };
        let window = VideoRecordWindow {
            valid_area_size: plan.isp_geometry.valid_area.size,
            output_origin_in_valid: if warp.is_some() {
                vk::Offset2D { x: 0, y: 0 }
            } else {
                vk::Offset2D {
                    x: plan.cell_image_origin_in_valid.x + cell_crop_offset.x * 2,
                    y: plan.cell_image_origin_in_valid.y + cell_crop_offset.y * 2,
                }
            },
            cell_crop_offset,
        };
        Self {
            context: context.clone(),
            raw,
            params,
            warp,
            plan,
            front,
            video,
            window,
            readout: SummaryReadout::new(),
            direct_target: None,
            full_picture: FullPictureRequest::NotRequested,
        }
    }

    /// Прямой шаг заказывает собственную полноразмерную картинку цепочки (фото во время записи): при половинном превью
    /// это отдельный набор пайплайнов, а выход цепочки читается как полная картинка.
    pub fn request_full_picture(&mut self) {
        self.full_picture = FullPictureRequest::Requested;
    }

    pub fn target(&self) -> vk::Extent2D {
        target_extent(self.warp.is_some())
    }

    /// Один кадр: передний проход → видео-ISP с запросом `request` и fence; сводку НЕ собирает (так проверяется судьба
    /// несобранной сводки). Ошибка записи возвращается как есть.
    pub fn record_frame(&mut self, request: TailSummary) -> Result<(), QualityError> {
        let context = self.context.clone();
        let source = self.raw.source();
        let front_frame = ViewfinderFrontFrame {
            source: &source,
            params: &self.params,
            geometry: self.plan.isp_geometry,
            awb_mode: FrontPassAwbMode::Skip,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: 0,
        };
        let warp = self.warp.as_ref().map_or(VideoWarpInput::None, VideoWarpInput::Grid);
        let encoder_output = match &self.direct_target {
            Some(target) => VideoEncoderOutput::DirectImage(DirectEncoderWrite {
                full_picture: self.full_picture,
                ..target.direct_image().into()
            }),
            None => VideoEncoderOutput::NotRequested,
        };
        let mut failure = None;
        let window = self.window;
        let params = &self.params;
        let plan = &self.plan;
        let front = &mut self.front;
        let video = &mut self.video;
        run_one_shot_blocking(&context, |cb| {
            source.record_acquire_for(&context, cb, ConsumerStage::Compute);
            front.record_preview_grid(cb, &front_frame, plan).unwrap();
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
                params,
                DisplayColorSpace::Srgb,
                window,
                warp,
                encoder_output,
                request,
            ) {
                failure = Some(error);
            }
            source.record_release_for(&context, cb, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        let _ = self.front.collect(0).unwrap();
        if let Some(error) = failure {
            return Err(error);
        }
        assert!(matches!(
            self.video.collect_slot(0).unwrap(),
            VideoTimingCollect::Ready(_)
        ));
        Ok(())
    }

    /// Собирает сводку (если запрошена) и читает выход цепочки после [`Self::record_frame`].
    pub fn finish_run(&mut self, request: TailSummary) -> RigRun {
        let summary = match request {
            TailSummary::Off => None,
            TailSummary::Collect(_) | TailSummary::VariantWithSummaryDisabled => {
                Some(self.video.collect_tail_summary(0, &mut self.readout).unwrap())
            }
        };
        // Прямой шаг с половинным превью пишет превью, а не собственную картинку цепочки (если полную не заказали).
        let image = match self.full_picture {
            FullPictureRequest::Requested => self.video.output_image(),
            FullPictureRequest::NotRequested => self
                .video
                .half_preview_image()
                .unwrap_or_else(|| self.video.output_image()),
        };
        assert_eq!(
            image.format(),
            StorageImageFormat::A2B10G10R10Unorm,
            "тест сравнивает 10-битные коды выхода цепочки"
        );
        let bytes = read_storage_image_bytes(image.storage_image(), image.current_use()).unwrap();
        let codes = decode_ten_bit(&bytes);
        let encoder_codes = self
            .direct_target
            .as_ref()
            .map(|target| target.read_codes(&self.context));
        RigRun {
            bytes,
            codes,
            summary,
            encoder_codes,
        }
    }

    /// Кадр целиком: запись, fence, сбор сводки, чтение выхода.
    pub fn run(&mut self, request: TailSummary) -> RigRun {
        self.record_frame(request).unwrap();
        self.finish_run(request)
    }
}

/// Эталон «из картинки»: считает по кодам выхода и карте зон то, что можно проверить ТОЧНО без доступа к значениям до
/// округления: клиппинг (код 1023 хотя бы в одном канале) и чёрный (все коды 0) по зонам. Возвращает по зоне
/// `[clipped_px, crushed_px, units]`.
pub fn reference_from_codes(codes: &[[u32; 4]], width: u32, map: &SummaryZoneMap) -> Vec<[u64; 3]> {
    let mut zones = Vec::new();
    for row in 0..map.rows() {
        for column in 0..map.columns() {
            let rect = map.zone_rect(column, row).unwrap();
            let mut zone = [0_u64; 3];
            for y in rect.y0..rect.y1 {
                for x in rect.x0..rect.x1 {
                    let pixel = codes[(y * width + x) as usize];
                    if pixel[..3].contains(&1023) {
                        zone[0] += 1;
                    }
                    if pixel[..3].iter().all(|&code| code == 0) {
                        zone[1] += 1;
                    }
                    zone[2] += 1;
                }
            }
            zones.push(zone);
        }
    }
    zones
}

/// Сумма Y' по кодам выхода (веса BT.709, `round(1023 · Y')` по пикселю) в прямоугольнике зоны: приближённый эталон
/// поля `luma_q1023_sum` (коды округлены, поэтому допуск до одного кода на пиксель).
pub fn luma_from_codes(codes: &[[u32; 4]], width: u32, map: &SummaryZoneMap) -> Vec<u64> {
    let mut zones = Vec::new();
    for row in 0..map.rows() {
        for column in 0..map.columns() {
            let rect = map.zone_rect(column, row).unwrap();
            let mut sum = 0_u64;
            for y in rect.y0..rect.y1 {
                for x in rect.x0..rect.x1 {
                    let pixel = codes[(y * width + x) as usize];
                    let luma =
                        0.2126 * f64::from(pixel[0]) + 0.7152 * f64::from(pixel[1]) + 0.0722 * f64::from(pixel[2]);
                    sum += luma.round() as u64;
                }
            }
            zones.push(sum);
        }
    }
    zones
}

/// Упаковка отсчётов RAW10: 4 отсчёта на 5 байт (старшие 8 бит каждого, затем младшие по 2 бита).
pub fn pack_raw10(samples: &[u16], width: u32, height: u32) -> Vec<u8> {
    let stride = (width as usize / 4) * 5;
    let mut bytes = vec![0_u8; stride * height as usize];
    for row in 0..height as usize {
        for group in 0..(width as usize / 4) {
            let base = row * stride + group * 5;
            let mut low_bits = 0_u8;
            for lane in 0..4 {
                let sample = samples[row * width as usize + group * 4 + lane];
                bytes[base + lane] = (sample >> 2) as u8;
                low_bits |= ((sample & 3) as u8) << (lane * 2);
            }
            bytes[base + 4] = low_bits;
        }
    }
    bytes
}

/// Параметры кадра как в `video_direct_support::scenarios()` (`Preview`-демозаик, карта виньетирования), но с подтяжкой
/// экспозиции `ev` ступеней и выбранным профилем выхода: сцена уходит за верх таблицы и в пересвет.
pub fn params_with_exposure(ev: f32, log_profile: bool) -> IspParams {
    use isp_model::demosaic::DemosaicMethod;
    use isp_model::exposure::ExposureGain;
    use isp_model::image::DisplayGamut;
    use isp_model::lens_shading::LensShadingStep;
    use isp_model::output::OutputProfile;
    use isp_vulkan::saturation::ProductParamsRecipe;

    let capture = crate::saturation_support::viewfinder_support::isp_support::real_capture::load_real_capture(
        &crate::saturation_support::viewfinder_support::isp_support::assets_dir(),
        "real-main-lamp-gray-tile",
    );
    let mut recipe = ProductParamsRecipe::quality(DisplayGamut::Srgb);
    recipe.exposure_gain = ExposureGain::from_ev(ev).unwrap();
    let mut params = recipe.resolve(&capture.sensor, capture.neutral).unwrap();
    params.demosaic = DemosaicMethod::Preview;
    params.lens_shading = LensShadingStep::Apply(crate::lens_shading_support::asymmetric_map(12, 9));
    if log_profile {
        params.output_profile = OutputProfile::log_acescct_ap1();
        // Множитель экспозиции пути LOG (`0.18 * gain / 0.075`) берётся из `log_acescct`: у параметров, разрешённых
        // не под LOG, его нет, и шейдер использует множитель без подтяжки. Матрицы GPU не читает (они в кадре).
        let matrices = isp_model::color::matrix::Matrix3::IDENTITY.to_f32();
        params.log_acescct = Some(isp_model::params::AcescctParams {
            xyz_d50_to_working: matrices,
            working_to_ap1: matrices,
            exposure_scale: 0.18 * ExposureGain::from_ev(ev).unwrap().multiplier()
                / isp_model::params::ACESCCT_SCENE_MIDDLE_GRAY,
        });
    }
    params
}
