//! Удержанный кадр и всё, что нужно, чтобы показать его вместо живого изображения (сессия 13).
//!
//! # Как держим кадр
//! В момент начала удержания ТЕКУЩАЯ выходная картинка ISP отцепляется от него целиком
//! (`ViewfinderIsp::detach_image`) и переходит сюда: ни копий на GPU, ни ожиданий, ни транзитного usage.
//! ISP продолжает работать с НОВОЙ картинкой (её выделит следующая запись) — скрытые кадры холодного старта
//! нового потока не трогают удержанную. Картинка в `SHADER_READ_ONLY_OPTIMAL` с видимой записью (так её
//! оставил ISP), компоновщик читает её как любое изображение видоискателя.
//!
//! # Владение и уничтожение
//! Картинку держит `CameraPipelines`, как и всё остальное, что читают кадры в полёте: `DisplayChain::release`
//! уничтожает пайплайны только после того, как цель освободила GPU. При окончании удержания картинка
//! возвращается ISP (`retire_detached_image`) и освобождается, когда завершится его следующая запись, —
//! то есть после всех чтений удержанной картинки (одна очередь, порядок записи).
//!
//! # Окно чтения
//! Содержимое картинки — левый верхний прямоугольник (ёмкость может быть больше). Удержанный кадр читается
//! через [`SourceWindow`]: его зеркало (как было при показе) и увеличение за пальцем.

use gpu_vulkan::source_window::{HorizontalMirror, SourceWindow};
use isp_vulkan::viewfinder::ViewfinderImage;

use super::video_chain::pictures::{FullPictureAge, LivePictures, PictureFrame};
use super::{CameraPipelines, FrameTarget, LOG_TARGET, ScreenContent};
use crate::viewfinder::EffectivePlacement;
use crate::vulkan_backend::camera::continuity::PictureMeta;
use camera_contract::zoom::PreviewMirror;

/// Что показать на экране для записи кадра: решение машины непрерывности, переведённое в команду.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShowFrameAs {
    /// Живое изображение ISP.
    Live,
    /// Удержанный последний кадр, увеличенный вокруг центра (≥ 1).
    Held {
        /// Увеличение.
        magnification: f32,
    },
    /// Чёрный.
    Black,
}

/// Удержанный кадр: картинка и то, что о ней известно.
pub(super) struct HeldPicture {
    pub(super) image: ViewfinderImage,
    pub(super) meta: PictureMeta,
}

/// Состояние показа, не принадлежащее ISP: зеркало живого изображения и удержанный кадр.
#[derive(Default)]
pub(super) struct ViewState {
    /// Удержанный кадр (`None` — удержания нет).
    pub(super) held: Option<HeldPicture>,
    /// Зеркало живого изображения: свойство ПОСЛЕДНЕГО записанного кадра ISP (камера кадра, `FramedCrop::mirror`).
    pub(super) live_mirror: HorizontalMirror,
    /// Окно, которым скомпонован удержанный кадр в последний раз (то же окно читает подложка стекла).
    pub(super) held_window: Option<SourceWindow>,
}

/// Отцепить живую картинку не удалось.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HoldError {
    /// У ISP нет картинки (кадров ещё не было или она уже отцеплена).
    #[error("у ISP нет изображения, которое можно удержать")]
    NoLiveImage,
}

/// Зеркало из словаря зума → горизонтальное зеркало компоновщика.
pub(in crate::vulkan_backend::camera) fn mirror_of(mirror: PreviewMirror) -> HorizontalMirror {
    match mirror {
        PreviewMirror::None => HorizontalMirror::Off,
        PreviewMirror::Horizontal => HorizontalMirror::On,
    }
}

impl CameraPipelines {
    /// ПОЛНОРАЗМЕРНОЕ живое изображение ISP (или единой видеоцепочки 16b) и его окно содержимого в
    /// `SHADER_READ_ONLY_OPTIMAL` для чтения видеокодером. Читатели прошлого полного кадра (дубль кадра, фото во время
    /// записи, главный слой PiP) называют, насколько свежим он должен быть (`age`): после прямого шага с половинным
    /// превью полноразмерная картинка может отставать, и тогда ответ `None` — читатель сам заказывал полный кадр
    /// заранее (`FullFrameNeed`), а незаказанное чтение честно считается недоступным источником.
    pub(in crate::vulkan_backend::camera) fn live_video_source(
        &self,
        age: FullPictureAge,
    ) -> Option<(gpu_vulkan::storage_image::SampledImageView, SourceWindow)> {
        if self.video_chain.has_live_frame() {
            return self.video_chain.live_full_frame_source(age);
        }
        Some((self.isp.image()?.sampled_view(), self.live_window()?))
    }

    /// Живое изображение для КАДРА ФАЙЛА размера `file_extent`: то же, что [`Self::live_video_source`], но окно
    /// подрезано по центру под пропорции файла. Когда цепочка выдаёт кадр файла целиком, пропорции равны и подрезка
    /// ничего не меняет; когда цепочка выдаёт кадр фото (QuickTake из `PHOTO`), кодер читает ровно окно `16:9`,
    /// которое экран показывает рамкой (одна формула — `video_contract::file_window_in_photo_frame`).
    pub(in crate::vulkan_backend::camera) fn live_file_frame_source(
        &self,
        file_extent: ash::vk::Extent2D,
        age: FullPictureAge,
    ) -> Option<(gpu_vulkan::storage_image::SampledImageView, SourceWindow)> {
        let (source, window) = self.live_video_source(age)?;
        Some((
            source,
            window.crop_to_aspect_fill(file_extent.width, file_extent.height),
        ))
    }

    /// Картинка «для показа» (любого размера) с окном кодера: основа размытых заполнителей и хранителя показанного кадра.
    /// Для неё полноразмерная картинка не нужна, поэтому заполнители не заказывают полный кадр.
    pub(in crate::vulkan_backend::camera) fn live_shown_frame_source(
        &self,
    ) -> Option<(gpu_vulkan::storage_image::SampledImageView, SourceWindow)> {
        if self.video_chain.has_live_frame() {
            return self.video_chain.live_shown_frame_source();
        }
        Some((self.isp.image()?.sampled_view(), self.live_window()?))
    }

    /// Что лежит в картинках единой видеоцепочки (`None` — цепочки нет).
    pub(in crate::vulkan_backend::camera) fn video_live_pictures(&self) -> Option<LivePictures> {
        self.video_chain.live_pictures()
    }

    /// Шаг видео только что записан и написал кадр `frame`: картинка «для показа» цепочки содержит именно его.
    pub(in crate::vulkan_backend::camera) fn stamp_video_display_frame(&mut self, frame: PictureFrame) {
        self.video_chain.stamp_display_frame(frame);
    }

    /// Какой кадр камеры лежит в картинке «для показа» единой видеоцепочки (`None` — цепочки нет или кадр не назван).
    pub(in crate::vulkan_backend::camera) fn video_display_frame(&self) -> Option<PictureFrame> {
        self.video_chain.live_pictures().and_then(|pictures| pictures.frame)
    }

    /// Размер превью прямых шагов активной цепочки (`None` — цепочки или прямых шагов нет).
    pub(in crate::vulkan_backend::camera) fn video_applied_preview_scale(
        &self,
    ) -> Option<isp_vulkan::video::VideoPreviewScale> {
        self.video_chain.applied_preview_scale()
    }

    /// Подходит ли выход цепочки для прямой записи кадра в файл размера `file_extent` (см. `FileWindowFit`).
    pub(in crate::vulkan_backend::camera) fn video_file_window_fit(
        &self,
        file_extent: ash::vk::Extent2D,
        frame_orientation: camera_contract::geometry::SensorOrientation,
    ) -> super::video_chain::FileWindowFit {
        self.video_chain.file_window_fit(file_extent, frame_orientation)
    }

    /// Размер картинки «для показа» единой видеоцепочки (`None` — цепочки нет, например отладочный путь 06a).
    pub(in crate::vulkan_backend::camera) fn video_display_extent(&self) -> Option<ash::vk::Extent2D> {
        self.video_chain.display_extent()
    }

    /// Записывает копию картинки «для показа» единой видеоцепочки в `destination`
    /// (см. `VideoChainController::record_display_copy_to`).
    pub(in crate::vulkan_backend::camera) fn record_video_display_copy_to(
        &mut self,
        command_buffer: ash::vk::CommandBuffer,
        destination: &gpu_vulkan::storage_image::StorageImage,
        destination_previous: gpu_vulkan::storage_image::StorageImagePreviousUse,
        destination_reader: gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage,
    ) -> Result<(), gpu_vulkan::error::GpuError> {
        self.video_chain
            .record_display_copy_to(command_buffer, destination, destination_previous, destination_reader)
    }

    /// Слой основной камеры для двухслойной композиции `Dual-Cam` на экран (`VideoFastIsp`, `ViewfinderIsp`
    /// либо удержанный последний кадр при холодном переключении линз).
    pub(in crate::vulkan_backend::camera) fn primary_display_source(
        &self,
        prefer_held: bool,
    ) -> Option<(gpu_vulkan::storage_image::SampledImageView, SourceWindow)> {
        if prefer_held && let Some(held) = self.view.held.as_ref() {
            let window = held.image.content_window().with_mirror(mirror_of(held.meta.mirror));
            return Some((held.image.sampled_view(), window));
        }
        if let Some((view, window)) = self.video_chain.live_display_source() {
            // Слой двухслойной композиции поворот показа не несёт (компоновщик PiP его отвергает): снимаем здесь, пропуск
            // `Dual-Cam` считает `compose_windowed` (см. `display_roll`).
            return Some((view, window.without_display_roll()));
        }
        Some((self.isp.image()?.sampled_view(), self.live_window()?))
    }

    /// Стартовая ориентация активной видеоцепочки (для согласованной с `tkhd` проекции PiP в файл).
    pub(in crate::vulkan_backend::camera) fn video_chain_initial_orientation(
        &self,
    ) -> Option<camera_contract::geometry::SensorOrientation> {
        self.video_chain.initial_orientation()
    }

    /// Начинает удержание: текущая выходная картинка ISP переходит в удержанный кадр. Вызывать ДО записи
    /// кадра, который иначе перезаписал бы её (кадр нового потока). Прежний удержанный кадр (быть не должно)
    /// возвращается ISP на уничтожение.
    pub fn hold_live_image(&mut self, meta: PictureMeta) -> Result<(), HoldError> {
        let image = self.isp.detach_image().ok_or(HoldError::NoLiveImage)?;
        self.release_held_picture();
        self.view.held = Some(HeldPicture { image, meta });
        Ok(())
    }

    /// Заканчивает удержание: картинка уходит на отложенное уничтожение (после следующей записи ISP).
    pub fn release_held_picture(&mut self) {
        self.view.held_window = None;
        if let Some(held) = self.view.held.take() {
            self.isp.retire_detached_image(held.image);
        }
    }

    /// Зеркало живого изображения (для подложки стекла).
    pub(super) fn view_live_mirror(&self) -> HorizontalMirror {
        self.view.live_mirror
    }

    /// Окно, которым читается живое изображение: содержимое последнего кадра + его зеркало.
    pub(super) fn live_window(&self) -> Option<SourceWindow> {
        self.isp
            .image()
            .map(|image| image.content_window().with_mirror(self.view.live_mirror))
    }

    /// Компоновка удержанного кадра с увеличением `magnification`; нет удержанного кадра или компоновка
    /// отказала — чёрный с причиной (при отсутствии кадра — без причины: это учтёт машина непрерывности).
    pub(super) fn compose_held_or_black(
        &mut self,
        frame: &FrameTarget,
        placement: EffectivePlacement,
        magnification: f32,
    ) -> ScreenContent {
        let Some(held) = self.view.held.as_ref() else {
            return self.black(frame, None);
        };
        let view = held.image.sampled_view();
        let window = match held
            .image
            .content_window()
            .with_mirror(mirror_of(held.meta.mirror))
            .with_magnification(magnification)
        {
            Ok(window) => window,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "увеличение удержанного кадра отвергнуто: без увеличения");
                held.image.content_window().with_mirror(mirror_of(held.meta.mirror))
            }
        };
        match self.compose_windowed(frame, view, window, placement) {
            Ok(destination) => {
                self.view.held_window = Some(window);
                ScreenContent::Held { destination }
            }
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "компоновка удержанного кадра не записана: чёрный кадр");
                self.black(frame, Some(error.to_string()))
            }
        }
    }

    /// Подложка стекла из удержанного кадра с тем же окном, которым он скомпонован на экран.
    pub(super) fn held_backdrop_source(&self) -> Option<gpu_vulkan::backdrop::BackdropSource> {
        let held = self.view.held.as_ref()?;
        let window = self.view.held_window?;
        // Кадр записан давно, задолго до любого читающего сабмита: номер сабмита записи 0 «в прошлом».
        let source = held
            .image
            .backdrop_source(gpu_vulkan::backdrop::SubmissionSerial(0))
            .and_then(|source| source.with_window(window))
            .inspect_err(|error| {
                tracing::error!(target: LOG_TARGET, %error, "подложка стекла из удержанного кадра не опубликована");
            })
            .ok()?;
        Some(source)
    }
}

/// Тестовые швы чтения картинок (фича `test-support`): читается ровно содержимое кадра, а не вся картинка.
#[cfg(feature = "test-support")]
impl CameraPipelines {
    /// Содержимое живого изображения ISP (`Ok(None)` — кадров ещё не было).
    pub fn read_live_picture(
        &self,
    ) -> Result<Option<crate::vulkan_backend::ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        self.isp.image().map(read_content).transpose()
    }

    /// Содержимое удержанного кадра (`Ok(None)` — удержания нет).
    pub fn read_held_picture(
        &self,
    ) -> Result<Option<crate::vulkan_backend::ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        self.view
            .held
            .as_ref()
            .map(|held| read_content(&held.image))
            .transpose()
    }

    /// Читает картинку «для показа» единого видео-ISP (полную или, при прямых шагах с половинным превью, вдвое меньшую),
    /// если она уже записана.
    pub fn read_video_output_picture(
        &self,
    ) -> Result<Option<crate::vulkan_backend::ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        self.video_chain.read_live_picture()
    }
}

/// Читает левый верхний прямоугольник содержимого картинки (картинка может быть больше — ёмкость под зум).
#[cfg(feature = "test-support")]
fn read_content(
    image: &ViewfinderImage,
) -> Result<crate::vulkan_backend::ViewfinderReadback, gpu_vulkan::error::GpuError> {
    let whole = read_whole_image(image)?;
    let (capacity, content) = (image.extent(), image.content_extent());
    let pixels = (0..content.height)
        .flat_map(|y| (0..content.width).map(move |x| (y * capacity.width + x) as usize))
        .filter_map(|index| whole.get(index).copied())
        .collect();
    Ok(crate::vulkan_backend::ViewfinderReadback {
        width: content.width,
        height: content.height,
        pixels,
    })
}

#[cfg(feature = "test-support")]
fn read_whole_image(image: &ViewfinderImage) -> Result<Vec<[f32; 4]>, gpu_vulkan::error::GpuError> {
    gpu_vulkan::kit_test_support::read_storage_image_rgba(image.storage_image(), image.current_use())
}
