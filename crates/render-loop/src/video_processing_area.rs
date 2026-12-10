//! Область обработки видео цепочки: единственное место, где режим стабилизации и кадр файла превращаются в
//! поле сенсора, план сетки переднего прохода / шумодава и границы окна стабилизатора (сессия `11a`, пакет `P1`).
//!
//! Формулы поля живут у владельца стабилизации (`video-stabilization::processing_field`); тут они только
//! соединяются с политикой сетки `isp-vulkan` ([`PreviewResolutionPolicy::VideoField`]). Модуль публичный, чтобы
//! стенд цены мерил ту же политику, что и поток рендера, а не свою копию (см. `saturation_bench`).

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use isp_vulkan::viewfinder::{PreviewGridPlan, PreviewResolutionPolicy, ViewfinderError};
use video_stabilization::{ProcessingField, ProcessingFieldRequest};

/// Область обработки видеоцепочки: какой режим стабилизации задаёт поле, каков кадр цепочки и сколько запаса
/// сверх поля режима просит проба (в продукте запаса нет).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoProcessingArea {
    /// Режим стабилизации, который задаёт поле.
    pub request: ProcessingFieldRequest,
    /// Размер кадра цепочки: файл (`VIDEO`) или кадр фото (`QuickTake`).
    pub chain_extent: vk::Extent2D,
    /// Дополнительный запас ячеек `2×2` с каждой стороны поля режима (ручка пробы; продукту `(0, 0)`).
    pub extra_margin_cells: (u32, u32),
}

impl VideoProcessingArea {
    /// Поле обработки для полезной области камеры размера `valid_size` (центрированное, в пикселях сенсора).
    ///
    /// Поле зависит от режима стабилизации, размера кадра цепочки и сенсора — но НЕ от цифрового зума: зум — это
    /// окно внутри поля, поэтому шаги зума не меняют план и не пересоздают шумодав, а окно при `1.0×` и `1.05×`
    /// лежит в одном и том же поле (скачка угла обзора нет). Смена объектива (другой `valid_size`) даёт другое поле.
    #[must_use]
    pub fn field(self, valid_size: PixelSize) -> ProcessingField {
        let chain_size = PixelSize::new(self.chain_extent.width, self.chain_extent.height);
        let field = self.request.resolve(valid_size, chain_size).unwrap_or_else(|error| {
            // Дефект запроса, а не сенсора: безопасный выход — обработать всю область (как до пакета P1), но не молча.
            tracing::error!(
                target: "render_loop::video_processing_area",
                %error,
                "запрос поля обработки не разрешён: обрабатывается вся область"
            );
            ProcessingField::whole_area(valid_size, chain_size)
        });
        field.grown_by_cells(self.extra_margin_cells, valid_size)
    }

    /// Политика разрешения сетки переднего прохода / шумодава для полезной области размера `valid_size`.
    #[must_use]
    pub fn policy(self, valid_size: PixelSize) -> PreviewResolutionPolicy {
        let field = self.field(valid_size);
        PreviewResolutionPolicy::VideoField {
            target_extent: self.chain_extent,
            field_size: field.size(),
            window_width_px: field.window_width_px(),
        }
    }

    /// План сетки переднего прохода / шумодава для камеры с полезной областью `valid_area`.
    ///
    /// Его читают и шаг рисования кадра, и стабилизатор (граница окна — прочитанная область плана), поэтому окно
    /// стабилизатора не может выйти за данные, которые шумодав на самом деле обработал.
    ///
    /// # Errors
    /// Ошибка геометрии, если поле не помещается в область (дефект входов, а не сенсора).
    pub fn plan(
        self,
        valid_area: PixelRect,
        sensor_orientation: SensorOrientation,
    ) -> Result<PreviewGridPlan, ViewfinderError> {
        PreviewGridPlan::resolve(
            valid_area,
            &ViewfinderCrop::FULL_SENSOR,
            sensor_orientation,
            self.policy(valid_area.size),
        )
    }
}

#[cfg(test)]
#[path = "video_processing_area_tests.rs"]
mod tests;
