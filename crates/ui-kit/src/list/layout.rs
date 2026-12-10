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

use super::accessory::{CheckState, RowAccessory, SliderState, SwitchState};
use super::error::ListError;
use crate::environment::PageEnvironment;
use crate::text_fit::{FittedLine, LabelValueBudget};
use crate::tokens::{ListTokens, TextRoleKind};

/// Верхняя полоса строки-ползунка (название и плашка) — половина высоты строки, но не больше этого, pt.
const SLIDER_TOP_BAND_MAX_PT: f64 = 40.0;
/// Оптическая поправка: название чуть ниже, дорожка чуть выше геометрических центров своих полос, pt.
const SLIDER_BAND_OPTICAL_SHIFT_PT: f64 = 2.0;
/// Ширина плашки без значения, pt.
const SLIDER_EMPTY_PILL_WIDTH_PT: f64 = 44.0;
/// Минимальная ширина плашки со значением (короткое «5%» не превращается в щель), pt.
const SLIDER_MIN_PILL_WIDTH_PT: f64 = 36.0;
/// Минимальная ширина зоны касания плашки значения, pt.
const SLIDER_MIN_VALUE_HIT_WIDTH_PT: f64 = 48.0;
/// Минимальная высота зоны касания плашки значения, pt.
const SLIDER_MIN_VALUE_HIT_HEIGHT_PT: f64 = 36.0;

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
    Chevron {
        frame: Rect,
    },
    Switch {
        track: Rect,
        state: SwitchState,
    },
    Check {
        frame: Rect,
        state: CheckState,
    },
    Slider {
        track: Rect,
        /// Полоса касания дорожки: только тап или начало перетаскивания внутри неё меняют значение.
        track_hit_rect: Rect,
        /// Плашка с текущим значением (визуал и зона касания для вызова клавиатуры).
        value_pill: Rect,
        /// Уширенная до `44×36 pt` зона нажатия вокруг плашки значения.
        value_hit_rect: Rect,
        state: SliderState,
    },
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

        // Карточка и строки: у строк со встроенным ползунком увеличенная высота `slider_row_height_pt`.
        let row_height_for = |spec: &RowSpec<'_>| match spec.accessory {
            RowAccessory::Slider(_) => list.slider_row_height_pt,
            _ => list.row_height_pt,
        };
        let total_rows_height: f64 = spec.rows.iter().map(row_height_for).sum();
        let card = Rect::from_xywh(left, cursor_y, placement.width_pt, total_rows_height);
        let mut rows = Vec::with_capacity(spec.rows.len());
        let mut separators = Vec::with_capacity(spec.rows.len() - 1);
        let mut row_top = card.origin.y;
        for (index, row_spec) in spec.rows.iter().enumerate() {
            let height = row_height_for(row_spec);
            let frame = Rect::from_xywh(card.origin.x, row_top, card.size.width, height);
            row_top += height;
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
                AccessoryLayout::Slider {
                    track,
                    track_hit_rect,
                    value_pill,
                    value_hit_rect,
                    ..
                } => {
                    shift(track);
                    shift(track_hit_rect);
                    shift(value_pill);
                    shift(value_hit_rect);
                }
            }
        }
    }

    fn row_layout(
        spec: &super::RowSpec<'_>,
        frame: Rect,
        list: &ListTokens,
        environment: &PageEnvironment<'_>,
    ) -> Result<RowLayout, ListError> {
        if let RowAccessory::Slider(state) = spec.accessory {
            return Self::slider_row_layout(spec, frame, state, list, environment);
        }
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
            RowAccessory::Slider(_) => unreachable!("slider rows are handled by slider_row_layout"),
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

    /// Раскладка строки со встроенным ползунком: верхняя полоса — название и интерактивная плашка значения,
    /// нижняя полоса — горизонтальная дорожка ползунка.
    ///
    /// Единственный расчёт и для построения группы, и для обновления на месте
    /// ([`RowLayout::relayout_slider`]): название и значение всегда подгоняются вместе, поэтому длинное значение
    /// не может наехать на название, подогнанное под прежнее короткое.
    fn slider_row_layout(
        spec: &super::RowSpec<'_>,
        frame: Rect,
        state: SliderState,
        list: &ListTokens,
        environment: &PageEnvironment<'_>,
    ) -> Result<RowLayout, ListError> {
        let label_left = frame.origin.x + list.row_content_inset_pt;
        let content_right = frame.max_x() - list.row_content_inset_pt;
        let value = spec.value.filter(|text| !text.is_empty());
        let pill_padding = if value.is_some() {
            list.slider_value_pill_padding_x_pt
        } else {
            0.0
        };
        let value_right = content_right - pill_padding;
        let available_width_pt = (value_right - label_left - pill_padding).max(1.0);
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
        let top_band_height = (frame.size.height * 0.5).min(SLIDER_TOP_BAND_MAX_PT);
        let top_center_y = frame.origin.y + top_band_height * 0.5 + SLIDER_BAND_OPTICAL_SHIFT_PT;

        let placed_value = pair.value.map(|line| PlacedLine {
            left_pt: value_right - line.width_pt,
            line,
            center_y_pt: top_center_y,
        });
        let pill_width = placed_value.as_ref().map_or(SLIDER_EMPTY_PILL_WIDTH_PT, |line| {
            (line.line.width_pt + 2.0 * pill_padding).max(SLIDER_MIN_PILL_WIDTH_PT)
        });
        let value_pill = Rect::from_xywh(
            content_right - pill_width,
            top_center_y - list.slider_value_pill_height_pt * 0.5,
            pill_width,
            list.slider_value_pill_height_pt,
        );
        let hit_width = pill_width.max(SLIDER_MIN_VALUE_HIT_WIDTH_PT);
        let hit_height = top_band_height.max(SLIDER_MIN_VALUE_HIT_HEIGHT_PT);
        let value_hit_rect = Rect::from_xywh(
            (content_right - hit_width).max(frame.origin.x),
            frame.origin.y,
            hit_width + list.row_content_inset_pt,
            hit_height,
        );

        let knob_radius = list.slider_knob_diameter_pt * 0.5;
        let track_left = label_left + knob_radius;
        let track_width = (content_right - knob_radius - track_left).max(1.0);
        let track_center_y = frame.origin.y + top_band_height + (frame.size.height - top_band_height) * 0.5
            - SLIDER_BAND_OPTICAL_SHIFT_PT;
        let track = Rect::from_xywh(
            track_left,
            track_center_y - list.slider_track_height_pt * 0.5,
            track_width,
            list.slider_track_height_pt,
        );
        // Полоса касания дорожки: по высоте — цель касания вокруг центра дорожки, но не выше нижней полосы строки
        // (там название и плашка) и не ниже рамки строки; по ширине — дорожка плюс радиус ручки с каждой стороны,
        // чтобы ручку в крайнем положении можно было взять пальцем.
        let hit_top = (track_center_y - list.slider_track_hit_height_pt * 0.5).max(frame.origin.y + top_band_height);
        let hit_bottom = (track_center_y + list.slider_track_hit_height_pt * 0.5).min(frame.max_y());
        let track_hit_rect = Rect::from_xywh(
            track_left - knob_radius,
            hit_top,
            track_width + 2.0 * knob_radius,
            (hit_bottom - hit_top).max(list.slider_track_height_pt),
        );
        Ok(RowLayout {
            frame,
            label: PlacedLine {
                line: pair.label,
                left_pt: label_left,
                center_y_pt: top_center_y,
            },
            value: placed_value,
            accessory: AccessoryLayout::Slider {
                track,
                track_hit_rect,
                value_pill,
                value_hit_rect,
                state,
            },
        })
    }
}

impl RowLayout {
    /// Обновить состояние аксессуара в раскладке (сам аксессуар остаётся того же вида).
    pub(super) fn set_accessory_state(&mut self, accessory: RowAccessory) {
        match (&mut self.accessory, accessory) {
            (AccessoryLayout::Switch { state, .. }, RowAccessory::Switch(next)) => *state = next,
            (AccessoryLayout::Check { state, .. }, RowAccessory::Check(next)) => *state = next,
            (AccessoryLayout::Slider { state, .. }, RowAccessory::Slider(next)) => *state = next,
            _ => {}
        }
    }

    /// Пересчитывает строку-ползунок на месте по новому описанию (название, значение, доля): тот же расчёт, что при
    /// построении группы, в той же рамке. Сцена не перестраивается, идущий жест не обрывается.
    ///
    /// Ошибка [`ListError::AccessoryKindChanged`] — строка или новое описание не ползунок (вид строки на месте не меняется).
    pub(super) fn relayout_slider(
        &mut self,
        spec: &RowSpec<'_>,
        list: &ListTokens,
        environment: &PageEnvironment<'_>,
    ) -> Result<(), ListError> {
        let (AccessoryLayout::Slider { .. }, RowAccessory::Slider(next_state)) = (&self.accessory, spec.accessory)
        else {
            return Err(ListError::AccessoryKindChanged);
        };
        *self = GroupLayout::slider_row_layout(spec, self.frame, next_state, list, environment)?;
        Ok(())
    }
}
