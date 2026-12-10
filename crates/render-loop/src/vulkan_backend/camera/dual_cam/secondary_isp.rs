//! Облегчённый GPU-конвейер для второй камеры в режиме `Dual-Cam` ([`SecondaryIspChain`], сессия 09).
//!
//! Работает без `FusedDenoiser` и без AWB-редукции: `ViewfinderFrontPass` (`CellImageDn`,
//! `AreaBox` с ограничением выхода `<= 1440×1080`) → `VideoFastIsp` (`DualLut65`), используя
//! активный `OutputProfile` (`SDR`, `HLG10`, `PQ10` или `ACEScct10`) и активный `Look`/`ToneBase`.
//! Ограничение `1440×1080` даёт >= 1:1 плотность для карточки PiP до макс. 45 % в `4K` (`972×1296`)
//! и нативную ширину `1080` пикс. при свапе в `1080p`, экономя пропускную способность памяти в `1.78×`.
//! На тиках без нового кадра (`NoNewFrame`) повторно используется готовый [`VideoOutputImage`].

use ash::vk;
use camera_contract::frame_passport::RawFramePassport;
use camera_contract::geometry::{PixelRect, SensorOrientation};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::source_window::{HorizontalMirror, SourceWindow};
use gpu_vulkan::storage_image::{SampledImageView, StorageFormatPolicy};
use isp_model::params::IspParams;
use isp_vulkan::normalized_plane::{CleanedCellImage, CleanedMosaicStorage};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::video::{
    VideoEncoderWriteSupport, VideoFastIsp, VideoFastIspConfig, VideoRecordWindow, VideoTailColorMode,
    VideoTimingCollect,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderError,
    ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderIspConfig,
};

use super::compose::{encoder_secondary_window, orientation_quarter_turns, rotation_from_quarter_turns};
use super::front_ring::FrontOutputRing;
use super::pairing::FrontSlot;

/// Политика формата выхода второй камеры (и ячеек её кольца — копия требует того же формата).
const SECONDARY_FORMAT_POLICY: StorageFormatPolicy = StorageFormatPolicy::PreferTenBitUnorm;

/// Ограничение длинной и короткой стороны выхода второй камеры (1:1 запас для 4K PiP до 45% и экономия GPU при 4K60).
const SECONDARY_MAX_LONG_SIDE: u32 = 1440;
const SECONDARY_MAX_SHORT_SIDE: u32 = 1080;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StreamSignature {
    valid_size: camera_contract::geometry::PixelSize,
    orientation: SensorOrientation,
}

/// GPU-объекты облегчённого ISP второго потока камеры в `Dual-Cam`.
pub(in crate::vulkan_backend::camera) struct SecondaryIspChain {
    front_pass: ViewfinderFrontPass,
    video_isp: VideoFastIsp,
    plan: PreviewGridPlan,
    target_extent: vk::Extent2D,
    signature: StreamSignature,
    frame_slots: usize,
    last_orientation: SensorOrientation,
    has_live_frame: bool,
    has_submitted_frame: bool,
    recorded_in_slot: Vec<bool>,
    last_gpu_us: Option<u64>,
    /// Кольцо обработанных кадров для синхронных пар `Dual-Cam` во взведённом видеопути (`None` вне его).
    retained: Option<FrontOutputRing>,
}

impl SecondaryIspChain {
    /// Создаёт `ViewfinderFrontPass` + `VideoFastIsp` под полезную область `valid_area` вторичной камеры.
    pub(super) fn new(
        context: &GpuContext,
        isp_config: &ViewfinderIspConfig,
        frame_slots: usize,
        passport: &RawFramePassport,
    ) -> Result<Self, ViewfinderError> {
        let valid_area = passport.stream.valid_area;
        let orientation = passport.stream.sensor_orientation;
        let display_logical = upright_cap_for_sensor(valid_area, orientation);
        let plan = PreviewGridPlan::resolve(
            valid_area,
            &ViewfinderCrop::FULL_SENSOR,
            orientation,
            PreviewResolutionPolicy::ScreenSize { display_logical },
        )?;
        let target_extent = vk::Extent2D {
            width: (plan.output_cells.width * 2).max(4),
            height: (plan.output_cells.height * 2).max(4),
        };
        let front_config = ViewfinderFrontPassConfig {
            frame_slots,
            awb_statistics: isp_config.awb_statistics,
            lens_shading_map: isp_config.lens_shading_map,
            largest_mosaic: isp_config.largest_mosaic,
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        };
        let front_pass = ViewfinderFrontPass::new(context, &front_config)?;
        let video_isp = VideoFastIsp::new(
            context,
            &VideoFastIspConfig {
                frame_slots,
                target_extent,
                color_mode: VideoTailColorMode::DualLut65,
                format_policy: SECONDARY_FORMAT_POLICY,
                lens_shading_limits: isp_config.lens_shading_map,
                look_lut_limits: isp_config.look_lut,
                // Вторая камера пишет только в собственную картинку: прямая запись в кодер ей не нужна.
                encoder_write: VideoEncoderWriteSupport::PreviewOnly,
            },
        )
        .map_err(|error| ViewfinderError::InvalidConfig {
            what: format!("не удалось создать VideoFastIsp второй камеры: {error}"),
        })?;
        Ok(Self {
            front_pass,
            video_isp,
            plan,
            target_extent,
            signature: StreamSignature {
                valid_size: valid_area.size,
                orientation,
            },
            frame_slots,
            last_orientation: orientation,
            has_live_frame: false,
            has_submitted_frame: false,
            recorded_in_slot: vec![false; frame_slots],
            last_gpu_us: None,
            retained: None,
        })
    }

    /// Проверяет, подходит ли цепочка под `passport` новой сессии второй камеры.
    pub(super) fn matches_passport(&self, passport: &RawFramePassport, frame_slots: usize) -> bool {
        self.frame_slots == frame_slots
            && self.signature
                == (StreamSignature {
                    valid_size: passport.stream.valid_area.size,
                    orientation: passport.stream.sensor_orientation,
                })
    }

    /// Сбрасывает состояние валидности кадра при временной остановке вторичного потока.
    pub(super) fn invalidate_stream(&mut self) {
        self.front_pass.invalidate_plane();
    }

    /// Записывает облегчённый проход `ViewfinderFrontPass → VideoFastIsp` для нового кадра второй камеры.
    /// Возвращает `true`, если на этом кадре заново перепекалась `DualLut65` 3D-LUT.
    #[expect(
        clippy::too_many_arguments,
        reason = "полная запись вторичного кадра без промежуточных аллокаций"
    )]
    pub(super) fn record_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        source: &MosaicSource,
        params: &IspParams,
        display_color_space: gpu_vulkan::swapchain::DisplayColorSpace,
        orientation: SensorOrientation,
        stream: StreamGeneration,
        sequence: u64,
    ) -> Result<bool, ViewfinderError> {
        let front_frame = ViewfinderFrontFrame {
            source,
            params,
            geometry: self.plan.isp_geometry,
            awb_mode: FrontPassAwbMode::Skip,
            frame_slot,
            stream,
            sequence,
        };
        let cleaned = self
            .front_pass
            .record_preview_grid(command_buffer, &front_frame, &self.plan)?;
        let storage = cleaned.resolve_storage_for_stream(stream)?;
        let CleanedMosaicStorage::CellImageDn(cell_img) = storage else {
            return Err(ViewfinderError::InvalidGeometry {
                what: "вторичный передний проход не вернул CellImageDn".to_owned(),
            });
        };
        let window = resolve_secondary_window(self.target_extent, cell_img, self.plan.isp_geometry.valid_area);
        let report = self
            .video_isp
            .record_from_cleaned_mosaic(
                command_buffer,
                frame_slot,
                cell_img,
                params,
                display_color_space,
                window,
            )
            .map_err(|error| ViewfinderError::InvalidConfig {
                what: format!("ошибка VideoFastIsp второй камеры: {error}"),
            })?;
        if let Some(flag) = self.recorded_in_slot.get_mut(frame_slot) {
            *flag = true;
        }
        self.last_orientation = orientation;
        self.has_live_frame = true;
        Ok(report.baked_lut)
    }

    /// Освобождает дескрипторы и тайминги слота после fence сабмита.
    pub(super) fn collect_slot(&mut self, frame_slot: usize) {
        let was_recorded = self
            .recorded_in_slot
            .get_mut(frame_slot)
            .is_some_and(|flag| std::mem::replace(flag, false));
        let _ = self.front_pass.collect(frame_slot);
        if let Ok(timing) = self.video_isp.collect_slot(frame_slot)
            && was_recorded
        {
            match timing {
                VideoTimingCollect::Ready(times) => {
                    self.last_gpu_us = Some((times.total_ms.max(0.0) * 1000.0).round() as u64);
                    self.has_submitted_frame = true;
                }
                VideoTimingCollect::NotRecorded => {
                    self.has_submitted_frame = true;
                }
                VideoTimingCollect::NotReady => {}
            }
        }
    }

    /// Последнее измеренное время GPU прохода `SecondaryIspChain`, мкс.
    pub(super) fn last_gpu_us(&self) -> Option<u64> {
        self.last_gpu_us
    }

    /// Откатывает состояние кэша LUT и раскладки, если командный буфер слота не попал в очередь.
    pub(super) fn note_frame_not_submitted(&mut self, frame_slot: usize) {
        if let Some(flag) = self.recorded_in_slot.get_mut(frame_slot) {
            *flag = false;
        }
        self.front_pass.note_frame_not_submitted(frame_slot);
        self.video_isp.note_frame_not_submitted(frame_slot);
        self.has_live_frame = self.has_submitted_frame;
    }

    /// Готовый кадр второй камеры для превью экрана (всегда прямой поворот + зеркало селфи).
    pub(super) fn display_source(&self) -> Option<(SampledImageView, SourceWindow)> {
        if !self.has_live_frame {
            return None;
        }
        let img = self.video_isp.output_image();
        let rotation = rotation_from_quarter_turns(orientation_quarter_turns(self.last_orientation));
        let window = img
            .content_window()
            .with_rotation(rotation)
            .with_mirror(HorizontalMirror::On);
        Some((img.sampled_view(), window))
    }

    /// Готовый кадр второй камеры для видеокодера с относительным поворотом и опциональным зеркалом файла.
    pub(super) fn encoder_source(
        &self,
        primary_initial: SensorOrientation,
        mirror_in_output: bool,
    ) -> Option<(SampledImageView, SourceWindow)> {
        if !self.has_live_frame {
            return None;
        }
        let img = self.video_isp.output_image();
        let window = encoder_secondary_window(
            img.content_window(),
            self.last_orientation,
            primary_initial,
            mirror_in_output,
        );
        Some((img.sampled_view(), window))
    }
}

impl SecondaryIspChain {
    /// Включает кольцо из `slots` ячеек (взведённый путь `Dual-Cam`). Уже есть кольцо не меньше — ничего не делает:
    /// заменять кольцо, которое могут читать отправленные шаги, нельзя (новая цепочка создаётся только на простое).
    pub(super) fn ensure_retained_ring(&mut self, context: &GpuContext, slots: usize) -> Result<(), ViewfinderError> {
        if self.retained.as_ref().is_some_and(|ring| ring.len() >= slots) {
            return Ok(());
        }
        if self.retained.is_some() && self.has_submitted_frame {
            return Err(ViewfinderError::InvalidConfig {
                what: format!("кольцо фронталки нельзя расширить до {slots} ячеек, пока его читает GPU"),
            });
        }
        let ring = FrontOutputRing::new(context, &self.video_isp, SECONDARY_FORMAT_POLICY, slots).map_err(|error| {
            ViewfinderError::InvalidConfig {
                what: format!("не удалось выделить кольцо кадров фронталки: {error}"),
            }
        })?;
        self.retained = Some(ring);
        Ok(())
    }

    /// Копирует только что записанный выход в ячейку `slot` кольца (после [`Self::record_frame`] в том же буфере).
    pub(super) fn retain_output(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: FrontSlot,
    ) -> Result<(), ViewfinderError> {
        let Some(ring) = self.retained.as_mut() else {
            return Err(ViewfinderError::InvalidConfig {
                what: "кольцо кадров фронталки не включено".to_owned(),
            });
        };
        ring.retain(command_buffer, &mut self.video_isp, slot, self.last_orientation)
            .map_err(|error| ViewfinderError::InvalidConfig {
                what: format!("кадр фронталки не скопирован в кольцо: {error}"),
            })
    }

    /// Кадр ячейки `slot` для превью экрана (прямой поворот + зеркало селфи, как у [`Self::display_source`]).
    pub(super) fn retained_display_source(&self, slot: FrontSlot) -> Option<(SampledImageView, SourceWindow)> {
        let (view, content, orientation) = self.retained.as_ref()?.cell(slot)?;
        let rotation = rotation_from_quarter_turns(orientation_quarter_turns(orientation));
        Some((view, content.with_rotation(rotation).with_mirror(HorizontalMirror::On)))
    }

    /// Кадр ячейки `slot` для видеокодера (как у [`Self::encoder_source`]).
    pub(super) fn retained_encoder_source(
        &self,
        slot: FrontSlot,
        primary_initial: SensorOrientation,
        mirror_in_output: bool,
    ) -> Option<(SampledImageView, SourceWindow)> {
        let (view, content, orientation) = self.retained.as_ref()?.cell(slot)?;
        let window = encoder_secondary_window(content, orientation, primary_initial, mirror_in_output);
        Some((view, window))
    }

    /// Сабмит шага с копией в `slot` не принят: ячейка кольца возвращается к прежнему состоянию.
    pub(super) fn rollback_retained(&mut self, slot: FrontSlot) {
        if let Some(ring) = self.retained.as_mut() {
            ring.rollback(slot);
        }
    }

    /// Сколько ячеек кольца выделено сейчас (0 — кольца нет).
    pub(super) fn retained_cells(&self) -> usize {
        self.retained.as_ref().map_or(0, FrontOutputRing::len)
    }

    /// Освобождает кольцо (только на простое GPU: его ячейки могли читать отправленные шаги). Следующий взвод
    /// выделит кольцо под свою глубину look-ahead.
    pub(super) fn drop_retained_gpu_idle(&mut self) {
        self.retained = None;
    }

    /// Поток фронталки ушёл: ячейки кольца больше не его кадры.
    pub(super) fn forget_retained(&mut self) {
        if let Some(ring) = self.retained.as_mut() {
            ring.forget_contents();
        }
    }
}

fn upright_cap_for_sensor(valid_area: PixelRect, orientation: SensorOrientation) -> vk::Extent2D {
    let swaps = orientation_quarter_turns(orientation) % 2 == 1;
    let max_w = if swaps {
        SECONDARY_MAX_SHORT_SIDE
    } else {
        SECONDARY_MAX_LONG_SIDE
    };
    let max_h = if swaps {
        SECONDARY_MAX_LONG_SIDE
    } else {
        SECONDARY_MAX_SHORT_SIDE
    };
    let (up_w, up_h) = if swaps {
        (valid_area.size.height, valid_area.size.width)
    } else {
        (valid_area.size.width, valid_area.size.height)
    };
    vk::Extent2D {
        width: up_w.min(max_w).max(4),
        height: up_h.min(max_h).max(4),
    }
}

fn resolve_secondary_window(
    target_extent: vk::Extent2D,
    cell_img: CleanedCellImage<'_>,
    virt_valid: PixelRect,
) -> VideoRecordWindow {
    let clean_cells = CleanedCellImage::cell_extent(cell_img.mosaic_extent());
    let crop_cx = ((clean_cells.width.saturating_sub(target_extent.width / 2)) / 2) as i32;
    let crop_cy = ((clean_cells.height.saturating_sub(target_extent.height / 2)) / 2) as i32;
    let origin = cell_img.origin_in_valid_area();
    VideoRecordWindow {
        valid_area_size: virt_valid.size,
        output_origin_in_valid: vk::Offset2D {
            x: origin.x + crop_cx * 2,
            y: origin.y + crop_cy * 2,
        },
        cell_crop_offset: vk::Offset2D { x: crop_cx, y: crop_cy },
    }
}
