//! Прямая запись compute-шейдера в картинку swapchain видеокодера (инвариант «ISP → кодер без копии»).
//!
//! Раньше последняя стадия ISP писала кадр в собственную картинку, а растровый проход переносил его в картинку
//! кодера (на 4K60 это 1,3–1,4 мс из 16,67). Здесь живут три вещи, нужные для записи без переноса:
//!
//! * [`DirectWriteSupport`] и [`judge_direct_write`] — чистое решение «можно ли просить у поверхности `STORAGE` и
//!   писать в картинку из шейдера», причина отказа — перечислением [`DirectWriteBlocker`], а не `bool`;
//! * [`EncoderDirectImage`] — одна картинка кодера, отданная под запись compute (привязка для шейдера и барьеры);
//! * [`DirectWriteRequest`] — просит ли владелец цели вообще такую возможность (переключатель замеров).
//!
//! # Инвариант владения
//! Картинка кодера принадлежит swapchain: после `vkQueuePresentKHR` ею распоряжается кодер. [`EncoderDirectImage`]
//! выдаётся только для картинки, полученной `acquire` и ещё не показанной, и ничего не умеет читать: из него нельзя
//! получить `SampledImageView`, поэтому экран, фото и заполнители не могут держать ссылку на картинку кодера.

use ash::vk;

use crate::compute::DescriptorResource;
use crate::context::GpuContext;
use crate::error::GpuError;
use crate::rgba8_image::Rgba8StorageImage;
use crate::storage_image::{StorageImage, StorageImageFormat};

/// Форматы, для которых Vulkan разрешает `imageStore` без объявленного формата при включённой
/// `shaderStorageImageWriteWithoutFormat` (список «formats without shader storage format» из спецификации,
/// сужен до форматов, которые бывают у swapchain кодера: остальные потребовали бы `FormatFeatureFlags2`).
const FORMATS_WRITABLE_WITHOUT_FORMAT: [vk::Format; 2] =
    [vk::Format::R8G8B8A8_UNORM, vk::Format::A2B10G10R10_UNORM_PACK32];

/// Просит ли владелец цели кодера прямую запись (переключатель замеров `video_path_ab.encoder_write`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DirectWriteRequest {
    /// Просить `STORAGE` у поверхности, если она, формат и устройство позволяют. Продукт.
    #[default]
    Wanted,
    /// Не просить: swapchain ровно прежний (`COLOR_ATTACHMENT`), кадр переносится растровым проходом.
    NotWanted,
}

/// Почему картинки кодера нельзя писать из compute напрямую. Порядок проверок = порядок вариантов.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectWriteBlocker {
    /// Прямая запись выключена переключателем замеров ([`DirectWriteRequest::NotWanted`]).
    NotRequested,
    /// Устройство не включило `shaderStorageImageWriteWithoutFormat`: шейдер не может писать в картинку, формат
    /// которой выбирает поверхность.
    DeviceLacksWriteWithoutFormat,
    /// Поверхность не перечисляет `STORAGE` среди поддержанных usage.
    SurfaceLacksStorageUsage,
    /// У выбранного формата нет `STORAGE_IMAGE` в format features (например, `B8G8R8A8_UNORM` — запасной формат).
    FormatLacksStorageImage(vk::Format),
    /// Формат не входит в список форматов, для которых допустима запись без формата.
    FormatNotWritableWithoutFormat(vk::Format),
}

impl DirectWriteBlocker {
    /// Короткое имя причины для журнала и отчёта (стабильное, без параметров).
    pub fn label(self) -> &'static str {
        match self {
            Self::NotRequested => "not_requested",
            Self::DeviceLacksWriteWithoutFormat => "device_lacks_write_without_format",
            Self::SurfaceLacksStorageUsage => "surface_lacks_storage_usage",
            Self::FormatLacksStorageImage(_) => "format_lacks_storage_image",
            Self::FormatNotWritableWithoutFormat(_) => "format_not_writable_without_format",
        }
    }
}

/// Итог решения о прямой записи для одной цели кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectWriteSupport {
    /// У swapchain есть `STORAGE`, формат допускает запись из шейдера без формата: ISP может писать прямо.
    Available,
    /// Прямой записи нет; кадр идёт прежним путём через собственную картинку и перенос.
    Unavailable(DirectWriteBlocker),
}

impl DirectWriteSupport {
    /// Можно ли писать в картинки этой цели из compute.
    pub fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }

    /// Причина отказа; `None` — прямая запись доступна.
    pub fn blocker(self) -> Option<DirectWriteBlocker> {
        match self {
            Self::Available => None,
            Self::Unavailable(blocker) => Some(blocker),
        }
    }
}

/// Что известно о возможностях устройства и формата до создания swapchain.
#[derive(Debug, Clone, Copy)]
pub struct DirectWriteInputs<'a> {
    /// Просит ли владелец прямую запись.
    pub request: DirectWriteRequest,
    /// Включена ли на устройстве `shaderStorageImageWriteWithoutFormat`.
    pub device_writes_without_format: bool,
    /// Форматы поверхности, у которых в format features (`OPTIMAL`) есть `STORAGE_IMAGE`.
    pub storage_image_formats: &'a [vk::Format],
}

impl DirectWriteInputs<'static> {
    /// Прямая запись не нужна: swapchain как раньше (используют тесты и вызовы без прямой записи).
    pub const NOT_REQUESTED: Self = Self {
        request: DirectWriteRequest::NotWanted,
        device_writes_without_format: false,
        storage_image_formats: &[],
    };
}

/// Решает, можно ли для `format` просить `STORAGE` и писать из compute без формата. Чистая функция: все факты
/// о GPU приходят данными, поэтому каждую причину отказа проверяет обычный тест без устройства.
pub fn judge_direct_write(
    inputs: &DirectWriteInputs<'_>,
    surface_supported_usage: vk::ImageUsageFlags,
    format: vk::Format,
) -> DirectWriteSupport {
    let blocker = if inputs.request == DirectWriteRequest::NotWanted {
        Some(DirectWriteBlocker::NotRequested)
    } else if !inputs.device_writes_without_format {
        Some(DirectWriteBlocker::DeviceLacksWriteWithoutFormat)
    } else if !surface_supported_usage.contains(vk::ImageUsageFlags::STORAGE) {
        Some(DirectWriteBlocker::SurfaceLacksStorageUsage)
    } else if !inputs.storage_image_formats.contains(&format) {
        Some(DirectWriteBlocker::FormatLacksStorageImage(format))
    } else if !FORMATS_WRITABLE_WITHOUT_FORMAT.contains(&format) {
        Some(DirectWriteBlocker::FormatNotWritableWithoutFormat(format))
    } else {
        None
    };
    blocker.map_or(DirectWriteSupport::Available, DirectWriteSupport::Unavailable)
}

/// Что происходит с раскладкой картинки после записи шейдера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterWrite {
    /// Картинка цели кодера: `GENERAL → раскладка готового кадра` этой цели (`PRESENT_SRC_KHR` у swapchain).
    ToReadyLayout(vk::ImageLayout),
    /// Offscreen-картинка стенда или теста: остаётся в `GENERAL`, читатель сам переведёт её в нужную раскладку.
    StayGeneral,
}

/// Картинка swapchain кодера, отданная под запись compute (до `vkQueuePresentKHR`).
///
/// Копируемые «голые» хэндлы: картинку и представление держит swapchain цели, а сабмит шага обязан завершиться
/// раньше разбора цели (так же, как для любой записи в картинку кодера). Читать картинку отсюда нельзя.
///
/// # Инвариант «экран не читает картинку, отданную кодеру»
/// У типа нет ни одного метода, который отдаёт `SampledImageView` (читаемое представление) или `StorageImage`:
/// единственное, что можно сделать с картинкой, — записать в неё compute-шейдером. Экран, PiP, View Assist и
/// заполнители читают только картинки, которыми владеет цепочка (`VideoOutputImage`). Попытка прочитать картинку
/// кодера не компилируется:
///
/// ```compile_fail
/// fn read_it(image: gpu_vulkan::video_encoder_target::EncoderDirectImage) {
///     let _view = image.sampled_view();
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderDirectImage {
    image: vk::Image,
    view: vk::ImageView,
    extent: vk::Extent2D,
    format: vk::Format,
    after_write: AfterWrite,
}

impl EncoderDirectImage {
    /// Собирает описание картинки цели; вызывает только цель кодера, у которой есть `STORAGE`. `ready_layout` —
    /// раскладка, в которой цель держит готовый кадр.
    pub(super) fn new(
        image: vk::Image,
        view: vk::ImageView,
        extent: vk::Extent2D,
        format: vk::Format,
        ready_layout: vk::ImageLayout,
    ) -> Self {
        Self {
            image,
            view,
            extent,
            format,
            after_write: AfterWrite::ToReadyLayout(ready_layout),
        }
    }

    /// Offscreen-замена картинки кодера для тестов и стендов: обычная `R8G8B8A8_UNORM` storage-картинка, которую
    /// после записи можно прочитать. После записи остаётся в `GENERAL` (показа нет), форматы и правила записи те же,
    /// что у swapchain `Sdr8`.
    pub fn offscreen_rgba8(image: &Rgba8StorageImage) -> Self {
        let DescriptorResource::StorageImage { view } = image.storage_binding() else {
            unreachable!("Rgba8StorageImage::storage_binding всегда отдаёт StorageImage");
        };
        Self {
            image: image.handle(),
            view,
            extent: image.extent(),
            format: vk::Format::R8G8B8A8_UNORM,
            after_write: AfterWrite::StayGeneral,
        }
    }

    /// Offscreen-замена картинки кодера для 10-битных режимов (`A2B10G10R10_UNORM`). Другой формат — отказ.
    pub fn offscreen_ten_bit(image: &StorageImage) -> Result<Self, GpuError> {
        if image.format() != StorageImageFormat::A2B10G10R10Unorm {
            return Err(GpuError::InvalidArgument {
                what: format!("offscreen-картинка кодера 10 бит: формат {:?}", image.format()),
            });
        }
        let DescriptorResource::StorageImage { view } = image.storage_binding() else {
            unreachable!("StorageImage::storage_binding всегда отдаёт StorageImage");
        };
        Ok(Self {
            image: image.image_handle(),
            view,
            extent: image.extent(),
            format: vk::Format::A2B10G10R10_UNORM_PACK32,
            after_write: AfterWrite::StayGeneral,
        })
    }

    /// Размер картинки, пиксели.
    pub fn extent(&self) -> vk::Extent2D {
        self.extent
    }

    /// Формат картинки swapchain (`R8G8B8A8_UNORM` или `A2B10G10R10_UNORM_PACK32`).
    pub fn format(&self) -> vk::Format {
        self.format
    }

    /// Привязка для шейдера: запись без чтения, раскладка `GENERAL` (её ставит
    /// [`Self::record_prepare_for_compute_write`]).
    pub fn storage_binding(&self) -> DescriptorResource {
        DescriptorResource::StorageImage { view: self.view }
    }

    /// Барьер перед записью шейдера: `UNDEFINED → GENERAL`. Прежнее содержимое не нужно (кадр пишется целиком), а
    /// ожидание семафора acquire картинки стоит на той же стадии `COMPUTE_SHADER`, поэтому и источник барьера на ней.
    pub fn record_prepare_for_compute_write(&self, context: &GpuContext, command_buffer: vk::CommandBuffer) {
        super::target::record_image_barrier(
            context.device(),
            command_buffer,
            self.image,
            vk::PipelineStageFlags2::COMPUTE_SHADER,
            vk::AccessFlags2::NONE,
            vk::PipelineStageFlags2::COMPUTE_SHADER,
            vk::AccessFlags2::SHADER_STORAGE_WRITE,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::GENERAL,
        );
    }

    /// Барьер после записи шейдера: `GENERAL → раскладка готового кадра` (у swapchain — `PRESENT_SRC_KHR`, видимость
    /// записи для потребителя обеспечивает сигнал семафора `render_finished`, как после растрового прохода; у своих
    /// картинок её дают барьеры тех, кто читает). У offscreen-замены барьера нет: она остаётся в `GENERAL`.
    pub fn record_finish_compute_write(&self, context: &GpuContext, command_buffer: vk::CommandBuffer) {
        let AfterWrite::ToReadyLayout(ready_layout) = self.after_write else {
            return;
        };
        super::target::record_image_barrier(
            context.device(),
            command_buffer,
            self.image,
            vk::PipelineStageFlags2::COMPUTE_SHADER,
            vk::AccessFlags2::SHADER_STORAGE_WRITE,
            super::target::PRESENT_TRANSITION_DST_STAGE,
            vk::AccessFlags2::NONE,
            vk::ImageLayout::GENERAL,
            ready_layout,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RGBA8: vk::Format = vk::Format::R8G8B8A8_UNORM;
    const RGB10: vk::Format = vk::Format::A2B10G10R10_UNORM_PACK32;
    const BGRA8: vk::Format = vk::Format::B8G8R8A8_UNORM;
    const WITH_STORAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
        vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw() | vk::ImageUsageFlags::STORAGE.as_raw(),
    );

    fn wanted<'a>(storage_formats: &'a [vk::Format]) -> DirectWriteInputs<'a> {
        DirectWriteInputs {
            request: DirectWriteRequest::Wanted,
            device_writes_without_format: true,
            storage_image_formats: storage_formats,
        }
    }

    #[test]
    fn both_phone_formats_with_storage_everywhere_are_available() {
        for format in [RGBA8, RGB10] {
            assert_eq!(
                judge_direct_write(&wanted(&[RGBA8, RGB10]), WITH_STORAGE, format),
                DirectWriteSupport::Available,
                "{format:?}"
            );
        }
    }

    #[test]
    fn every_blocker_is_reported_with_its_own_reason() {
        let storage_formats = [RGBA8, RGB10];
        let not_wanted = DirectWriteInputs {
            request: DirectWriteRequest::NotWanted,
            ..wanted(&storage_formats)
        };
        let no_feature = DirectWriteInputs {
            device_writes_without_format: false,
            ..wanted(&storage_formats)
        };
        let cases = [
            (
                judge_direct_write(&not_wanted, WITH_STORAGE, RGB10),
                DirectWriteBlocker::NotRequested,
            ),
            (
                judge_direct_write(&no_feature, WITH_STORAGE, RGB10),
                DirectWriteBlocker::DeviceLacksWriteWithoutFormat,
            ),
            (
                judge_direct_write(&wanted(&storage_formats), vk::ImageUsageFlags::COLOR_ATTACHMENT, RGB10),
                DirectWriteBlocker::SurfaceLacksStorageUsage,
            ),
            (
                judge_direct_write(&wanted(&storage_formats), WITH_STORAGE, BGRA8),
                DirectWriteBlocker::FormatLacksStorageImage(BGRA8),
            ),
            (
                judge_direct_write(&wanted(&[RGBA8, RGB10, BGRA8]), WITH_STORAGE, BGRA8),
                DirectWriteBlocker::FormatNotWritableWithoutFormat(BGRA8),
            ),
        ];
        for (verdict, expected) in cases {
            assert_eq!(verdict.blocker(), Some(expected));
            assert!(!verdict.is_available());
        }
    }

    #[test]
    fn the_not_requested_constant_never_allows_direct_writes() {
        let verdict = judge_direct_write(&DirectWriteInputs::NOT_REQUESTED, WITH_STORAGE, RGB10);
        assert_eq!(verdict.blocker(), Some(DirectWriteBlocker::NotRequested));
    }

    #[test]
    fn blocker_labels_are_distinct_for_the_journal() {
        let labels = [
            DirectWriteBlocker::NotRequested,
            DirectWriteBlocker::DeviceLacksWriteWithoutFormat,
            DirectWriteBlocker::SurfaceLacksStorageUsage,
            DirectWriteBlocker::FormatLacksStorageImage(BGRA8),
            DirectWriteBlocker::FormatNotWritableWithoutFormat(BGRA8),
        ]
        .map(DirectWriteBlocker::label);
        for (index, label) in labels.iter().enumerate() {
            assert!(!labels[..index].contains(label), "повтор метки {label}");
        }
    }
}
