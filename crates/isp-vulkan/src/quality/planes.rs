//! Плоскости f32 качественного демозаика: семь device-local буферов размера полезной области.
//!
//! # Почему отдельные буферы и почему семь
//! * Дескриптор storage-буфера видит не больше `maxStorageBufferRange` (128 МиБ на Adreno 740), а плоскость
//!   f32 кадра 4096×2304 — 36 МиБ: многоканальные данные в одном буфере не поместятся, поэтому одна
//!   плоскость = один буфер.
//! * Буферы переиспользуются по времени жизни данных (проходы идут строго по порядку, между ними —
//!   глобальный барьер). Без переиспользования понадобилось бы 17 плоскостей (~640 МиБ на 4K):
//!
//! | слот | проходы 0–2 | 3–4 | 5–7 |
//! |------|-------------|-----|-----|
//! | `Mosaic`           | мозаика (0→4)         |                   | уточнённый G (5→выход) |
//! | `ScratchHorizontal`| G_H (1→2)             | R в зелёных (3→4) | уточнённый R (6→7)     |
//! | `ScratchVertical`  | G_V (1→2)             | B в зелёных (3→4) | уточнённый B (6→7)     |
//! | `Green`            | выбранный G (2→5)     |                   |                        |
//! | `Direction`        | решение H/V (2→7)     |                   |                        |
//! | `Red`              | D_H (2а→2б)           | R (4→6)           | итоговый R (7→выход)   |
//! | `Blue`             | D_V (2а→2б)           | B (4→6)           | итоговый B (7→выход)   |
//!
//! Итог демозаика (линейный RGB камеры) — `Red`, `Mosaic`, `Blue` ([`QualityPlanes::linear_rgb`]).
//!
//! # Плоскости стадии «чтение соседей» (шов V4, `mosaic_stage.rs`)
//! До прохода 1 Menon в кадре занята только `Mosaic`: остальные шесть плоскостей Menon сначала пишет, а не
//! читает. Поэтому в режиме «чтение соседей» уровни пишут в `ScratchHorizontal` (вход стадии), стадии
//! одалживается `ScratchVertical` (черновик), а итог стадии ложится в `Mosaic`
//! ([`QualityPlanes::neighbour_stage_planes`]). Проход 1 Menon затем переписывает обе одолженные плоскости целиком.

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::error::GpuError;

use super::error::QualityError;
use super::mosaic_stage::NeighbourPlanes;

/// Слот плоскости (см. таблицу в документации модуля).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaneSlot {
    Mosaic,
    ScratchHorizontal,
    ScratchVertical,
    Green,
    Direction,
    Red,
    Blue,
}

impl PlaneSlot {
    const COUNT: usize = 7;

    fn index(self) -> usize {
        match self {
            Self::Mosaic => 0,
            Self::ScratchHorizontal => 1,
            Self::ScratchVertical => 2,
            Self::Green => 3,
            Self::Direction => 4,
            Self::Red => 5,
            Self::Blue => 6,
        }
    }
}

/// Три плоскости линейного RGB (вход шумодава и выходного прохода).
#[derive(Debug, Clone, Copy)]
pub struct LinearRgbPlanes<'a> {
    /// Красный.
    pub red: &'a DeviceBuffer,
    /// Зелёный.
    pub green: &'a DeviceBuffer,
    /// Синий.
    pub blue: &'a DeviceBuffer,
}

/// Байт на отсчёт плоскости (f32).
const BYTES_PER_SAMPLE: u64 = 4;

/// Размер плоскости в байтах; проверяет, что полезная область чётная и не меньше 2×2.
pub(crate) fn plane_bytes(extent: vk::Extent2D) -> Result<u64, QualityError> {
    let vk::Extent2D { width, height } = extent;
    if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(QualityError::InvalidInput {
            what: format!("размер плоскостей {width}x{height}: нужен чётный и не меньше 2x2 (ячейка CFA)"),
        });
    }
    Ok(u64::from(width) * u64::from(height) * BYTES_PER_SAMPLE)
}

/// Набор плоскостей качественного стенда: до семи буферов (для Menon — все 7, для однопроходных в отдельные
/// плоскости — 4 [Mosaic, Red, Green, Blue], для слитого вывода — 1 [Mosaic]).
pub struct QualityPlanes {
    mosaic: DeviceBuffer,
    buffers: [Option<DeviceBuffer>; PlaneSlot::COUNT],
    extent: vk::Extent2D,
    /// Для однопроходного демозаика зелёный канал лежит в `PlaneSlot::Green`, для Menon — в `Mosaic`.
    separate_green: bool,
}

impl std::fmt::Debug for QualityPlanes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "QualityPlanes({}x{})", self.extent.width, self.extent.height)
    }
}

impl QualityPlanes {
    /// Вход стадии «чтение соседей» (сюда пишут уровни в этом режиме): свободна до прохода 1 Menon.
    pub(crate) const NEIGHBOUR_STAGE_INPUT: PlaneSlot = PlaneSlot::ScratchHorizontal;
    /// Черновик стадии «чтение соседей»: свободна до прохода 1 Menon.
    pub(crate) const NEIGHBOUR_STAGE_SCRATCH: PlaneSlot = PlaneSlot::ScratchVertical;

    fn allocate_slots(
        context: &GpuContext,
        extent: vk::Extent2D,
        extra_slots: &[PlaneSlot],
        separate_green: bool,
    ) -> Result<Self, QualityError> {
        let bytes = plane_bytes(extent)?;
        let mosaic = DeviceBuffer::new(context, bytes)?;
        let mut buffers: [Option<DeviceBuffer>; PlaneSlot::COUNT] = std::array::from_fn(|_| None);
        for &slot in extra_slots {
            if slot != PlaneSlot::Mosaic {
                buffers[slot.index()] = Some(DeviceBuffer::new(context, bytes)?);
            }
        }
        Ok(Self {
            mosaic,
            buffers,
            extent,
            separate_green,
        })
    }

    /// Создаёт все семь плоскостей (для Menon 2007 и проб).
    pub fn new(context: &GpuContext, extent: vk::Extent2D) -> Result<Self, QualityError> {
        Self::allocate_slots(
            context,
            extent,
            &[
                PlaneSlot::ScratchHorizontal,
                PlaneSlot::ScratchVertical,
                PlaneSlot::Green,
                PlaneSlot::Direction,
                PlaneSlot::Red,
                PlaneSlot::Blue,
            ],
            false,
        )
    }

    /// Четыре плоскости для однопроходного демозаика с раздельным выходом (Mosaic + Red/Green/Blue).
    pub(crate) fn new_single_pass_separate(context: &GpuContext, extent: vk::Extent2D) -> Result<Self, QualityError> {
        Self::allocate_slots(
            context,
            extent,
            &[PlaneSlot::Green, PlaneSlot::Red, PlaneSlot::Blue],
            true,
        )
    }

    /// Одна плоскость мозаики для слитого «демозаик + выход» (экономия 6 плоскостей = 216 МиБ на 4K).
    pub(crate) fn new_fused_only(context: &GpuContext, extent: vk::Extent2D) -> Result<Self, QualityError> {
        Self::allocate_slots(context, extent, &[], true)
    }

    /// Довыделяет рабочие плоскости стадии «чтение соседей» (`ScratchHorizontal`, `ScratchVertical`), если
    /// стадия подана поверх минимального набора плоскостей.
    pub(crate) fn ensure_neighbour_scratch(&mut self, context: &GpuContext) -> Result<(), QualityError> {
        let bytes = plane_bytes(self.extent)?;
        for slot in [Self::NEIGHBOUR_STAGE_INPUT, Self::NEIGHBOUR_STAGE_SCRATCH] {
            if self.buffers[slot.index()].is_none() {
                self.buffers[slot.index()] = Some(DeviceBuffer::new(context, bytes)?);
            }
        }
        Ok(())
    }

    /// Байт памяти GPU всех выделенных плоскостей (учёт памяти стенда насыщения, `saturation::memory`).
    pub fn gpu_bytes(&self) -> u64 {
        self.mosaic.size_bytes() + self.buffers.iter().flatten().map(DeviceBuffer::size_bytes).sum::<u64>()
    }

    /// Размер плоскостей, пиксели.
    pub fn extent(&self) -> vk::Extent2D {
        self.extent
    }

    /// Плоскость мозаики (вход демозаика; тесты загружают её напрямую).
    pub fn mosaic(&self) -> &DeviceBuffer {
        &self.mosaic
    }

    /// Итог демозаика: линейный RGB камеры (действителен после завершения демозаика и до следующего кадра).
    pub fn linear_rgb(&self) -> Result<LinearRgbPlanes<'_>, GpuError> {
        let green = if self.separate_green {
            PlaneSlot::Green
        } else {
            PlaneSlot::Mosaic
        };
        Ok(LinearRgbPlanes {
            red: self.plane(PlaneSlot::Red)?,
            green: self.plane(green)?,
            blue: self.plane(PlaneSlot::Blue)?,
        })
    }

    /// Плоскости, одолженные стадии «чтение соседей» на время её прохода (см. документацию модуля).
    pub(crate) fn neighbour_stage_planes(&self) -> Result<NeighbourPlanes<'_>, GpuError> {
        Ok(NeighbourPlanes {
            input: self.plane(Self::NEIGHBOUR_STAGE_INPUT)?,
            scratch: self.plane(Self::NEIGHBOUR_STAGE_SCRATCH)?,
            output: &self.mosaic,
        })
    }

    pub(crate) fn plane(&self, slot: PlaneSlot) -> Result<&DeviceBuffer, GpuError> {
        if slot == PlaneSlot::Mosaic {
            return Ok(&self.mosaic);
        }
        self.buffers[slot.index()]
            .as_ref()
            .ok_or_else(|| GpuError::InvalidState {
                what: format!("плоскость {slot:?} не выделена выбранной схемой конвейера"),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plane_size_requires_even_extent_of_at_least_two() {
        assert_eq!(
            plane_bytes(vk::Extent2D {
                width: 4096,
                height: 2304
            })
            .unwrap(),
            37_748_736
        );
        for (width, height) in [(1, 2), (2, 1), (3, 4), (4, 5), (0, 0)] {
            assert!(plane_bytes(vk::Extent2D { width, height }).is_err(), "{width}x{height}");
        }
    }
}
