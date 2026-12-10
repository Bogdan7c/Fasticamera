//! Кадрировка файла: сколько пикселей сенсора занимает окно «1.0×» (сессия `11a`, пакет `P1b`, часть 2).
//!
//! Окно файла по умолчанию — вписанный в сенсор прямоугольник нужного соотношения сторон (у основной камеры
//! `4096×2304` на файл `3840×2160`): весь угол обзора, но файл получается ресэмплингом `4096 → 3840` (в `1.067` раза).
//! Для `4K` на `50/60 к/с` владелец выбрал другое: окно ровно в **пиксели файла** (`3840×2160` пикселей сенсора,
//! масштаб `1:1`, без ресэмплинга; угол обзора уже на `6.25%`). Это правило не «если `fps ≥ 50`» в приложении, а тип
//! [`FramingPolicy`] у владельца формул окна: приложение лишь выбирает политику по формату записи.
//!
//! Правило выражено как нижняя граница кропа: `кроп окна = max(кроп режима, вписанная ширина / ширина файла)`
//! ([`FramingPolicy::crop_floor`]). Поэтому `Standard` (`1.08×`), `Action` (`1.18×`) и `Horizon` на основной камере
//! не меняются: их кроп уже не меньше `1.067`; меняется только режим без стабилизации (кроп `1.0` → `1.067`).

use camera_contract::geometry::{PixelRect, PixelSize};
use serde::{Deserialize, Serialize};

use crate::processing_field::{WINDOW_GUARD_CELLS, inscribed_window_px};

/// Кайма вокруг окна `1.0×` «точка в точку», ячеек `2×2` с каждой стороны (`4` ячейки = `8` px).
///
/// Измерено на GPU (`isp-vulkan/tests/video_field_equivalence`): окну `1:1` без варпа от каймы нужно только то, что
/// читает передний проход у края окна — одна ячейка (`2` px: кадр бит-в-бит равен кадру по всему сенсору при `2` px).
/// Берём `4` ячейки: запас на опорные точки пространственного шумодава (`3×3` по ячейкам) и смещение истории
/// временного шумодава у края при дрожании руки (несколько пикселей за кадр). Было `16` ячеек (`32` px): там кайма
/// ещё покрывала сдвиг окна зума к оптической оси, а при «точке в точку» окна зума зажаты внутрь окна `1.0×`.
pub const EXACT_FRAMING_GUARD_CELLS: u32 = 4;

/// Как окно «1.0×» ложится на сенсор.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FramingPolicy {
    /// Полный угол обзора: окно — вписанный в сенсор прямоугольник, файл получается ресэмплингом (умолчание).
    #[default]
    FullFieldOfView,
    /// «Точка в точку»: окно не шире файла в пикселях сенсора (угол обзора уже, ресэмплинга нет).
    SensorPixelExact,
}

impl FramingPolicy {
    /// Нижняя граница кропа окна для сенсора `valid_size` и файла `output_extent` (всегда `>= 1.0`).
    #[must_use]
    pub fn crop_floor(self, valid_size: PixelSize, output_extent: PixelSize) -> f64 {
        match self {
            Self::FullFieldOfView => 1.0,
            Self::SensorPixelExact => {
                let (inscribed_width, _) = inscribed_window_px(valid_size, output_extent);
                (inscribed_width / f64::from(output_extent.width.max(1))).max(1.0)
            }
        }
    }

    /// Кайма поля обработки вокруг окна `1.0×` без стабилизации, ячеек `2×2` с каждой стороны.
    ///
    /// При полном угле обзора окно у зума сдвигается к оптической оси, и кайма покрывает этот сдвиг
    /// ([`WINDOW_GUARD_CELLS`]). При «точке в точку» окна зума зажаты внутрь окна `1.0×`, и каймы хватает на то, что
    /// читает передний проход у края ([`EXACT_FRAMING_GUARD_CELLS`]). Сенсору, которому пикселей не хватает
    /// (фронталка), кадрировка ничего не меняет, и кайма остаётся прежней.
    #[must_use]
    pub fn unstabilized_guard_cells(self, valid_size: PixelSize, output_extent: PixelSize) -> u32 {
        if self.narrows_window(valid_size, output_extent) {
            EXACT_FRAMING_GUARD_CELLS
        } else {
            WINDOW_GUARD_CELLS
        }
    }

    /// Сужает ли политика окно на этом сенсоре (`false` для полного угла обзора и для сенсоров с нехваткой пикселей).
    #[must_use]
    pub fn narrows_window(self, valid_size: PixelSize, output_extent: PixelSize) -> bool {
        self.crop_floor(valid_size, output_extent) > 1.0 + 1e-4
    }

    /// Окно файла внутри прямоугольника кадрирования приложения `crop` (вписанный `16:9` с зумом).
    ///
    /// Окно `1.0×` — по центру полезной области, ровно [`Self::crop_floor`] раз меньше вписанного (при `4096×3072`
    /// и файле `3840×2160` это `3840×2160` пикселей сенсора, масштаб `1:1`). Окно зума — `crop` в то же число раз
    /// меньше, вокруг центра `crop` (оптическая ось), но не выходит за окно `1.0×`: поле обработки строится вокруг
    /// него. Для `FullFieldOfView` и для сенсоров, которым не хватает пикселей (фронталка), `crop` возвращается как есть.
    #[must_use]
    pub fn window_in(self, crop: PixelRect, valid_area: PixelRect, output_extent: PixelSize) -> PixelRect {
        if !self.narrows_window(valid_area.size, output_extent) {
            return crop;
        }
        let floor = self.crop_floor(valid_area.size, output_extent);
        let (inscribed_width, inscribed_height) = inscribed_window_px(valid_area.size, output_extent);
        let unit = PixelRect {
            left: valid_area.left + (((f64::from(valid_area.size.width) - inscribed_width / floor) / 2.0) as u32 & !1),
            top: valid_area.top + (((f64::from(valid_area.size.height) - inscribed_height / floor) / 2.0) as u32 & !1),
            size: PixelSize::new(
                even_round(inscribed_width / floor),
                even_round(inscribed_height / floor),
            ),
        };
        let size = PixelSize::new(
            even_round(f64::from(crop.size.width) / floor).clamp(2, unit.size.width),
            even_round(f64::from(crop.size.height) / floor).clamp(2, unit.size.height),
        );
        PixelRect {
            left: clamp_origin(crop.left, crop.size.width, size.width, unit.left, unit.size.width),
            top: clamp_origin(crop.top, crop.size.height, size.height, unit.top, unit.size.height),
            size,
        }
    }
}

/// Ближайшее чётное целое (края окна — по ячейке `2×2`).
fn even_round(value: f64) -> u32 {
    let rounded = value.round().max(0.0) as u32;
    rounded & !1
}

/// Край окна размера `len`, чей центр — центр прямоугольника кадрирования `[crop_start, crop_start + crop_len)`:
/// чётный и целиком внутри `[unit_start, unit_start + unit_len)`.
fn clamp_origin(crop_start: u32, crop_len: u32, len: u32, unit_start: u32, unit_len: u32) -> u32 {
    let center_twice = i64::from(crop_start) * 2 + i64::from(crop_len);
    let target = (center_twice - i64::from(len)) / 2;
    let max = i64::from(unit_start) + i64::from(unit_len) - i64::from(len);
    let origin = target.clamp(i64::from(unit_start), max.max(i64::from(unit_start)));
    (origin as u32) & !1
}

#[cfg(test)]
#[path = "framing_tests.rs"]
mod tests;
