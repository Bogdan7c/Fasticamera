//! Нормированная плоскость мозаики — общий формат между проходом, который её пишет, и проходом, который её читает
//! (план `denoise`, сессия 05: «разрез уровней»).
//!
//! # Что лежит в плоскости
//! `f32` на пиксель полезной области кадра, строка за строкой, ширина строки = ширина полезной области (без
//! выравнивания), отсчёт `(0, 0)` — левый верхний пиксель полезной области; цвет фильтра — по `BayerPattern`
//! параметров. Значение:
//! `min(max(raw − чёрный, 0) / (белый − чёрный) · виньетирование(отсчёт) · баланс, белый точки отсчёта)`
//! — то же, что пишет проход уровней V4 (`quality_levels_main.glsl`): виньетирование и белый точки берутся
//! В ТОЧКЕ ОТСЧЁТА (`LensShadingSampling::PerSample`), обрезка — у прежней основы по 1,0, у основ в рабочем
//! пространстве — по своему белому точки (решение 177).
//!
//! # Кто владеет
//! Буфером владеет тот, кто плоскость пишет ([`crate::quality::NormalizedPlaneFrontPass`]); читатель получает
//! [`NormalizedMosaicPlane`] — заём буфера с размером на время записи кадра. Проверку раскладки (размер буфера,
//! чётный размер) делает читатель до своих команд ([`NormalizedMosaicPlane::check_layout`]): так его ошибка
//! различима и командный буфер не тронут.

use ash::vk;
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::storage_image::StorageImage;

use crate::plane_mapping::PlaneMapping;
use crate::quality::StreamGeneration;

/// Байт на отсчёт плоскости (`f32`).
pub const NORMALIZED_PLANE_BYTES_PER_SAMPLE: u64 = 4;

/// Масштаб перевода нормированной единицы `[0..~1]` в безразмерный DN `0..1024` для ячейкового `RGBA16F`.
pub const CLEANED_CELL_DN_SCALE: f32 = 1024.0;

/// Политика нижней границы нормированной плоскости мозаики (бэклог № 2, DN87).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MosaicPlaneFloor {
    /// Отрицательные отсчёты ниже чёрного обрезаны в `0.0` (прежний проход уровней V4).
    ClampedAtZero,
    /// Знаковые значения ниже чёрного сохраняются в плоскости до демозаика (честный ноль для шумодава).
    SignedBelowBlack,
}

/// Заём нормированной плоскости мозаики: буфер и размер полезной области, которую он покрывает (см. модуль).
#[derive(Debug, Clone, Copy)]
pub struct NormalizedMosaicPlane<'a> {
    buffer: &'a DeviceBuffer,
    extent: vk::Extent2D,
}

/// Заём готового ячейкового изображения `RGBA16F` (DN в масштабе `0..1024`, один тексел = одна ячейка CFA 2×2).
#[derive(Debug, Clone, Copy)]
pub struct CleanedCellImage<'a> {
    image: &'a StorageImage,
    mosaic_extent: vk::Extent2D,
    /// Смещение левого верхнего отсчёта изображения внутри `valid_area` (пиксели мозаики, чётное `≥ 0`).
    origin_in_valid_area: vk::Offset2D,
    /// Как изображение лежит на сенсоре: `1:1` или уменьшенное `AreaBox` с точными началом и шагом.
    mapping: PlaneMapping,
}

/// Хранилище очищенной мозаики для читателя (ISP / следующий этап конвейера).
#[derive(Debug, Clone, Copy)]
pub enum CleanedMosaicStorage<'a> {
    /// Поотсчётная плоскость `f32` в нормированных единицах `[~0..white_point]`.
    FloatPlane(NormalizedMosaicPlane<'a>),
    /// Ячейковое изображение `RGBA16F` в шкале `0..1024` (`1024 == 1.0`, каналы `R, G1, G2, B`).
    CellImageDn(CleanedCellImage<'a>),
}

/// Готовая очищенная (или прошедшая передний проход) мозаика конкретного кадра потока.
#[derive(Debug, Clone, Copy)]
pub struct CleanedMosaicFrame<'a> {
    /// Носитель очищенной мозаики кадра (плоскость `f32` или ячейковое изображение `RGBA16F`).
    pub storage: CleanedMosaicStorage<'a>,
    /// Поколение потока камеры, которому принадлежит кадр.
    pub stream: StreamGeneration,
    /// Порядковый номер кадра в потоке.
    pub sequence: u64,
}

impl<'a> CleanedMosaicFrame<'a> {
    /// Конструирует кадр поверх плоскости `f32`.
    pub fn from_plane(plane: NormalizedMosaicPlane<'a>, stream: StreamGeneration, sequence: u64) -> Self {
        Self {
            storage: CleanedMosaicStorage::FloatPlane(plane),
            stream,
            sequence,
        }
    }

    /// Конструирует кадр поверх ячейкового изображения `RGBA16F`.
    pub fn from_cell_image(cell_image: CleanedCellImage<'a>, stream: StreamGeneration, sequence: u64) -> Self {
        Self {
            storage: CleanedMosaicStorage::CellImageDn(cell_image),
            stream,
            sequence,
        }
    }

    /// Возвращает `NormalizedMosaicPlane`, если кадр хранится как плоскость `f32`.
    pub fn float_plane(&self) -> Option<NormalizedMosaicPlane<'a>> {
        match self.storage {
            CleanedMosaicStorage::FloatPlane(plane) => Some(plane),
            CleanedMosaicStorage::CellImageDn(_) => None,
        }
    }

    /// Размер полезной области мозаики в отсчётах (ширина × высота, кратные 2).
    pub fn mosaic_extent(&self) -> vk::Extent2D {
        match self.storage {
            CleanedMosaicStorage::FloatPlane(plane) => plane.extent(),
            CleanedMosaicStorage::CellImageDn(cell) => cell.mosaic_extent(),
        }
    }
}

/// Единый контракт источника очищенной мозаики для ISP (видоискатель, снимок, видео):
/// состояния «плоскости нет», «ещё не готова» и «готова» различимы явно и не сводятся к `Option`.
#[derive(Debug, Clone, Copy)]
pub enum CleanedMosaic<'a> {
    /// Плоскость мозаики не выделена (передний проход/шумодав не открывали буфер).
    Absent,
    /// Буфер есть, но валидный кадр ещё не записан (или отменён после сбоя сабмита / смены потока).
    NotReady,
    /// Валидная очищенная мозаика кадра потока `stream`.
    Ready(CleanedMosaicFrame<'a>),
}

impl<'a> CleanedMosaic<'a> {
    /// Проверяет, что очищенная мозаика готова, принадлежит ожидаемому потоку `expected_stream` и имеет
    /// корректную раскладку (плоскость `f32` либо ячейковое изображение `RGBA16F`).
    pub fn resolve_storage_for_stream(
        &self,
        expected_stream: StreamGeneration,
    ) -> Result<CleanedMosaicStorage<'a>, NormalizedPlaneError> {
        match *self {
            Self::Absent => Err(NormalizedPlaneError::Absent),
            Self::NotReady => Err(NormalizedPlaneError::NotReady),
            Self::Ready(frame) => {
                if frame.stream != expected_stream {
                    return Err(NormalizedPlaneError::StreamMismatch {
                        expected: expected_stream,
                        actual: frame.stream,
                    });
                }
                match frame.storage {
                    CleanedMosaicStorage::FloatPlane(plane) => {
                        plane.check_layout()?;
                        Ok(CleanedMosaicStorage::FloatPlane(plane))
                    }
                    CleanedMosaicStorage::CellImageDn(cell) => {
                        cell.check_layout()?;
                        Ok(CleanedMosaicStorage::CellImageDn(cell))
                    }
                }
            }
        }
    }

    /// Проверяет, что очищенная мозаика готова, принадлежит `expected_stream` и хранится в плоскости `f32`.
    pub fn resolve_for_stream(
        &self,
        expected_stream: StreamGeneration,
    ) -> Result<NormalizedMosaicPlane<'a>, NormalizedPlaneError> {
        match self.resolve_storage_for_stream(expected_stream)? {
            CleanedMosaicStorage::FloatPlane(plane) => Ok(plane),
            CleanedMosaicStorage::CellImageDn(_) => Err(NormalizedPlaneError::ExpectedFloatPlane),
        }
    }
}

/// Вход мозаики для ISP: либо прямой кадр камеры (слитый путь), либо очищенная плоскость потока.
#[derive(Debug, Clone, Copy)]
pub enum IspMosaicInput<'a> {
    /// Прямой буфер кадра камеры (RAW10 / RAW16).
    Camera(&'a MosaicSource),
    /// Очищенная мозаика от переднего прохода / шумодава с проверкой принадлежности потоку.
    Cleaned {
        source: CleanedMosaic<'a>,
        expected_stream: StreamGeneration,
    },
}

/// Почему плоскость нельзя прочитать как нормированную мозаику.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NormalizedPlaneError {
    /// Плоскость мозаики отсутствует (не создана).
    #[error("очищенная мозаика отсутствует (ресурс не создан)")]
    Absent,
    /// Плоскость ещё не записана или её содержимое сброшено (смена потока / отменённый сабмит).
    #[error("очищенная мозаика ещё не готова для чтения")]
    NotReady,
    /// Плоскость принадлежит другому поколению потока (запрещено показывать чужой кадр).
    #[error("очищенная мозаика чужого потока: ожидался {expected:?}, получен {actual:?}")]
    StreamMismatch {
        /// Ожидаемое поколение потока.
        expected: StreamGeneration,
        /// Поколение потока, записанное в плоскость.
        actual: StreamGeneration,
    },
    /// Размер пустой или нечётный: плоскость обязана состоять из целых ячеек CFA 2×2.
    #[error("плоскость {width}x{height}: стороны должны быть чётными и не меньше 2 (ячейка CFA 2×2)")]
    NotCellAligned {
        /// Ширина, отсчётов.
        width: u32,
        /// Высота, отсчётов.
        height: u32,
    },
    /// Буфер не ровно ширина × высота отсчётов `f32`: раскладка «строка = ширина без выравнивания» нарушена.
    #[error("буфер плоскости {actual_bytes} байт, а {width}x{height} отсчётов f32 — это {expected_bytes} байт")]
    SizeMismatch {
        /// Ширина, отсчётов.
        width: u32,
        /// Высота, отсчётов.
        height: u32,
        /// Сколько байт должно быть.
        expected_bytes: u64,
        /// Сколько байт в буфере.
        actual_bytes: u64,
    },
    /// Плоскость покрывает не ту полезную область, что геометрия кадра читателя.
    #[error("плоскость {plane:?} не размера полезной области кадра {valid_area:?}")]
    ExtentMismatch {
        /// Размер плоскости.
        plane: vk::Extent2D,
        /// Размер полезной области кадра.
        valid_area: vk::Extent2D,
    },
    /// Ячейковое изображение `RGBA16F` имеет неподходящий размер относительно `mosaic_extent`.
    #[error("ячейковое изображение {actual_image:?}, а под мозаику нужно {expected_cells:?}")]
    CellImageExtentMismatch {
        /// Ожидаемый размер в ячейках 2×2.
        expected_cells: vk::Extent2D,
        /// Фактический размер изображения.
        actual_image: vk::Extent2D,
    },
    /// Смещение ячейкового изображения в полезной области отрицательно или нечётно.
    #[error("смещение ячейкового изображения ({x}, {y}) должно быть неотрицательным и чётным")]
    CellImageOriginInvalid {
        /// Смещение по X, отсчётов.
        x: i32,
        /// Смещение по Y, отсчётов.
        y: i32,
    },
    /// Ячейковое изображение имеет формат отличный от `R16G16B16A16_SFLOAT`.
    #[error("ячейковое изображение должно быть R16G16B16A16_SFLOAT, а передан {actual:?}")]
    CellImageFormatMismatch {
        /// Фактический формат `StorageImage`.
        actual: vk::Format,
    },
    /// Потребителю требуется плоскость `f32`, а передано ячейковое изображение `RGBA16F`.
    #[error("потребителю нужна плоскость f32, а очищенная мозаика дана в ячейковом RGBA16F")]
    ExpectedFloatPlane,
}

impl<'a> CleanedCellImage<'a> {
    /// Заём ячейкового изображения `image` для мозаики полезной области `mosaic_extent` от угла `(0, 0)`.
    pub fn new(image: &'a StorageImage, mosaic_extent: vk::Extent2D) -> Self {
        Self {
            image,
            mosaic_extent,
            origin_in_valid_area: vk::Offset2D { x: 0, y: 0 },
            mapping: PlaneMapping::Native,
        }
    }

    /// Заём ячейкового изображения с явным чётным смещением `origin_in_valid_area` внутри полезной области.
    pub fn with_origin_in_valid_area(
        image: &'a StorageImage,
        mosaic_extent: vk::Extent2D,
        origin_in_valid_area: vk::Offset2D,
    ) -> Self {
        Self {
            image,
            mosaic_extent,
            origin_in_valid_area,
            mapping: PlaneMapping::Native,
        }
    }

    /// То же изображение с точным соответствием сенсору (уменьшенная плоскость `AreaBox`): хвост ISP читает по нему, а
    /// не по смещению и размеру «виртуальной» области.
    #[must_use]
    pub fn with_plane_mapping(self, mapping: PlaneMapping) -> Self {
        Self { mapping, ..self }
    }

    /// Как изображение лежит на сенсоре.
    pub fn plane_mapping(&self) -> PlaneMapping {
        self.mapping
    }

    /// Размер покрытой мозаики в отсчётах (кратно 2).
    pub fn mosaic_extent(&self) -> vk::Extent2D {
        self.mosaic_extent
    }

    /// Смещение левого верхнего угла мозаики внутри `valid_area` (пиксели мозаики, чётное `≥ 0`).
    pub fn origin_in_valid_area(&self) -> vk::Offset2D {
        self.origin_in_valid_area
    }

    /// Ожидаемый размер изображения в ячейках `(width / 2, height / 2)`.
    pub fn cell_extent(mosaic_extent: vk::Extent2D) -> vk::Extent2D {
        vk::Extent2D {
            width: mosaic_extent.width / 2,
            height: mosaic_extent.height / 2,
        }
    }

    /// Хранилище изображения для привязки или диагностического чтения.
    pub fn image(&self) -> &'a StorageImage {
        self.image
    }

    /// Проверяет чётность размера мозаики и смещения, достаточность размера изображения и формат `RGBA16F`.
    pub fn check_layout(&self) -> Result<(), NormalizedPlaneError> {
        check_cell_image_layout(
            self.mosaic_extent,
            self.origin_in_valid_area,
            self.image.extent(),
            self.image.format().vk_format(),
        )
    }

    /// Ресурс привязки «только чтение» (`BindingKind::SampledImage`) для прохода-читателя.
    pub fn read_only_binding(&self) -> DescriptorResource {
        self.image.read_only_binding()
    }
}

/// Чистая проверка раскладки ячейкового изображения без GPU.
pub(crate) fn check_cell_image_layout(
    mosaic_extent: vk::Extent2D,
    origin_in_valid_area: vk::Offset2D,
    image_extent: vk::Extent2D,
    format: vk::Format,
) -> Result<(), NormalizedPlaneError> {
    if origin_in_valid_area.x < 0
        || origin_in_valid_area.y < 0
        || origin_in_valid_area.x % 2 != 0
        || origin_in_valid_area.y % 2 != 0
    {
        return Err(NormalizedPlaneError::CellImageOriginInvalid {
            x: origin_in_valid_area.x,
            y: origin_in_valid_area.y,
        });
    }
    let (width, height) = (mosaic_extent.width, mosaic_extent.height);
    if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(NormalizedPlaneError::NotCellAligned { width, height });
    }
    let expected_cells = CleanedCellImage::cell_extent(mosaic_extent);
    if image_extent.width < expected_cells.width || image_extent.height < expected_cells.height {
        return Err(NormalizedPlaneError::CellImageExtentMismatch {
            expected_cells,
            actual_image: image_extent,
        });
    }
    if format != vk::Format::R16G16B16A16_SFLOAT {
        return Err(NormalizedPlaneError::CellImageFormatMismatch { actual: format });
    }
    Ok(())
}

impl<'a> NormalizedMosaicPlane<'a> {
    /// Заём плоскости `buffer`, покрывающей полезную область размера `extent`. Раскладку не проверяет (это делает
    /// читатель до своих команд: [`Self::check_layout`]).
    pub fn new(buffer: &'a DeviceBuffer, extent: vk::Extent2D) -> Self {
        Self { buffer, extent }
    }

    /// Размер покрытой полезной области, отсчётов.
    pub fn extent(&self) -> vk::Extent2D {
        self.extent
    }

    /// Буфер плоскости (тесты и диагностика читают его целиком).
    pub fn buffer(&self) -> &'a DeviceBuffer {
        self.buffer
    }

    /// Сколько байт занимает плоскость размера `extent`.
    pub fn bytes_for(extent: vk::Extent2D) -> u64 {
        u64::from(extent.width) * u64::from(extent.height) * NORMALIZED_PLANE_BYTES_PER_SAMPLE
    }

    /// Проверяет раскладку: чётный непустой размер и буфер ровно под него.
    pub fn check_layout(&self) -> Result<(), NormalizedPlaneError> {
        check_plane_layout(self.extent, self.buffer.size_bytes())
    }

    /// Ресурс привязки «только чтение» для прохода-читателя.
    pub(crate) fn read_only_binding(&self) -> DescriptorResource {
        self.buffer.read_only_binding()
    }
}

/// Проверка раскладки — чистая функция (тестируется без GPU).
pub(crate) fn check_plane_layout(extent: vk::Extent2D, actual_bytes: u64) -> Result<(), NormalizedPlaneError> {
    let (width, height) = (extent.width, extent.height);
    let cell_aligned = width >= 2 && height >= 2 && width.is_multiple_of(2) && height.is_multiple_of(2);
    if !cell_aligned {
        return Err(NormalizedPlaneError::NotCellAligned { width, height });
    }
    let expected_bytes = NormalizedMosaicPlane::bytes_for(extent);
    if actual_bytes != expected_bytes {
        return Err(NormalizedPlaneError::SizeMismatch {
            width,
            height,
            expected_bytes,
            actual_bytes,
        });
    }
    Ok(())
}

/// Чистая проверка состояния источника очищенной мозаики без GPU-раскладки (для unit-тестов).
#[cfg(test)]
pub(crate) fn check_cleaned_state(
    state: Result<(StreamGeneration, vk::Extent2D, u64), NormalizedPlaneError>,
    expected_stream: StreamGeneration,
) -> Result<vk::Extent2D, NormalizedPlaneError> {
    let (actual_stream, extent, actual_bytes) = state?;
    if actual_stream != expected_stream {
        return Err(NormalizedPlaneError::StreamMismatch {
            expected: expected_stream,
            actual: actual_stream,
        });
    }
    check_plane_layout(extent, actual_bytes)?;
    Ok(extent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extent(width: u32, height: u32) -> vk::Extent2D {
        vk::Extent2D { width, height }
    }

    #[test]
    fn exact_float_plane_of_even_extent_is_accepted() {
        assert_eq!(check_plane_layout(extent(8, 4), 8 * 4 * 4), Ok(()));
    }

    #[test]
    fn odd_or_empty_extent_is_refused_before_size() {
        for (width, height) in [(7, 4), (8, 3), (0, 4), (8, 0)] {
            assert_eq!(
                check_plane_layout(extent(width, height), 1024),
                Err(NormalizedPlaneError::NotCellAligned { width, height }),
                "{width}x{height}"
            );
        }
    }

    #[test]
    fn buffer_bigger_or_smaller_than_the_plane_is_refused_with_both_sizes() {
        for actual_bytes in [8 * 4 * 4 - 4, 8 * 4 * 4 + 4] {
            assert_eq!(
                check_plane_layout(extent(8, 4), actual_bytes),
                Err(NormalizedPlaneError::SizeMismatch {
                    width: 8,
                    height: 4,
                    expected_bytes: 128,
                    actual_bytes,
                })
            );
        }
    }

    #[test]
    fn cleaned_mosaic_states_and_stream_mismatch_are_distinct() {
        assert_eq!(
            CleanedMosaic::Absent
                .resolve_for_stream(StreamGeneration(1))
                .unwrap_err(),
            NormalizedPlaneError::Absent
        );
        assert_eq!(
            CleanedMosaic::NotReady
                .resolve_for_stream(StreamGeneration(1))
                .unwrap_err(),
            NormalizedPlaneError::NotReady
        );
        assert_eq!(
            check_cleaned_state(Ok((StreamGeneration(2), extent(8, 4), 8 * 4 * 4)), StreamGeneration(3)),
            Err(NormalizedPlaneError::StreamMismatch {
                expected: StreamGeneration(3),
                actual: StreamGeneration(2),
            })
        );
        assert_eq!(
            check_cleaned_state(Ok((StreamGeneration(3), extent(8, 4), 8 * 4 * 4)), StreamGeneration(3)),
            Ok(extent(8, 4))
        );
    }

    #[test]
    fn cell_image_layout_validates_alignment_extent_and_format() {
        let zero = vk::Offset2D { x: 0, y: 0 };
        assert_eq!(
            check_cell_image_layout(extent(8, 4), zero, extent(4, 2), vk::Format::R16G16B16A16_SFLOAT),
            Ok(())
        );
        // Ёмкость больше активных ячеек допустима (резервирование при зуме).
        assert_eq!(
            check_cell_image_layout(
                extent(8, 4),
                vk::Offset2D { x: 2, y: 0 },
                extent(8, 6),
                vk::Format::R16G16B16A16_SFLOAT
            ),
            Ok(())
        );
        assert_eq!(
            check_cell_image_layout(
                extent(8, 4),
                vk::Offset2D { x: 1, y: 0 },
                extent(4, 2),
                vk::Format::R16G16B16A16_SFLOAT
            ),
            Err(NormalizedPlaneError::CellImageOriginInvalid { x: 1, y: 0 })
        );
        assert_eq!(
            check_cell_image_layout(extent(7, 4), zero, extent(3, 2), vk::Format::R16G16B16A16_SFLOAT),
            Err(NormalizedPlaneError::NotCellAligned { width: 7, height: 4 })
        );
        assert_eq!(
            check_cell_image_layout(extent(8, 4), zero, extent(3, 2), vk::Format::R16G16B16A16_SFLOAT),
            Err(NormalizedPlaneError::CellImageExtentMismatch {
                expected_cells: extent(4, 2),
                actual_image: extent(3, 2),
            })
        );
        assert_eq!(
            check_cell_image_layout(extent(8, 4), zero, extent(4, 2), vk::Format::R8G8B8A8_UNORM),
            Err(NormalizedPlaneError::CellImageFormatMismatch {
                actual: vk::Format::R8G8B8A8_UNORM,
            })
        );
    }
}
