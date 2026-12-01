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

/// Байт на отсчёт плоскости (`f32`).
pub const NORMALIZED_PLANE_BYTES_PER_SAMPLE: u64 = 4;

/// Заём нормированной плоскости мозаики: буфер и размер полезной области, которую он покрывает (см. модуль).
#[derive(Debug, Clone, Copy)]
pub struct NormalizedMosaicPlane<'a> {
    buffer: &'a DeviceBuffer,
    extent: vk::Extent2D,
}

/// Почему плоскость нельзя прочитать как нормированную мозаику.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NormalizedPlaneError {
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
}
