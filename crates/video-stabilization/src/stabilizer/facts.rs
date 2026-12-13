//! Факты выходного кадра ([`StabilizationFacts`]): что стабилизатор на самом деле применил к кадру.
//!
//! Факты собираются при сборке кадра из величин, которые там уже посчитаны (поправка, автозум, сетка,
//! смещения ограничителя, окно фильтра). Для деградированного и пропущенного кадров значения честные: это
//! то, что применено (тождественная сетка, нулевая поправка), а не то, что было бы при исправном гироскопе.

use camera_contract::geometry::PixelRect;

use crate::bounds_limiter::BoundsLimiter;
use crate::rotation::UnitQuat;
use crate::trajectory::SmoothingWindowFacts;
use crate::warp_grid::WarpGrid;

/// Откуда взята сетка варпа кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridSource {
    /// Сетка решена ограничителем границ сенсора: поправка проверена на «0 чёрных пикселей».
    Solved,
    /// Запасная тождественная сетка: даже при нулевой поправке сетка выходила за сенсор (у сенсора нет
    /// запаса под этот кадр, например при сильном rolling shutter). Поворот к кадру не применён.
    FallbackIdentity,
    /// Сетка построена без решения ограничителем: кадр режима `Off` (`Passthrough`) либо кадр с дырой в
    /// гироскопе (`Degraded`). Причину говорит итог кадра.
    Unsolved,
}

/// Факты одного выходного кадра стабилизатора.
///
/// Здесь лежит только то, что уже посчитано по ходу сборки кадра или копируется из состояния. Дорогие
/// числа (запас до края, сдвиг сетки) считаются по запросу методами [`crate::StabilizedFrame`], которые
/// вызывает только журнал при включённом слое.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilizationFacts {
    /// Применённая поправка камеры (единичный кватернион). Вектор поворота — [`Self::correction_rad`]; он
    /// считается по запросу, чтобы кадр без журнала не тратил на него время.
    correction: UnitQuat,
    /// Страховочный автозум кадра (`≥ 1.0`; `1.0` — не требовался).
    pub auto_zoom: f64,
    /// Итоговый кроп кадра: режим × автозум × зум центра кадрирования (`≥ 1.0`).
    pub crop_scale: f64,
    /// Ограничитель границ сенсора изменил желаемую поправку (смещение сдвига или крена, поджатый центр
    /// кадрирования) либо у сенсора не нашлось запаса и выдана запасная тождественная сетка. Один автозум
    /// без смещений упором не считается: он виден в [`Self::auto_zoom`].
    pub clamped: bool,
    /// Признак сетки [`crate::WarpGrid::is_boundary_clamped`]: именно его считает прежний счётчик диагностики
    /// `frames_at_bounds_limit`, поэтому для сверки журнала со счётчиками берётся он. Отличается от
    /// [`Self::clamped`]: включает предел выравнивания горизонта (`Leveling` за пределом угла, зенит) и не
    /// включает запасную тождественную сетку.
    pub grid_boundary_flag: bool,
    /// Активное поле обработки кадра в пикселях буфера (`set_active_source_rect` ∩ полезная область): край,
    /// до которого меряется [`crate::StabilizedFrame::edge_margin_px`].
    pub processing_rect: PixelRect,
    /// Откуда взята сетка кадра.
    pub grid_source: GridSource,
    /// Накопленные смещения ограничителя на момент кадра: `[сдвиг x, сдвиг y, крен]`, радианы (оси камеры).
    /// Для деградированного кадра это то же состояние ограничителя, к кадру оно не применено.
    pub limiter_offsets_rad: [f64; 3],
    /// Окно фильтра траектории, которым получена поза кадра.
    pub look_ahead: SmoothingWindowFacts,
}

/// Величины, из которых собираются факты кадра.
pub(crate) struct FactsInputs<'a> {
    /// Сетка, которая уйдёт в шейдер.
    pub grid: &'a WarpGrid,
    /// Активное поле обработки в пикселях буфера (то же, по которому ограничитель держал выборку).
    pub processing_rect: PixelRect,
    /// Применённая поправка камеры (`IDENTITY`, если к кадру поворот не применялся).
    pub correction: UnitQuat,
    /// Применённый автозум.
    pub auto_zoom: f64,
    /// Признак упора (см. [`StabilizationFacts::clamped`]).
    pub clamped: bool,
    /// Откуда взята сетка.
    pub grid_source: GridSource,
    /// Ограничитель: его смещения после этого кадра.
    pub limiter: &'a BoundsLimiter,
    /// Окно фильтра траектории.
    pub look_ahead: SmoothingWindowFacts,
}

impl StabilizationFacts {
    pub(crate) fn from_applied(inputs: FactsInputs<'_>) -> Self {
        let [swing_x, swing_y] = inputs.limiter.swing_offset_rad();
        Self {
            correction: inputs.correction,
            auto_zoom: inputs.auto_zoom,
            crop_scale: f64::from(inputs.grid.effective_crop_scale()),
            clamped: inputs.clamped,
            grid_boundary_flag: inputs.grid.is_boundary_clamped(),
            processing_rect: inputs.processing_rect,
            grid_source: inputs.grid_source,
            limiter_offsets_rad: [swing_x, swing_y, inputs.limiter.roll_offset_rad()],
            look_ahead: inputs.look_ahead,
        }
    }

    /// Применённая поправка: поворот виртуальной (стабилизированной) камеры относительно настоящей в
    /// центре кадра, вектор поворота `(x, y, z)`, радианы, правая тройка, в осях **камеры**
    /// (`x` вправо, `y` вниз, `z` в сцену).
    ///
    /// Соглашение: луч выходного кадра `d_out` берётся с сенсора как `d_sensor = R(correction) · d_out`.
    /// Следствия для знака: положительный `y` сдвигает выборку вправо по буферу (`+x`), положительный `x` —
    /// вверх по буферу (`−y`), положительный `z` поворачивает содержимое буфера в кадре против часовой
    /// стрелки (как [`crate::FrameHorizonReport::applied_roll_rad`]). Нули — поправка не применялась.
    #[must_use]
    pub fn correction_rad(&self) -> [f64; 3] {
        self.correction.to_rotation_vector()
    }
}

/// Наименьший запас от узлов сетки до краёв `rect`, пиксели источника (отрицательный — за краем).
///
/// Достаточно узлов: внутри ячейки положение выборки билинейно по узлам, а расстояние до края (до
/// полуплоскости) линейно по положению, поэтому внутри ячейки оно не меньше наименьшего из узловых.
pub(crate) fn edge_margin_px(grid: &WarpGrid, rect: PixelRect) -> f64 {
    let valid = grid.valid_area();
    let (valid_left, valid_top) = (f64::from(valid.left), f64::from(valid.top));
    let (valid_width, valid_height) = (f64::from(valid.size.width), f64::from(valid.size.height));
    let (left, top) = (f64::from(rect.left), f64::from(rect.top));
    let right = left + f64::from(rect.size.width);
    let bottom = top + f64::from(rect.size.height);

    grid.sensor_uv()
        .iter()
        .map(|node| {
            let x_px = valid_left + f64::from(node[0]) * valid_width;
            let y_px = valid_top + f64::from(node[1]) * valid_height;
            (x_px - left).min(right - x_px).min(y_px - top).min(bottom - y_px)
        })
        .fold(f64::INFINITY, f64::min)
}
