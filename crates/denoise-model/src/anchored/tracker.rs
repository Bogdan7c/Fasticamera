//! Слежение за координатами опорной памяти (якоря): накопление целочисленного сдвига окна
//! якоря в ячейках 2×2 и вычисление прямого и обратного переносов кадра.
//!
//! # Почему сдвиг якоря строго целочисленный в ячейках 2×2
//! Когда камера смещается, окно опорной памяти сдвигается ровно на `(shift_x, shift_y)` ячеек
//! (`2·shift_x, 2·shift_y` отсчётов сенсора), чтобы центр текущего кадра всегда оставался в
//! пределах ±1 пикселя от центра окна якоря. Тогда:
//! * старая память копируется по целому индексу `(ax + shift_x, ay + shift_y)` — без интерполяции
//!   и без накопления мыла даже на панораме любой длины;
//! * новооткрытые края кадра сразу попадают внутрь буфера якоря со счётом 1;
//! * гомография `frame_to_anchor` в шейдере всегда имеет малый сдвиг у центра (максимальная
//!   точность f32).

use crate::alignment::{PlanePoint, PlaneTransform};
use crate::ledger::FoldAlignment;
use crate::plane::PlaneGeometry;

/// Наибольший допустимый разброс углов кадра относительно центра в координатах якоря (пиксели
/// плоскости) до рекомендации перевязать якорь. На 4096×3072 полудиагональ 2560 px: 128 px
/// соответствует ~2,9° крена (5 % полудиагонали), поэтому обычное дрожание рук (±0,5°…1,5°)
/// не сбрасывает накопленную память, а сильный поворот вовремя перевязывает якорь.
pub const REANCHOR_CORNER_DRIFT_PX: f64 = 128.0;

/// Относительно какого кадра задан перенос в [`crate::FrameAlignment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AlignmentReference {
    /// Перенос `текущий кадр → прошлый кадр` (попарный; в рекурсивной форме — единственный путь,
    /// в опорной — накапливается в трекере, используется на синтетике стенда насыщения).
    #[default]
    PreviousFrame,
    /// Прямой перенос `текущий кадр → кадр-якорь` (выдан модулем движения напрямую к якорю:
    /// исключает накопление дрейфа попарных шагов; путь стенда и продукта для опорной памяти).
    AnchorFrame,
}

/// Ошибка шага трекера якоря.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum AnchorTrackerError {
    #[error("гомография совмещения вырождена и необратима")]
    SingularTransform,
}

/// Геометрия одного сложения в опорной памяти.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnchorStep {
    /// На сколько ячеек 2×2 сдвинулось окно якоря относительно прошлого кадра. Старая память для
    /// новой ячейки `(ax, ay)` лежит в прошлой памяти в `(ax + shift_cells[0], ay + shift_cells[1])`.
    pub shift_cells: [i32; 2],
    /// Гомография «точка плоскости текущего кадра → точка текущего окна якоря».
    pub frame_to_anchor: PlaneTransform,
    /// Обратная гомография «точка текущего окна якоря → точка плоскости текущего кадра».
    pub anchor_to_frame: PlaneTransform,
    /// Наибольшее смещение углов кадра в текущем окне якоря (пиксели плоскости): сигнал к
    /// перевязке якоря при сильном крене/масштабе.
    pub max_corner_drift_px: f64,
}

impl AnchorStep {
    /// Нужны ли перевязка якоря из-за накопившегося поворота/искажения углов.
    pub fn needs_reanchor(&self) -> bool {
        self.max_corner_drift_px > REANCHOR_CORNER_DRIFT_PX
    }
}

/// Владелец координатной системы якоря между кадрами одной серии памяти.
#[derive(Debug, Clone)]
pub struct AnchorFrameTracker {
    /// Суммарный целочисленный сдвиг окна якоря относительно исходного кадра-якоря, в ячейках 2×2.
    origin_cells: [i32; 2],
    /// Последняя гомография «прошлый кадр → исходный кадр-якорь» (нужна для режима
    /// [`AlignmentReference::PreviousFrame`]).
    previous_to_initial_anchor: PlaneTransform,
}

impl Default for AnchorFrameTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl AnchorFrameTracker {
    /// Начальное состояние (кадр начала памяти совпадает с якорем).
    pub const fn new() -> Self {
        Self {
            origin_cells: [0, 0],
            previous_to_initial_anchor: PlaneTransform::IDENTITY,
        }
    }

    /// Сброс при начале новой памяти (кадр `Restart` становится новым якорем).
    pub fn reset(&mut self) {
        self.origin_cells = [0, 0];
        self.previous_to_initial_anchor = PlaneTransform::IDENTITY;
    }

    /// Суммарный целочисленный сдвиг окна якоря в ячейках 2×2 с начала памяти.
    pub const fn origin_cells(&self) -> [i32; 2] {
        self.origin_cells
    }

    /// Снять снимок состояния трекера для отката неотправленного кадра (бэклог № 27).
    pub fn snapshot(&self) -> Self {
        self.clone()
    }

    /// Восстановить состояние трекера из снимка после отмены сабмита на GPU.
    pub fn restore(&mut self, snapshot: Self) {
        *self = snapshot;
    }

    /// Вычислить шаг якоря для кадра с совмещением `alignment` (заданным относительно `reference`).
    ///
    /// Обновляет внутреннее состояние трекера только при успехе; при вырожденной матрице
    /// состояние не портится и возвращается [`AnchorTrackerError::SingularTransform`].
    pub fn advance(
        &mut self,
        geometry: &PlaneGeometry,
        alignment: FoldAlignment,
        reference: AlignmentReference,
    ) -> Result<AnchorStep, AnchorTrackerError> {
        let to_initial_anchor = match alignment {
            FoldAlignment::AssumedStatic => match reference {
                AlignmentReference::AnchorFrame => PlaneTransform::IDENTITY,
                AlignmentReference::PreviousFrame => self.previous_to_initial_anchor,
            },
            FoldAlignment::Motion { transform, .. } => match reference {
                AlignmentReference::AnchorFrame => transform,
                AlignmentReference::PreviousFrame => transform.then(&self.previous_to_initial_anchor),
            },
        };
        let center = PlanePoint {
            x: f64::from(geometry.width()) * 0.5,
            y: f64::from(geometry.height()) * 0.5,
        };
        let to_prev_window = to_initial_anchor.then(&PlaneTransform::translation(
            -2.0 * f64::from(self.origin_cells[0]),
            -2.0 * f64::from(self.origin_cells[1]),
        ));
        let mapped_center = to_prev_window
            .map(center)
            .ok_or(AnchorTrackerError::SingularTransform)?;
        let shift_x = ((mapped_center.x - center.x) * 0.5).round();
        let shift_y = ((mapped_center.y - center.y) * 0.5).round();
        if !(shift_x.is_finite() && shift_y.is_finite()) {
            return Err(AnchorTrackerError::SingularTransform);
        }
        let shift_cells = [shift_x as i32, shift_y as i32];
        let new_origin = [
            self.origin_cells[0].saturating_add(shift_cells[0]),
            self.origin_cells[1].saturating_add(shift_cells[1]),
        ];
        let frame_to_anchor = to_initial_anchor.then(&PlaneTransform::translation(
            -2.0 * f64::from(new_origin[0]),
            -2.0 * f64::from(new_origin[1]),
        ));
        let anchor_to_frame = frame_to_anchor.invert().ok_or(AnchorTrackerError::SingularTransform)?;
        let max_corner_drift_px = corner_drift(geometry, &frame_to_anchor)?;

        self.origin_cells = new_origin;
        self.previous_to_initial_anchor = to_initial_anchor;

        Ok(AnchorStep {
            shift_cells,
            frame_to_anchor,
            anchor_to_frame,
            max_corner_drift_px,
        })
    }

    /// Мягкая перевязка якоря (`SoftRebase`): текущий кадр становится новым якорем (`origin_cells = [0, 0]`,
    /// `previous_to_initial_anchor = I`), но возвращаемый `frame_to_anchor` отображает текущий кадр в старое
    /// окно памяти, чтобы шейдер смог перенести и сложить прежнее накопление без вспышки шума.
    pub fn rebase_onto_current_frame(
        &mut self,
        geometry: &PlaneGeometry,
        alignment: FoldAlignment,
        reference: AlignmentReference,
    ) -> Result<AnchorStep, AnchorTrackerError> {
        let to_initial_anchor = match alignment {
            FoldAlignment::AssumedStatic => match reference {
                AlignmentReference::AnchorFrame => PlaneTransform::IDENTITY,
                AlignmentReference::PreviousFrame => self.previous_to_initial_anchor,
            },
            FoldAlignment::Motion { transform, .. } => match reference {
                AlignmentReference::AnchorFrame => transform,
                AlignmentReference::PreviousFrame => transform.then(&self.previous_to_initial_anchor),
            },
        };
        let to_old_memory_window = to_initial_anchor.then(&PlaneTransform::translation(
            -2.0 * f64::from(self.origin_cells[0]),
            -2.0 * f64::from(self.origin_cells[1]),
        ));
        let inverse_old = to_old_memory_window
            .invert()
            .ok_or(AnchorTrackerError::SingularTransform)?;
        let max_corner_drift_px = corner_drift(geometry, &to_old_memory_window)?;

        self.origin_cells = [0, 0];
        self.previous_to_initial_anchor = PlaneTransform::IDENTITY;

        Ok(AnchorStep {
            shift_cells: [0, 0],
            frame_to_anchor: to_old_memory_window,
            anchor_to_frame: inverse_old,
            max_corner_drift_px,
        })
    }
}

/// Наибольшее смещение четырёх углов плоскости под действием `frame_to_anchor`.
fn corner_drift(geometry: &PlaneGeometry, frame_to_anchor: &PlaneTransform) -> Result<f64, AnchorTrackerError> {
    let w = f64::from(geometry.width());
    let h = f64::from(geometry.height());
    let corners = [
        PlanePoint { x: 0.0, y: 0.0 },
        PlanePoint { x: w, y: 0.0 },
        PlanePoint { x: 0.0, y: h },
        PlanePoint { x: w, y: h },
    ];
    let mut worst = 0.0_f64;
    for corner in corners {
        let mapped = frame_to_anchor
            .map(corner)
            .ok_or(AnchorTrackerError::SingularTransform)?;
        let dist = (mapped.x - corner.x).hypot(mapped.y - corner.y);
        if !dist.is_finite() {
            return Err(AnchorTrackerError::SingularTransform);
        }
        worst = worst.max(dist);
    }
    Ok(worst)
}
