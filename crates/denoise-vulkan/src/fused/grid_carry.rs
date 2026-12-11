//! Перенос временной памяти шумодава в новую сетку превью (сессия `11a`, пакет `P1c`).
//!
//! # Зачем
//! Видеоцепочка в `1080p/720p` меняет план чтения сетки по зуму (широкий ↔ чёткий): другое окно сенсора и другой
//! шаг чтения. Прежнее правило «сетка сменилась — память сбросить» (`MemoryResetCause::ModeChanged`) возвращает в
//! файл шум первого кадра на десятки кадров. Если вызывающий разрешил ([`GridChangePolicy::CarryHistory`]), память
//! не сбрасывается: на кадре смены её вес и значения переезжают в новую сетку тем же шагом `SoftRebase`, что и при
//! крене якоря — по известному аффинному соответствию «плоскость новой сетки → плоскость прежней».
//!
//! # Чем владеет модуль
//! Чистой геометрией: где лежала сетка ([`GridPlacement`]), можно ли переносить ([`resolve_grid_change`]) и каким
//! переносом ([`GridCarry`]). Исполняет перенос `FusedDenoiser` (`raw_path`): учёт памяти, трекер якоря и шейдер.
//!
//! # Чего модуль НЕ делает
//! Не знает о движении камеры между кадрами: на кадре смены перенос чисто геометрический (сдвиг камеры за один
//! интервал кадра — доли пикселя; расхождение гасит пикселная проверка по модели шума в шейдере). Решение «когда
//! менять план» — не здесь, а у владельца планов (`render-loop::video_zoom_plan`).

use ash::vk;
use camera_contract::geometry::PixelRect;
use camera_motion::PixelDistance;
use denoise_model::anchored::{AlignmentReference, MAX_ENCODABLE_COUNT};
use denoise_model::{FrameAlignment, PlaneTransform};
use isp_vulkan::viewfinder::PreviewGridPlan;

use crate::frame::TemporalFrameFacts;

/// Наименьшая доля МЕНЬШЕЙ из двух сеток (по площади окна сенсора), которая обязана лежать внутри другой: иначе
/// переносить нечего (память почти вся пришлась бы мимо), и честнее начать заново. Меньшая — потому что при переходе
/// чёткий → широкий новая сетка шире прежней, и память есть лишь в её середине (края начнутся с одного кадра), а
/// показанное окно зума лежит внутри обеих сеток.
const MIN_OVERLAP_FRACTION: f64 = 0.5;
/// Наибольшее изменение шага чтения (в разах, в обе стороны), которое ещё считается «тем же кадром, другой сеткой».
const MAX_STEP_RATIO: f64 = 4.0;

/// Сколько кадров накопления переживает перенос памяти (верхняя граница счётчика «сколько сложилось»).
///
/// Перенесённая память мягче новых кадров: она прочитана прежней сеткой. Малый предел возвращает чёткость быстрее,
/// большой — дольше удерживает низкий шум; выбор — владельца плана ([`GridChangePolicy::CarryHistory`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CarriedFrames(f32);

impl CarriedFrames {
    /// Предел мягкой перевязки якоря при крене (`SoftRebase` по дрейфу углов): прежнее поведение шейдера.
    pub const SOFT_REBASE: Self = Self(4.0);

    /// Предел в кадрах; `None`, если число не конечно, меньше одного кадра или не кодируется картой накопления.
    #[must_use]
    pub fn new(frames: f32) -> Option<Self> {
        (frames.is_finite() && (1.0..=MAX_ENCODABLE_COUNT).contains(&frames)).then_some(Self(frames))
    }

    /// Предел в кадрах.
    #[must_use]
    pub const fn frames(self) -> f32 {
        self.0
    }
}

/// Что делать с временной памятью, когда сетка превью сменилась между кадрами.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum GridChangePolicy {
    /// Начать память заново (`ModeChanged`): так живёт видоискатель, у которого сетка меняется вместе с кадрированием.
    #[default]
    RestartMemory,
    /// Перенести память в новую сетку; вес накопления не больше `carried`. Если перенос невозможен (сетки почти не
    /// пересекаются, шаг изменился слишком сильно) — память начинается заново, как при [`Self::RestartMemory`].
    CarryHistory {
        /// Предел веса накопления перенесённой памяти.
        carried: CarriedFrames,
    },
}

/// Где сетка лежит на сенсоре: ключ «та же ли сетка» и всё, что нужно для перевода плоскость ↔ сенсор.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GridPlacement {
    /// Читаемое окно сенсора, пиксели буфера.
    pub source_crop: PixelRect,
    /// Размер сетки в ячейках `2×2`.
    pub output_cells: vk::Extent2D,
    /// Пикселей сенсора на пиксель плоскости по осям `(X, Y)`.
    pub sensor_px_per_plane_px: (f64, f64),
}

impl GridPlacement {
    /// Расположение сетки по плану чтения.
    pub(crate) fn of_plan(plan: &PreviewGridPlan) -> Self {
        Self {
            source_crop: plan.source_crop,
            output_cells: plan.output_cells,
            sensor_px_per_plane_px: plan.sensor_px_per_plane_px(),
        }
    }

    /// Какую долю площади МЕНЬШЕГО из окон сенсора (`self` и `other`) занимает их пересечение.
    fn overlap_fraction_of_smaller(&self, other: &Self) -> f64 {
        let span = |rect: PixelRect| {
            (
                f64::from(rect.left),
                f64::from(rect.left) + f64::from(rect.size.width),
                f64::from(rect.top),
                f64::from(rect.top) + f64::from(rect.size.height),
            )
        };
        let (left, right, top, bottom) = span(self.source_crop);
        let (other_left, other_right, other_top, other_bottom) = span(other.source_crop);
        let width = (right.min(other_right) - left.max(other_left)).max(0.0);
        let height = (bottom.min(other_bottom) - top.max(other_top)).max(0.0);
        let own_area = (right - left) * (bottom - top);
        let other_area = (other_right - other_left) * (other_bottom - other_top);
        let smaller_area = own_area.min(other_area);
        if smaller_area > 0.0 {
            width * height / smaller_area
        } else {
            0.0
        }
    }
}

/// Перенос памяти для одного кадра: как точка плоскости новой сетки ложится в плоскость прежней.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GridCarry {
    /// Точка плоскости новой сетки → где она в плоскости прежней сетки.
    pub new_to_previous: PlaneTransform,
    /// Размер прежней сетки в ячейках: за его пределами в памяти ничего нет.
    pub previous_cells: (u32, u32),
    /// Предел веса накопления перенесённой памяти.
    pub carried: CarriedFrames,
}

impl GridCarry {
    /// Факты кадра смены сетки: совмещение с памятью — чисто геометрический перенос «новая сетка → прежняя», заданный
    /// относительно ПРЕДЫДУЩЕГО кадра (трекер якоря сам доведёт его до окна опорной памяти).
    ///
    /// Ожидаемая ошибка переноса нулевая по построению: геометрия сеток известна точно, а сдвиг камеры за один
    /// интервал кадра не оценивается (см. «чего модуль не делает»).
    pub(crate) fn align_facts(&self, facts: TemporalFrameFacts) -> TemporalFrameFacts {
        TemporalFrameFacts {
            alignment: FrameAlignment::Aligned {
                transform: self.new_to_previous,
                expected_error: PixelDistance(0.0),
            },
            alignment_reference: AlignmentReference::PreviousFrame,
            ..facts
        }
    }
}

/// Что делать на этом кадре с памятью из-за смены сетки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum GridChangeAction {
    /// Сетка та же (или памяти ещё не было): ничего.
    Unchanged,
    /// Память начать заново (`ModeChanged`).
    RestartMemory,
    /// Память перенести в новую сетку.
    Carry(GridCarry),
}

/// Решение по смене сетки между прошлым записанным кадром (`previous`) и текущим (`current`).
///
/// `has_written_ever` — писал ли шумодав хоть один кадр: смена «сетки» до первого кадра памяти не рушит.
pub(crate) fn resolve_grid_change(
    policy: GridChangePolicy,
    previous: Option<&GridPlacement>,
    current: Option<&GridPlacement>,
    has_written_ever: bool,
) -> GridChangeAction {
    if previous == current || !has_written_ever {
        return GridChangeAction::Unchanged;
    }
    let GridChangePolicy::CarryHistory { carried } = policy else {
        return GridChangeAction::RestartMemory;
    };
    // Перенос возможен между двумя сетками превью; если одной из них нет (полный кадр без сетки) — как раньше.
    let (Some(previous), Some(current)) = (previous, current) else {
        return GridChangeAction::RestartMemory;
    };
    match new_to_previous(previous, current) {
        Some(new_to_previous) => GridChangeAction::Carry(GridCarry {
            new_to_previous,
            previous_cells: (previous.output_cells.width, previous.output_cells.height),
            carried,
        }),
        None => GridChangeAction::RestartMemory,
    }
}

/// Аффинное соответствие «плоскость новой сетки → плоскость прежней» через координаты сенсора:
/// `xb = sx_new · xp_new + left_new` и `xp_old = (xb − left_old) / sx_old` (то же по `Y`). `None` — переносить нельзя:
/// окна почти не пересекаются или шаг чтения изменился больше, чем в [`MAX_STEP_RATIO`] раз.
fn new_to_previous(previous: &GridPlacement, current: &GridPlacement) -> Option<PlaneTransform> {
    if current.overlap_fraction_of_smaller(previous) < MIN_OVERLAP_FRACTION {
        return None;
    }
    let (previous_x, previous_y) = previous.sensor_px_per_plane_px;
    let (current_x, current_y) = current.sensor_px_per_plane_px;
    let (scale_x, scale_y) = (current_x / previous_x, current_y / previous_y);
    let within_ratio = |scale: f64| scale.is_finite() && (1.0 / MAX_STEP_RATIO..=MAX_STEP_RATIO).contains(&scale);
    if !(within_ratio(scale_x) && within_ratio(scale_y)) {
        return None;
    }
    let shift_x = (f64::from(current.source_crop.left) - f64::from(previous.source_crop.left)) / previous_x;
    let shift_y = (f64::from(current.source_crop.top) - f64::from(previous.source_crop.top)) / previous_y;
    Some(PlaneTransform::from_matrix([
        [scale_x, 0.0, shift_x],
        [0.0, scale_y, shift_y],
        [0.0, 0.0, 1.0],
    ]))
}

#[cfg(test)]
#[path = "grid_carry_tests.rs"]
mod tests;
