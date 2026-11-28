//! Раскладка группы списка: где лежат карточка, строки, разделители, подпись и пояснение.
//!
//! Чистая геометрия в pt страницы (начало — левый верх страницы, `y` вниз) плюс подогнанные тексты. Ничего
//! не рисует и не знает о нажатиях: рисует [`crate::view::list_group_items`], нажатия ведёт
//! [`super::ListGroup`].
//!
//! # Вертикаль группы
//! `[подпись] [зазор] карточка(строки) [зазор] [пояснение, N строк]`. Нет подписи — карточка начинается с
//! верха группы; нет пояснения — группа кончается низом карточки. Промежуток до следующей группы
//! ([`crate::tokens::ListTokens::group_spacing_pt`]) в высоту группы НЕ входит: его добавляет страница.

use ui_core::geometry::{Point, Rect, Vector};

use super::accessory::{CheckState, RowAccessory, SwitchState};
use super::error::ListError;
use crate::environment::PageEnvironment;
use crate::text_fit::{FittedLine, LabelValueBudget};
use crate::tokens::{ListTokens, TextRoleKind};

/// Описание одной строки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowSpec<'a> {
    pub label: &'a str,
    /// Значение справа («HEIF», «Off»); пустое значение считается отсутствующим.
    pub value: Option<&'a str>,
    pub accessory: RowAccessory,
}

/// Описание группы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupSpec<'a> {
    /// Подпись над карточкой; вид выводит её ЗАГЛАВНЫМИ.
    pub caption: Option<&'a str>,
    pub rows: &'a [RowSpec<'a>],
    /// Пояснение под карточкой; переносится по словам на несколько строк.
    pub footnote: Option<&'a str>,
}

/// Где стоит группа: верх-лево и ширина карточки, pt страницы.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroupPlacement {
    pub origin: Point,
    pub width_pt: f64,
}

impl GroupPlacement {
    /// Группа на всю ширину страницы с полями из токенов, верх — `top_pt`.
    pub fn in_page(page_width_pt: f64, top_pt: f64, tokens: &ListTokens) -> Self {
        Self {
            origin: Point::new(tokens.side_margin_pt, top_pt),
            width_pt: page_width_pt - 2.0 * tokens.side_margin_pt,
        }
    }
}

/// Подогнанная строка текста и её положение: левый край и вертикальный центр (по высоте заглавных).
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedLine {
    pub line: FittedLine,
    pub left_pt: f64,
    pub center_y_pt: f64,
}

/// Где и в каком виде стоит аксессуар строки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AccessoryLayout {
    None,
    Chevron { frame: Rect },
    Switch { track: Rect, state: SwitchState },
    Check { frame: Rect, state: CheckState },
}

/// Раскладка одной строки.
#[derive(Debug, Clone, PartialEq)]
pub struct RowLayout {
    /// Вся строка по ширине карточки: она же область касания.
    pub frame: Rect,
    pub label: PlacedLine,
    pub value: Option<PlacedLine>,
    pub accessory: AccessoryLayout,
}

/// Раскладка группы целиком.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupLayout {
    /// Вся группа: от верха подписи до низа пояснения.
    pub frame: Rect,
    pub card: Rect,
    pub caption: Option<PlacedLine>,
    pub rows: Vec<RowLayout>,
    /// Разделители между строками: ровно `строк − 1`.
    pub separators: Vec<Rect>,
    pub footnote: Vec<PlacedLine>,
}

impl GroupLayout {
    /// Рассчитать группу. Ошибки: нет строк, ширина мала, положение не число, символ вне запечённого набора.
    pub fn compute(
        spec: &GroupSpec<'_>,
        placement: GroupPlacement,
        environment: &PageEnvironment<'_>,
    ) -> Result<Self, ListError> {
        let tokens = environment.tokens();
        tokens.validate()?;
        let list = &tokens.list;
        if spec.rows.is_empty() {
            return Err(ListError::EmptyGroup);
        }
        if ![placement.origin.x, placement.origin.y, placement.width_pt]
            .iter()
            .all(|value| value.is_finite())
        {
            return Err(ListError::NonFinitePlacement);
        }
        let required_pt = 2.0 * list.row_content_inset_pt.max(list.caption_inset_pt);
        if placement.width_pt <= required_pt {
            return Err(ListError::WidthTooNarrow {
                width_pt: placement.width_pt,
                required_pt,
            });
        }
        let fitter = environment.fitter();
        let left = placement.origin.x;
        let mut cursor_y = placement.origin.y;
        let caption_width = placement.width_pt - 2.0 * list.caption_inset_pt;

        // Подпись группы (ЗАГЛАВНЫМИ).
        let caption = match spec.caption.filter(|text| !text.is_empty()) {
            Some(text) => {
                let line = fitter.fit_line(&text.to_uppercase(), TextRoleKind::ListCaption, caption_width)?;
                let placed = PlacedLine {
                    line,
                    left_pt: left + list.caption_inset_pt,
                    center_y_pt: cursor_y + list.caption_line_height_pt * 0.5,
                };
                cursor_y += list.caption_line_height_pt + list.caption_gap_pt;
                Some(placed)
            }
            None => None,
        };

        // Карточка и строки.
        let card = Rect::from_xywh(
            left,
            cursor_y,
            placement.width_pt,
            list.row_height_pt * spec.rows.len() as f64,
        );
        let mut rows = Vec::with_capacity(spec.rows.len());
        let mut separators = Vec::with_capacity(spec.rows.len() - 1);
        for (index, row_spec) in spec.rows.iter().enumerate() {
            let frame = Rect::from_xywh(
                card.origin.x,
                card.origin.y + list.row_height_pt * index as f64,
                card.size.width,
                list.row_height_pt,
            );
            rows.push(Self::row_layout(row_spec, frame, list, environment)?);
            if index + 1 < spec.rows.len() {
                // Разделитель лежит на нижней границе строки, внутри неё, с отступом слева.
                separators.push(Rect::from_xywh(
                    frame.origin.x + list.separator_inset_pt,
                    frame.max_y() - list.separator_thickness_pt,
                    frame.size.width - list.separator_inset_pt,
                    list.separator_thickness_pt,
                ));
            }
        }
        cursor_y = card.max_y();

        // Пояснение под карточкой.
        let footnote_lines = match spec.footnote {
            Some(text) => fitter.wrap(text, TextRoleKind::ListFootnote, caption_width)?,
            None => Vec::new(),
        };
        let footnote_top = cursor_y + list.footnote_gap_pt;
        let footnote: Vec<PlacedLine> = footnote_lines
            .into_iter()
            .enumerate()
            .map(|(index, line)| PlacedLine {
                line,
                left_pt: left + list.caption_inset_pt,
                center_y_pt: footnote_top + list.footnote_line_height_pt * (index as f64 + 0.5),
            })
            .collect();
        if !footnote.is_empty() {
            cursor_y = footnote_top + list.footnote_line_height_pt * footnote.len() as f64;
        }

        Ok(Self {
            frame: Rect::from_xywh(
                left,
                placement.origin.y,
                placement.width_pt,
                cursor_y - placement.origin.y,
            ),
            card,
            caption,
            rows,
            separators,
            footnote,
        })
    }

    /// Сдвинуть всю раскладку (прокрутка страницы): тексты не пересчитываются.
    pub fn translate(&mut self, delta: Vector) {
        let shift = |rect: &mut Rect| {
            rect.origin.x += delta.dx;
            rect.origin.y += delta.dy;
        };
        let shift_line = |line: &mut PlacedLine| {
            line.left_pt += delta.dx;
            line.center_y_pt += delta.dy;
        };
        shift(&mut self.frame);
        shift(&mut self.card);
        self.caption.iter_mut().for_each(shift_line);
        self.separators.iter_mut().for_each(shift);
        self.footnote.iter_mut().for_each(shift_line);
        for row in &mut self.rows {
            shift(&mut row.frame);
            shift_line(&mut row.label);
            row.value.iter_mut().for_each(shift_line);
            match &mut row.accessory {
                AccessoryLayout::None => {}
                AccessoryLayout::Chevron { frame } | AccessoryLayout::Check { frame, .. } => shift(frame),
                AccessoryLayout::Switch { track, .. } => shift(track),
            }
        }
    }

    fn row_layout(
        spec: &super::RowSpec<'_>,
        frame: Rect,
        list: &ListTokens,
        environment: &PageEnvironment<'_>,
    ) -> Result<RowLayout, ListError> {
        let center_y = frame.center().y;
        let right_edge = frame.max_x();
        // Аксессуар: рамка и левый край (там, где он начинается).
        let (accessory, accessory_left) = match spec.accessory {
            RowAccessory::None => (AccessoryLayout::None, None),
            RowAccessory::Chevron => {
                let side = list.chevron_size_pt;
                let icon = Rect::from_xywh(
                    right_edge - list.chevron_trailing_inset_pt - side,
                    center_y - side * 0.5,
                    side,
                    side,
                );
                (AccessoryLayout::Chevron { frame: icon }, Some(icon.origin.x))
            }
            RowAccessory::Check(state) => {
                let side = list.check_size_pt;
                let icon = Rect::from_xywh(
                    right_edge - list.check_trailing_inset_pt - side,
                    center_y - side * 0.5,
                    side,
                    side,
                );
                (AccessoryLayout::Check { frame: icon, state }, Some(icon.origin.x))
            }
            RowAccessory::Switch(state) => {
                let track = Rect::from_xywh(
                    right_edge - list.row_content_inset_pt - list.switch_width_pt,
                    center_y - list.switch_height_pt * 0.5,
                    list.switch_width_pt,
                    list.switch_height_pt,
                );
                (AccessoryLayout::Switch { track, state }, Some(track.origin.x))
            }
        };
        let label_left = frame.origin.x + list.row_content_inset_pt;
        // Правый край значения: у аксессуара — перед ним с зазором, без — по полю содержимого.
        let value_right = match accessory_left {
            Some(left) => left - list.chevron_gap_pt,
            None => right_edge - list.row_content_inset_pt,
        };
        let value = spec.value.filter(|value| !value.is_empty());
        // Без значения название тянется до аксессуара, оставляя минимальный зазор.
        let available_width_pt = match (value, accessory_left) {
            (Some(_), _) => value_right - label_left,
            (None, Some(left)) => left - list.value_gap_pt - label_left,
            (None, None) => value_right - label_left,
        };
        let pair = environment.fitter().fit_label_and_value(
            spec.label,
            value,
            (TextRoleKind::ListBody, TextRoleKind::ListBody),
            LabelValueBudget {
                available_width_pt,
                min_gap_pt: list.value_gap_pt,
                value_max_share: list.value_max_share,
            },
        )?;
        Ok(RowLayout {
            frame,
            label: PlacedLine {
                line: pair.label,
                left_pt: label_left,
                center_y_pt: center_y,
            },
            value: pair.value.map(|line| PlacedLine {
                left_pt: value_right - line.width_pt,
                line,
                center_y_pt: center_y,
            }),
            accessory,
        })
    }
}

impl RowLayout {
    /// Обновить состояние аксессуара в раскладке (сам аксессуар остаётся того же вида).
    pub(super) fn set_accessory_state(&mut self, accessory: RowAccessory) {
        match (&mut self.accessory, accessory) {
            (AccessoryLayout::Switch { state, .. }, RowAccessory::Switch(next)) => *state = next,
            (AccessoryLayout::Check { state, .. }, RowAccessory::Check(next)) => *state = next,
            _ => {}
        }
    }
}
