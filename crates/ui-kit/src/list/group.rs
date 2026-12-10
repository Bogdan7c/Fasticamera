//! Группа списка: раскладка + механика всех её строк.
//!
//! Группа владеет рамками и подсветкой строк; значения (состояние переключателей, выбранный вариант) — у
//! экрана. Касания в строки направляет экран: на каждую строку — свой узел с `Press` (рамки отдаёт
//! [`ListGroup::row_frames`]) или общий узел и [`ListGroup::row_index_at`].

use ui_core::geometry::{Point, Rect, Vector};
use ui_core::gesture::{GestureData, GestureState};
use ui_core::time::{MonotonicNanos, MotionPreference};

use super::accessory::RowAccessory;
use super::error::ListError;
use super::layout::{AccessoryLayout, GroupLayout, GroupPlacement, GroupSpec, RowLayout, RowSpec};
use super::row::{ListRow, RowEvent, RowOutcome, RowVisual};
use crate::environment::PageEnvironment;

/// Итог события нажатия в группе: что случилось и в какой строке.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroupOutcome {
    /// Номер строки в группе, с нуля.
    pub row: usize,
    pub outcome: RowOutcome,
}

/// Группа строк в карточке.
#[derive(Debug, Clone)]
pub struct ListGroup {
    layout: GroupLayout,
    rows: Vec<ListRow>,
}

impl ListGroup {
    /// Собрать группу: рассчитать раскладку и завести строки с рамками из неё.
    pub fn new(
        spec: &GroupSpec<'_>,
        placement: GroupPlacement,
        environment: &PageEnvironment<'_>,
        now: MonotonicNanos,
    ) -> Result<Self, ListError> {
        let layout = GroupLayout::compute(spec, placement, environment)?;
        let rows = layout
            .rows
            .iter()
            .zip(spec.rows)
            .map(|(row_layout, row_spec)| ListRow::new(row_layout.frame, row_spec.accessory, &environment.element, now))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { layout, rows })
    }

    pub fn layout(&self) -> &GroupLayout {
        &self.layout
    }

    /// Высота группы, pt (без промежутка до следующей группы).
    pub fn height_pt(&self) -> f64 {
        self.layout.frame.size.height
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Рамки строк (области касания) в порядке сверху вниз.
    pub fn row_frames(&self) -> Vec<Rect> {
        self.rows.iter().map(ListRow::frame).collect()
    }

    /// Строка под точкой страницы. Рамки полуоткрыты, поэтому точка на границе принадлежит одной строке.
    pub fn row_index_at(&self, point: Point) -> Option<usize> {
        self.rows.iter().position(|row| row.frame().contains(point))
    }

    /// Сдвинуть группу целиком (прокрутка): рамки строк следуют, идущее нажатие не прерывается.
    pub fn translate(&mut self, delta: Vector) -> Result<(), ListError> {
        self.layout.translate(delta);
        for (row, row_layout) in self.rows.iter_mut().zip(&self.layout.rows) {
            row.set_frame(row_layout.frame)?;
        }
        Ok(())
    }

    /// Событие `Press` строки `row`.
    ///
    /// Для строки-ползунка тап различается по месту: плашка значения — [`RowEvent::SliderValueTapped`] (клавиатура),
    /// полоса дорожки — [`RowEvent::SliderChanged`] (значение под пальцем), остальная строка (название) — ничего:
    /// случайный тап по названию не должен прыгать значением к краю.
    pub fn handle_press(
        &mut self,
        row: usize,
        state: GestureState,
        data: GestureData,
    ) -> Result<GroupOutcome, ListError> {
        let len = self.rows.len();
        let target = self
            .rows
            .get_mut(row)
            .ok_or(ListError::RowOutOfRange { index: row, len })?;
        let mut outcome = target.handle_press(state, data)?;
        if matches!(outcome, RowOutcome::Event(RowEvent::Activated))
            && let Some(row_layout) = self.layout.rows.get(row)
            && let AccessoryLayout::Slider { .. } = row_layout.accessory
        {
            outcome = match data.position() {
                Some(point) => Self::slider_tap_outcome(row_layout, point),
                // Отпускание без точки не указывает, куда тапнули: значение не трогаем.
                None => RowOutcome::Unchanged,
            };
        }
        Ok(GroupOutcome { row, outcome })
    }

    /// Что значит тап в точке `point` строки-ползунка (см. [`Self::handle_press`]).
    fn slider_tap_outcome(row_layout: &RowLayout, point: Point) -> RowOutcome {
        let AccessoryLayout::Slider {
            track,
            track_hit_rect,
            value_hit_rect,
            ..
        } = row_layout.accessory
        else {
            return RowOutcome::Unchanged;
        };
        if value_hit_rect.contains(point) {
            RowOutcome::Event(RowEvent::SliderValueTapped)
        } else if track_hit_rect.contains(point) {
            RowOutcome::Event(RowEvent::SliderChanged {
                fraction: Self::fraction_on_track(track, point.x),
            })
        } else {
            RowOutcome::Unchanged
        }
    }

    /// Строка-ползунок, дорожку которой можно взять в точке `point` (полоса касания дорожки, не вся строка):
    /// горизонтальный жест, начатый на названии, значение не меняет.
    pub fn slider_row_at(&self, point: Point) -> Option<usize> {
        self.layout.rows.iter().position(|row_layout| {
            matches!(row_layout.accessory, AccessoryLayout::Slider { track_hit_rect, .. } if track_hit_rect.contains(point))
        })
    }

    /// Пересчитывает горизонтальную координату `x_pt` (pt страницы) в долю `0.0..=1.0` на дорожке слайдера строки `row`.
    pub fn slider_fraction_for_x(&self, row: usize, x_pt: f64) -> Result<f32, ListError> {
        let len = self.rows.len();
        let row_layout = self
            .layout
            .rows
            .get(row)
            .ok_or(ListError::RowOutOfRange { index: row, len })?;
        let AccessoryLayout::Slider { track, .. } = row_layout.accessory else {
            return Err(ListError::AccessoryKindChanged);
        };
        Ok(Self::fraction_on_track(track, x_pt))
    }

    /// Перерисовывает строку-ползунок на месте по новому описанию: название и значение подгоняются заново вместе,
    /// ручка встаёт на долю из `spec.accessory`. Группа и рамки строк не перестраиваются, идущий жест не рвётся.
    ///
    /// Так экран показывает и подтверждённое снимком значение, и временное значение под пальцем при перетаскивании.
    pub fn update_slider_row_in_place(
        &mut self,
        row: usize,
        spec: &RowSpec<'_>,
        environment: &PageEnvironment<'_>,
    ) -> Result<(), ListError> {
        let len = self.rows.len();
        let RowAccessory::Slider(state) = spec.accessory else {
            return Err(ListError::AccessoryKindChanged);
        };
        let row_layout = self
            .layout
            .rows
            .get_mut(row)
            .ok_or(ListError::RowOutOfRange { index: row, len })?;
        // Сначала раскладка (может отказать на неподходящем символе) — механика строки меняется только после успеха.
        row_layout.relayout_slider(spec, &environment.tokens().list, environment)?;
        self.rows
            .get_mut(row)
            .ok_or(ListError::RowOutOfRange { index: row, len })?
            .set_slider_state(state)
    }

    fn fraction_on_track(track: Rect, x_pt: f64) -> f32 {
        if track.size.width <= 0.0 || !x_pt.is_finite() {
            return 0.0;
        }
        ((x_pt - track.min_x()) / track.size.width).clamp(0.0, 1.0) as f32
    }

    /// Владелец значения подтвердил аксессуар строки `row`. Событий не порождает.
    pub fn set_row_accessory(
        &mut self,
        row: usize,
        accessory: RowAccessory,
        now: MonotonicNanos,
    ) -> Result<(), ListError> {
        let len = self.rows.len();
        self.rows
            .get_mut(row)
            .ok_or(ListError::RowOutOfRange { index: row, len })?
            .set_accessory(accessory, now)?;
        // Раскладка хранит и состояние аксессуара: обновляем, чтобы вид и механика не расходились.
        if let Some(row_layout) = self.layout.rows.get_mut(row) {
            row_layout.set_accessory_state(accessory);
        }
        Ok(())
    }

    /// Состояния строк для рисования в момент `now`.
    pub fn visuals(&self, now: MonotonicNanos) -> Vec<RowVisual> {
        self.rows.iter().map(|row| row.visual(now)).collect()
    }

    /// Хоть одна строка анимируется.
    pub fn is_animating(&self, now: MonotonicNanos) -> bool {
        self.rows.iter().any(|row| row.is_animating(now))
    }

    /// Reduce Motion переключили на лету.
    pub fn set_motion(&mut self, motion: MotionPreference) {
        for row in &mut self.rows {
            row.set_motion(motion);
        }
    }
}
