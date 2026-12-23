//! Контроллер единой видеоцепочки `16b` ([`VideoChainController`]):
//!
//! Когда активна видеозапись/видеопроба в режиме [`VideoProbeChainMode::UnifiedVideoIsp`]:
//! * поле обработки переднего прохода / шумодава выбирается политикой [`PreviewResolutionPolicy::VideoField`]:
//!   ровно то поле сенсора, которое нужно режиму стабилизации (см. `video-stabilization::processing_field`);
//!   в `4K` оно читается 1:1, в `1080p`/`720p` уменьшается `AreaBox` до шумодава;
//! * шумодав переводится в видео-контекст (`Video1080p`, `Video4k30` или `Video4k60` без тяжёлого
//!   пространственного фильтра, с `HotPixels + Temporal CR5 + InlineAlign` и без дневного/burst-bypass);
//! * один вызов [`VideoFastIsp::record_from_cleaned_mosaic`] поверх `CleanedCellImage` (`RGBA16F`) строит
//!   единственное полноразмерное [`VideoOutputImage`], которое без второго прохода ISP читает и видеокодер
//!   (`Identity`), и уменьшенный компоновщик экрана ([`SourceRotation`]);
//! * при прямой записи в картинку кодера (блок P2 сессии video 11a) шаг может не писать полноразмерную картинку, а
//!   записать вдвое меньшее превью ([`VideoPreviewScale::Half`]). Что показывать и свежа ли полноразмерная картинка,
//!   знает `pictures::PictureLedger`; читатели просят «картинку для показа» ([`VideoChainController::live_display_source`],
//!   [`VideoChainController::live_shown_frame_source`]) или «полный кадр» ([`VideoChainController::live_full_frame_source`])
//!   и не знают, какая картинка лежит внутри.

use ash::vk;
use camera_contract::geometry::{PixelRect, SensorOrientation};
use denoise_model::DenoiseContext;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::source_window::{HorizontalMirror, SourceRotation, SourceWindow};
use gpu_vulkan::storage_image::SampledImageView;
use isp_vulkan::normalized_plane::{CleanedCellImage, CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::QualityError;
use isp_vulkan::video::{
    EncoderPlacement, PlacementTurn, VideoEncoderOutput, VideoEncoderWriteSupport, VideoFastIsp, VideoFastIspConfig,
    VideoPreviewScale, VideoRecordWindow, VideoTimingCollect, VideoWarpInput,
};
use isp_vulkan::viewfinder::{PreviewGridPlan, ViewfinderError, ViewfinderGeometry};
use video_stabilization::ProcessingFieldRequest;

use self::horizon_ledger::{HorizonLedger, RecordedHorizon};
use self::pictures::{DisplayPicture, FullPictureAge, LivePictures, PictureLedger};
use super::display_roll::{RollDecision, roll_for};
use super::{EncoderWrite, IspTarget, NewIspFrame};
use crate::video_processing_area::VideoProcessingArea;
use crate::video_zoom_plan::ZoomPlanning;
use crate::viewfinder::{VideoDenoiseProfile, VideoHorizonFacts};
use crate::vulkan_backend::camera::external_stage::{ExternalStageDiagnostics, ExternalStageExecutor};
use denoise_vulkan::{CarriedFrames, GridChangePolicy};

mod horizon_ledger;
pub(in crate::vulkan_backend::camera) mod pictures;
mod reference_picture;
pub(in crate::vulkan_backend::camera) mod tail_summary;

/// Порог короткой стороны (пиксели) для распознавания `4K`-цели (3840×2160).
const UHD_SHORT_SIDE_PX: u32 = 2160;
/// Порог длинной стороны (пиксели) для распознавания `4K`-цели.
const UHD_LONG_SIDE_PX: u32 = 3840;
/// Порог частоты кадров для выбора облегчённого режима `Video4k60` (`Temporal-only + InlineAlign`).
const HIGH_FPS_THRESHOLD: u32 = 50;

/// Режим геометрической выборки в едином видео-ISP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoChainWarpMode {
    /// Штатный быстрый путь без стабилизационного варпа (`PreviewResolutionPolicy::VideoCrop`).
    #[default]
    Disabled,
    /// Стабилизационный варп `WarpGrid` (`PreviewResolutionPolicy::VideoWarp` поверх полного `4:3`).
    Enabled,
}

/// Как кадр цепочки ложится в кадр файла при прямой записи в картинку кодера (решает маршрут шага).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FileWindowFit {
    /// Цепочки нет или у неё не собраны пайплайны прямой записи (устройство без `shaderStorageImageWriteWithoutFormat`
    /// или переключатель выключил прямую запись).
    NoDirectPipelines,
    /// Кадр файла — окно выхода цепочки (всё, центральная вырезка QuickTake из `PHOTO`), возможно повёрнутое на 180°
    /// (переворот камеры внутри файла). Пиксель файла равен пикселю цепочки: ISP пишет его прямо на своё место.
    Placed(EncoderPlacement),
    /// Между выходом цепочки и кадром файла настоящий масштаб (другая ширина или вырезка не на целый пиксель).
    NeedsScale,
    /// Камера повёрнута относительно начала файла на четверть оборота (90°/270°).
    RelativeQuarterTurn,
}

/// Спецификация активной видеоцепочки по запросу кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoChainSpec {
    /// Целевой размер выходного изображения для видеокодера (обычно `3840×2160` или `1920×1080`).
    pub target_extent: vk::Extent2D,
    /// Целевая частота кадров видео (например, 30 или 60).
    pub fps: u32,
    /// ДОПОЛНИТЕЛЬНЫЙ запас ячеек `2×2` вокруг поля режима (ручка пробы `video_probe.stab_margin_cells`; в продукте
    /// `(0, 0)`: поле режима выводит сам стабилизатор).
    pub stab_margin_cells: vk::Extent2D,
    /// Какой режим стабилизации задаёт поле обработки (режим, горизонт, политика кропа).
    pub field_request: ProcessingFieldRequest,
    /// Активирована ли 2D-сетка стабилизации в `VideoFastIsp`.
    pub warp_mode: VideoChainWarpMode,
    /// Включены ли планы по зуму (широкий в движении, чёткий на покое).
    pub zoom_planning: ZoomPlanning,
}

/// Сколько кадров накопления шумодава переживает смена плана зума (широкий ↔ чёткий): предел веса перенесённой
/// памяти. Замер на стенде `vulkan_video_zoom_switch` (шум на кадре смены относительно плато, гладкая область):
/// предел 2 даёт `1.5×` (на чёткий), 4 — `1.05×` и `1.6×`, 8 — `0.85×` и `1.4×`, 16 — `0.8×` и `1.3×`; без
/// переноса — `4.4×` и `3.8×`. Мелкая деталь от предела не зависит (там история отвергается как не похожая).
/// Выбрано 8: оба направления не выше `1.4×` плато, вдвое меньше полного предела накопления (16).
const ZOOM_SWITCH_CARRIED_FRAMES: f32 = 8.0;

impl VideoChainSpec {
    /// Что шумодав делает с временной памятью, когда сетка чтения сменилась: цепочка с планами зума переносит память
    /// в новую сетку (смена плана не должна быть видна в файле), остальные начинают заново.
    pub fn grid_change_policy(self) -> GridChangePolicy {
        match self.zoom_planning {
            ZoomPlanning::SharpOnSettle => match CarriedFrames::new(ZOOM_SWITCH_CARRIED_FRAMES) {
                Some(carried) => GridChangePolicy::CarryHistory { carried },
                None => GridChangePolicy::RestartMemory,
            },
            ZoomPlanning::WideOnly => GridChangePolicy::RestartMemory,
        }
    }

    /// Раскладывает `(target_extent, fps)` в контекст политики шумодава `denoise-model`.
    pub fn denoise_context(self) -> DenoiseContext {
        let long_side = self.target_extent.width.max(self.target_extent.height);
        let short_side = self.target_extent.width.min(self.target_extent.height);
        if long_side >= UHD_LONG_SIDE_PX && short_side >= UHD_SHORT_SIDE_PX {
            if self.fps >= HIGH_FPS_THRESHOLD {
                DenoiseContext::Video4k60
            } else {
                DenoiseContext::Video4k30
            }
        } else {
            DenoiseContext::Video1080p
        }
    }

    /// Публичный профиль шумодава видео для телеметрии [`crate::viewfinder::VideoProbeSinkDiagnostics`].
    pub fn denoise_profile(self) -> VideoDenoiseProfile {
        match self.denoise_context() {
            DenoiseContext::Video4k60 => VideoDenoiseProfile::Video4k60,
            DenoiseContext::Video4k30 => VideoDenoiseProfile::Video4k30,
            DenoiseContext::Video1080p
            | DenoiseContext::Viewfinder
            | DenoiseContext::StillSingle
            | DenoiseContext::StillBurst => VideoDenoiseProfile::Video1080p,
        }
    }

    /// Область обработки цепочки: единая формула в [`VideoProcessingArea`] (её же меряет стенд цены).
    pub fn processing_area(self) -> VideoProcessingArea {
        VideoProcessingArea {
            request: self.field_request,
            chain_extent: self.target_extent,
            extra_margin_cells: (self.stab_margin_cells.width, self.stab_margin_cells.height),
        }
    }

    /// План сетки переднего прохода / шумодава для камеры с полезной областью `valid_area` (его читают и шаг
    /// рисования кадра, и стабилизатор — границы окна берутся из того, что план реально обработал).
    pub fn plan_for(
        self,
        valid_area: PixelRect,
        sensor_orientation: SensorOrientation,
    ) -> Result<PreviewGridPlan, ViewfinderError> {
        self.processing_area().plan(valid_area, sensor_orientation)
    }
}

/// Телеметрия единой видеоцепочки для [`super::super::video_probe::VideoProbeStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(in crate::vulkan_backend::camera) struct VideoChainTelemetry {
    pub unified_frames_rendered: u64,
    pub video_isp_gpu_us_last: Option<u64>,
    /// Факты о горизонте последнего записанного в цепочку кадра (`None` — цепочки или стабилизации нет).
    pub horizon: Option<VideoHorizonFacts>,
    /// Кадры, чей угол контр-вращения не принят и показан без поворота.
    pub display_rolls_rejected: u64,
}

struct ActiveVideoChain {
    spec: VideoChainSpec,
    isp: VideoFastIsp,
    initial_orientation: Option<SensorOrientation>,
    last_orientation: SensorOrientation,
    last_mirror: HorizontalMirror,
    has_live_frame: bool,
    has_submitted_frame: bool,
    /// Горизонт и поворот показа записанных кадров (защёлкивается вместе с `last_mirror`, откатывается с `has_live_frame`).
    horizons: HorizonLedger,
    /// Какая картинка «для показа» и свежа ли полноразмерная (откатывается вместе с `has_live_frame`).
    pictures: PictureLedger,
    /// Размер превью прямых шагов, выбранный при взводе.
    preview_scale: VideoPreviewScale,
    rendered_frames: u64,
    last_gpu_us: Option<u64>,
    /// Сводка шейдера хвоста этого взвода (двойники строятся только при включённом слое журнала).
    tail_summary: tail_summary::TailSummaryChannel,
}

/// Ленивый владелец GPU-объектов [`VideoFastIsp`]: пока видеопоток не запущен (`Attach`),
/// `active` равен `None` и не занимает ни одного байта VRAM.
#[derive(Default)]
pub(in crate::vulkan_backend::camera) struct VideoChainController {
    active: Option<ActiveVideoChain>,
    external_stages: ExternalStageExecutor,
    cumulative_rendered: u64,
    last_gpu_us: Option<u64>,
    /// Кадры, чей угол контр-вращения не принят (за жизнь контроллера: переживает снятие цепочки, как и счётчики).
    display_rolls_rejected: u64,
}

impl VideoChainController {
    /// Запущена ли единая видеоцепочка `16b`.
    pub(in crate::vulkan_backend::camera) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Доступ к слотам внешних стадий видеоконвейера (`VA2`).
    #[allow(dead_code)]
    pub(in crate::vulkan_backend::camera) fn external_stages_mut(&mut self) -> &mut ExternalStageExecutor {
        &mut self.external_stages
    }

    /// Текущая диагностика внешних стадий видеоконвейера (`VA2`).
    #[allow(dead_code)]
    pub(in crate::vulkan_backend::camera) fn external_stage_diagnostics(&self) -> &ExternalStageDiagnostics {
        self.external_stages.diagnostics()
    }

    /// Выделяет [`VideoFastIsp`] и заранее компилирует все 4 основы тона под `spec`.
    pub(in crate::vulkan_backend::camera) fn activate(
        &mut self,
        context: &GpuContext,
        frame_slots: usize,
        spec: VideoChainSpec,
        encoder_write: crate::config::EncoderWritePolicy,
        preview_scale: VideoPreviewScale,
    ) -> Result<(), ViewfinderError> {
        // Пайплайны прямой записи собираем только при согласии переключателя и поддержке устройства: иначе цепочка
        // остаётся ровно прежней (ни лишних шейдеров, ни лишних дескрипторов).
        let direct_write =
            if encoder_write.builds_direct_pipelines() && context.capabilities().storage_image_write_without_format {
                match preview_scale {
                    VideoPreviewScale::Full => VideoEncoderWriteSupport::Direct,
                    VideoPreviewScale::Half => VideoEncoderWriteSupport::DirectWithHalfPreview,
                }
            } else {
                VideoEncoderWriteSupport::PreviewOnly
            };
        // Факт для журнала: на телефоне по этой строке видно, собраны ли пайплайны прямой записи (а не только запрошены).
        tracing::info!(
            target: "fasticamera::render::video_path",
            ?encoder_write,
            device_writes_without_format = context.capabilities().storage_image_write_without_format,
            direct_pipelines = direct_write.builds_direct_pipelines(),
            ?preview_scale,
            "видеоцепочка: пайплайны прямой записи в картинку кодера"
        );
        let config = VideoFastIspConfig::product(frame_slots, spec.target_extent).with_encoder_write(direct_write);
        let isp = VideoFastIsp::new(context, &config).map_err(map_quality_error)?;
        self.last_gpu_us = None;
        self.active = Some(ActiveVideoChain {
            spec,
            isp,
            initial_orientation: None,
            last_orientation: SensorOrientation::Degrees0,
            last_mirror: HorizontalMirror::Off,
            has_live_frame: false,
            has_submitted_frame: false,
            horizons: HorizonLedger::default(),
            pictures: PictureLedger::new(frame_slots),
            preview_scale,
            rendered_frames: 0,
            last_gpu_us: None,
            tail_summary: tail_summary::TailSummaryChannel::default(),
        });
        Ok(())
    }

    /// Освобождает [`VideoFastIsp`] (3D-LUT, [`VideoOutputImage`], буферы) — вызывать только после
    /// ожидания завершения активных сабмитов показа.
    pub(in crate::vulkan_backend::camera) fn deactivate(&mut self) {
        self.active = None;
    }

    /// Выводит цепочку из работы БЕЗ уничтожения её GPU-объектов: GPU не освободился (занят шагами или показом), а
    /// уничтожить объекты под занятым GPU нельзя. Объекты `VideoFastIsp` остаются в учтённой утечке (как кольцо шагов
    /// при том же исходе, см. `StepRing::retire`); остальное состояние цепочки обычное и освобождается. `true` —
    /// цепочка была активна.
    pub(in crate::vulkan_backend::camera) fn retire_leaking_gpu_objects(&mut self) -> bool {
        let Some(ActiveVideoChain { isp, .. }) = self.active.take() else {
            return false;
        };
        tracing::error!(
            target: "fasticamera::render::video_path",
            "GPU не освободился до снятия видеоцепочки: объекты VideoFastIsp оставлены в утечке"
        );
        std::mem::forget(isp);
        true
    }

    /// Записывает проход [`VideoFastIsp`] поверх уже готовой очищенной ячейковой мозаики `RGBA16F`.
    pub(in crate::vulkan_backend::camera) fn record_from_cleaned(
        &mut self,
        frame: &IspTarget,
        input: &NewIspFrame<'_>,
        cleaned: CleanedMosaic<'_>,
        isp_geometry: ViewfinderGeometry,
    ) -> Result<(), ViewfinderError> {
        let Some(active) = self.active.as_mut() else {
            return Err(ViewfinderError::InvalidConfig {
                what: "попытка записать кадр видеоцепочки при неактивном VideoChainController".to_owned(),
            });
        };

        let storage = cleaned.resolve_storage_for_stream(input.stream)?;
        let CleanedMosaicStorage::CellImageDn(cell_img) = storage else {
            return Err(ViewfinderError::InvalidGeometry {
                what: "видеоцепочка 16b ожидает CleanedMosaicStorage::CellImageDn".to_owned(),
            });
        };

        let window = resolve_video_record_window(active.spec.target_extent, cell_img, isp_geometry)?;
        let warp = match input.warp_grid {
            Some(grid) => VideoWarpInput::Grid(grid),
            None => VideoWarpInput::None,
        };
        let encoder_output = match frame.encoder_write {
            EncoderWrite::NotRequested => VideoEncoderOutput::NotRequested,
            EncoderWrite::Direct(write) => VideoEncoderOutput::DirectImage(write),
        };
        let report = active
            .isp
            .record_from_cleaned_mosaic_to_outputs(
                frame.command_buffer,
                frame.ring_slot,
                cell_img,
                input.params,
                frame.display_color_space,
                window,
                warp,
                encoder_output,
                frame.tail_summary.for_isp(),
            )
            .map_err(map_quality_error)?;
        // Какую картинку записал шаг: от этого зависит, что показывать и свежа ли полноразмерная.
        active.pictures.record(frame.ring_slot, report.written);

        if active.initial_orientation.is_none() {
            active.initial_orientation = Some(input.geometry.sensor_orientation);
        }
        active.last_orientation = input.geometry.sensor_orientation;
        active.last_mirror = input.mirror;
        active.has_live_frame = true;
        // Поворот показа решается один раз, при записи кадра, и относится именно к его выходу (см. `HorizonLedger`).
        let roll = match roll_for(input.horizon, input.mirror) {
            RollDecision::Straight => None,
            RollDecision::Rolled(roll) => Some(roll),
            RollDecision::Rejected => {
                self.display_rolls_rejected += 1;
                None
            }
        };
        active.horizons.record(
            frame.ring_slot,
            RecordedHorizon {
                facts: input.horizon,
                roll,
            },
        );
        Ok(())
    }

    /// Собирает тайминги GPU слота и обновляет счётчик успешно отработавших кадров видео-ISP.
    pub(in crate::vulkan_backend::camera) fn collect_slot(&mut self, slot: usize) -> Result<(), ViewfinderError> {
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        match active.isp.collect_slot(slot).map_err(map_quality_error)? {
            VideoTimingCollect::Ready(times) => {
                let gpu_us = (times.total_ms.max(0.0) * 1000.0).round() as u64;
                active.has_submitted_frame = true;
                active.horizons.confirm_submitted(slot);
                active.pictures.confirm_submitted(slot);
                active.rendered_frames += 1;
                active.last_gpu_us = Some(gpu_us);
                self.cumulative_rendered += 1;
                self.last_gpu_us = Some(gpu_us);
            }
            VideoTimingCollect::NotRecorded | VideoTimingCollect::NotReady => {}
        }
        Ok(())
    }

    /// Откатывает ожидание кэша LUT и раскладки, если командный буфер не ушёл в очередь.
    pub(in crate::vulkan_backend::camera) fn note_frame_not_submitted(&mut self, slot: usize) {
        if let Some(active) = self.active.as_mut() {
            active.isp.note_frame_not_submitted(slot);
            active.has_live_frame = active.has_submitted_frame;
            active.horizons.roll_back_unsubmitted(slot);
            active.pictures.roll_back_unsubmitted(slot);
        }
    }

    /// Размер картинки «для показа» активной цепочки (`None` — цепочки нет): полный или половинный. Нужен тем, кто
    /// хранит копию показанного кадра.
    pub(in crate::vulkan_backend::camera) fn display_extent(&self) -> Option<vk::Extent2D> {
        let active = self.active.as_ref()?;
        Some(Self::display_image(active).extent())
    }

    /// Картинка «для показа» активной цепочки: половинное превью последнего прямого шага или собственная картинка.
    /// Единственное место, где решается, какую картинку читают экран, PiP, View Assist, заполнители и хранитель.
    fn display_image(active: &ActiveVideoChain) -> &isp_vulkan::video::VideoOutputImage {
        match (active.pictures.live().display, active.isp.half_preview_image()) {
            (DisplayPicture::HalfPreview, Some(preview)) => preview,
            _ => active.isp.output_image(),
        }
    }

    /// Записывает копию картинки «для показа» в `destination` (FixB2 #13: хранитель последнего показанного кадра).
    /// Картинка после копии возвращается в раскладку чтения, поэтому следующий проход ISP продолжает как обычно.
    /// Цепочки нет или картинка ещё не записана — ошибка (копировать нечего).
    pub(in crate::vulkan_backend::camera) fn record_display_copy_to(
        &mut self,
        command_buffer: vk::CommandBuffer,
        destination: &gpu_vulkan::storage_image::StorageImage,
        destination_previous: gpu_vulkan::storage_image::StorageImagePreviousUse,
        destination_reader: gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage,
    ) -> Result<(), gpu_vulkan::error::GpuError> {
        let Some(active) = self.active.as_mut() else {
            return Err(gpu_vulkan::error::GpuError::InvalidArgument {
                what: "единой видеоцепочки нет: копировать нечего".to_owned(),
            });
        };
        match active.pictures.live().display {
            DisplayPicture::FullOutput => {
                active
                    .isp
                    .record_output_copy_to(command_buffer, destination, destination_previous, destination_reader)
            }
            DisplayPicture::HalfPreview => active.isp.record_half_preview_copy_to(
                command_buffer,
                destination,
                destination_previous,
                destination_reader,
            ),
        }
    }

    /// Записан ли в цепочку хоть один принятый или ожидающий сабмита кадр (есть что показывать).
    pub(in crate::vulkan_backend::camera) fn has_live_frame(&self) -> bool {
        self.active.as_ref().is_some_and(|active| active.has_live_frame)
    }

    /// Что сейчас лежит в картинках цепочки (для читателей полноразмерного кадра и их заказов).
    pub(in crate::vulkan_backend::camera) fn live_pictures(&self) -> Option<LivePictures> {
        self.active.as_ref().map(|active| active.pictures.live())
    }

    /// Шаг, только что записанный в цепочку, написал кадр `frame`: картинка «для показа» содержит именно его (метка
    /// для журнала «чёрного ящика»; цепочки нет — ничего не меняется).
    pub(in crate::vulkan_backend::camera) fn stamp_display_frame(&mut self, frame: pictures::PictureFrame) {
        if let Some(active) = self.active.as_mut() {
            active.pictures.stamp_frame(frame);
        }
    }

    /// Размер превью, выбранный при взводе (`None` — цепочки нет или прямых шагов в ней нет).
    pub(in crate::vulkan_backend::camera) fn applied_preview_scale(&self) -> Option<VideoPreviewScale> {
        let active = self.active.as_ref()?;
        active
            .isp
            .supports_direct_encoder_write()
            .then_some(active.preview_scale)
    }

    /// Окно кодера для картинки цепочки: относительный поворот к стартовой камере (без зеркала и без поворота показа).
    fn encoder_window(active: &ActiveVideoChain, image: &isp_vulkan::video::VideoOutputImage) -> SourceWindow {
        let initial = active.initial_orientation.unwrap_or(active.last_orientation);
        let relative_turns = (quarter_turns(active.last_orientation) + 4 - quarter_turns(initial)) % 4;
        image
            .content_window()
            .with_rotation(rotation_from_quarter_turns(relative_turns))
    }

    /// ПОЛНОРАЗМЕРНАЯ картинка цепочки для видеокодера с относительным поворотом к стартовой камере; `None` — кадров
    /// нет или полноразмерная картинка не годится под требование `age` (последний кадр записан только в превью).
    ///
    /// Заголовок MP4 (`tkhd`) фиксирует ориентацию первой камеры на старте записи; при перевороте
    /// `back (90°) ↔ front (270°)` без закрытия файла кадры новой камеры поворачиваются на разницу
    /// углов (`180°`), оставаясь прямо ориентированными без зеркалирования.
    pub(in crate::vulkan_backend::camera) fn live_full_frame_source(
        &self,
        age: FullPictureAge,
    ) -> Option<(SampledImageView, SourceWindow)> {
        let active = self.active.as_ref()?;
        if !active.has_live_frame || !active.pictures.live().full_is_usable(age) {
            return None;
        }
        let image = active.isp.output_image();
        Some((image.sampled_view(), Self::encoder_window(active, image)))
    }

    /// Картинка «для показа» (любого размера) с окном кодера: основа заполнителей и хранителя показанного кадра.
    /// Размытому заполнителю хватает половинного превью, а полный кадр ему не нужен.
    pub(in crate::vulkan_backend::camera) fn live_shown_frame_source(
        &self,
    ) -> Option<(SampledImageView, SourceWindow)> {
        let active = self.active.as_ref()?;
        if !active.has_live_frame {
            return None;
        }
        let image = Self::display_image(active);
        Some((image.sampled_view(), Self::encoder_window(active, image)))
    }

    /// Можно ли кадру, который сейчас будет записан (с ориентацией сенсора `frame_orientation`), лечь в файл размера
    /// `file_extent` прямой записью ISP. Ответ строится по тем же правилам, что окно кодера
    /// ([`Self::live_full_frame_source`]), но для БУДУЩЕГО кадра: ориентации прошлого кадра ещё не заменены новой, поэтому
    /// `live_full_frame_source` до записи ISP отвечал бы про предыдущий кадр.
    pub(in crate::vulkan_backend::camera) fn file_window_fit(
        &self,
        file_extent: vk::Extent2D,
        frame_orientation: SensorOrientation,
    ) -> FileWindowFit {
        let Some(active) = self.active.as_ref() else {
            return FileWindowFit::NoDirectPipelines;
        };
        if !active.isp.supports_direct_encoder_write() {
            return FileWindowFit::NoDirectPipelines;
        }
        let chain = active.isp.output_image().extent();
        // Первый кадр файла открывает ориентацию начала (как в `record_from_cleaned`): поворота относительно неё нет.
        let initial = active.initial_orientation.unwrap_or(frame_orientation);
        fit_chain_window_to_file(chain, file_extent, frame_orientation, initial)
    }

    /// То же [`VideoOutputImage`] для превью экрана: поворот сенсора в прямое положение + зеркало камеры.
    pub(in crate::vulkan_backend::camera) fn live_display_source(&self) -> Option<(SampledImageView, SourceWindow)> {
        let active = self.active.as_ref()?;
        if !active.has_live_frame {
            return None;
        }
        let img = Self::display_image(active);
        let rotation = rotation_of(active.last_orientation);
        let window = img
            .content_window()
            .with_rotation(rotation)
            .with_mirror(active.last_mirror);
        // Контр-вращение «окна в мир» — только в показе; окно кодера (`live_full_frame_source`) его не содержит.
        let window = match active.horizons.latest().roll {
            Some(roll) => window.with_display_roll(roll),
            None => window,
        };
        Some((img.sampled_view(), window))
    }

    /// Новый файл начинается (подключение кодера к взведённой цепочке): ориентация `tkhd` — у камеры, которая
    /// сейчас в кадре, а не у той, что была при взводе (взвод живёт через перевороты в режиме VIDEO).
    pub(in crate::vulkan_backend::camera) fn relatch_file_orientation(&mut self) {
        if let Some(active) = self.active.as_mut() {
            active.initial_orientation = active.has_live_frame.then_some(active.last_orientation);
        }
    }

    /// Ориентация сенсора, с которой открылся первый кадр активного видеофайла (`tkhd` MP4/MOV).
    pub(in crate::vulkan_backend::camera) fn initial_orientation(&self) -> Option<SensorOrientation> {
        let active = self.active.as_ref()?;
        Some(active.initial_orientation.unwrap_or(active.last_orientation))
    }

    /// Текущая телеметрия единой видеоцепочки.
    pub(in crate::vulkan_backend::camera) fn telemetry(&self) -> VideoChainTelemetry {
        VideoChainTelemetry {
            unified_frames_rendered: self.cumulative_rendered,
            video_isp_gpu_us_last: self.active.as_ref().map_or(self.last_gpu_us, |a| a.last_gpu_us),
            horizon: self.active.as_ref().and_then(|a| a.horizons.latest().facts),
            display_rolls_rejected: self.display_rolls_rejected,
        }
    }

    /// Читает пиксели [`VideoOutputImage`] для тестового паритета (`test-support`).
    #[cfg(feature = "test-support")]
    pub(super) fn read_live_picture(
        &self,
    ) -> Result<Option<crate::vulkan_backend::ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        let Some(active) = self.active.as_ref() else {
            return Ok(None);
        };
        if !active.has_live_frame {
            return Ok(None);
        }
        let img = Self::display_image(active);
        let extent = img.extent();
        let pixels = gpu_vulkan::kit_test_support::read_storage_image_rgba(img.storage_image(), img.current_use())?;
        Ok(Some(crate::vulkan_backend::ViewfinderReadback {
            width: extent.width,
            height: extent.height,
            pixels,
        }))
    }
}

fn resolve_video_record_window(
    target_extent: vk::Extent2D,
    cell_img: CleanedCellImage<'_>,
    isp_geometry: ViewfinderGeometry,
) -> Result<VideoRecordWindow, ViewfinderError> {
    let clean_cells = CleanedCellImage::cell_extent(cell_img.mosaic_extent());
    let target_cells_w = target_extent.width / 2;
    let target_cells_h = target_extent.height / 2;
    let crop_cx = ((clean_cells.width.saturating_sub(target_cells_w)) / 2) as i32;
    let crop_cy = ((clean_cells.height.saturating_sub(target_cells_h)) / 2) as i32;
    let origin = cell_img.origin_in_valid_area();
    let window = VideoRecordWindow {
        valid_area_size: isp_geometry.valid_area.size,
        output_origin_in_valid: vk::Offset2D {
            x: origin.x + crop_cx * 2,
            y: origin.y + crop_cy * 2,
        },
        cell_crop_offset: vk::Offset2D { x: crop_cx, y: crop_cy },
    };
    Ok(window)
}

/// Чистое правило [`VideoChainController::file_window_fit`]: как выход цепочки `chain` (кадр с ориентацией сенсора
/// `frame_orientation`) ложится в файл `file`, ориентация начала которого — `initial_orientation`.
fn fit_chain_window_to_file(
    chain: vk::Extent2D,
    file: vk::Extent2D,
    frame_orientation: SensorOrientation,
    initial_orientation: SensorOrientation,
) -> FileWindowFit {
    let Some(window_origin) = centered_window_origin(chain, file) else {
        return FileWindowFit::NeedsScale;
    };
    let turn = match (quarter_turns(frame_orientation) + 4 - quarter_turns(initial_orientation)) % 4 {
        0 => PlacementTurn::None,
        2 => PlacementTurn::HalfTurn,
        _ => return FileWindowFit::RelativeQuarterTurn,
    };
    FileWindowFit::Placed(EncoderPlacement { window_origin, turn })
}

/// Начало окна файла `file` в выходе цепочки `chain`, когда окно ровно по центру и лежит на целых пикселях (разница
/// размеров чётная по обеим осям, окно не больше цепочки). Иначе `None`: это уже масштаб или сдвиг на полпикселя.
fn centered_window_origin(chain: vk::Extent2D, file: vk::Extent2D) -> Option<vk::Offset2D> {
    let spare_width = chain.width.checked_sub(file.width)?;
    let spare_height = chain.height.checked_sub(file.height)?;
    if spare_width % 2 != 0 || spare_height % 2 != 0 {
        return None;
    }
    Some(vk::Offset2D {
        x: i32::try_from(spare_width / 2).ok()?,
        y: i32::try_from(spare_height / 2).ok()?,
    })
}

fn quarter_turns(orientation: SensorOrientation) -> u8 {
    match orientation {
        SensorOrientation::Degrees0 => 0,
        SensorOrientation::Degrees90 => 1,
        SensorOrientation::Degrees180 => 2,
        SensorOrientation::Degrees270 => 3,
    }
}

fn rotation_from_quarter_turns(turns: u8) -> SourceRotation {
    match turns % 4 {
        0 => SourceRotation::Identity,
        1 => SourceRotation::Rotate90Cw,
        2 => SourceRotation::Rotate180,
        _ => SourceRotation::Rotate270Cw,
    }
}

fn rotation_of(orientation: SensorOrientation) -> SourceRotation {
    rotation_from_quarter_turns(quarter_turns(orientation))
}

fn map_quality_error(error: QualityError) -> ViewfinderError {
    match error {
        QualityError::Gpu(gpu) => ViewfinderError::Gpu(gpu),
        QualityError::UnsupportedParams { what } | QualityError::InvalidConfig { what } => {
            ViewfinderError::InvalidConfig { what }
        }
        QualityError::InvalidInput { what } => ViewfinderError::InvalidGeometry { what },
        QualityError::LookLut(lut) => ViewfinderError::LookLut(lut),
        QualityError::LensShadingMap(map) => ViewfinderError::LensShadingMap(map),
        QualityError::UnsupportedOutputProfile(profile) => ViewfinderError::UnsupportedOutputProfile(profile),
        QualityError::NormalizedPlaneNotWritten => ViewfinderError::InvalidGeometry {
            what: "очищенная мозаика ещё не записана".to_owned(),
        },
    }
}

#[cfg(test)]
#[path = "video_chain_window_fit_tests.rs"]
mod window_fit_tests;
