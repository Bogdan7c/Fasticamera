//! Полноэкранная страница настроек (16, решения 354–357): непрозрачная, портретная, прокручиваемая.
//!
//! # Что здесь и что нет
//! * **Содержимое** — чистая модель [`crate::settings_page::PageContent`] (что показать и что отправить). Виджет её не
//!   придумывает, а раскладывает через `ui_kit::list` (группы) и `ui_kit::navigation` (шапка) и рисует их виды.
//! * **Значения** не хранятся: переключатель и галочка берут положение из последней модели, то есть из снимка настроек.
//!   Нажатие только *просит* (`SettingChangeRequested`); ползунок переключателя поедет, когда снимок подтвердит
//!   (`ListGroup::set_row_accessory`).
//! * **Исключение — встроенный числовой ползунок** (`settings_page_slider.rs`): пока палец на дорожке, виджет держит
//!   временное значение (ручка идёт за пальцем без снимка), а по отпусканию просит изменение ОДИН раз и показывает
//!   отправленное до подтверждения или отказа. Своей копии подтверждённого значения виджет не заводит.
//! * **Прокрутка** — `ui_kit::scroll_list::ScrollList` (палец, бросок, «резинка»). Группы сдвигаются `ListGroup::translate`
//!   на смещение списка, поэтому рисование и области нажатия строк всегда сходятся; узлы сцены строк не заводятся.
//! * **Нажатие, ставшее прокруткой**, не активирует строку: `Press` отменяется ареной, когда начинается пан родителя
//!   (сценарий 8 `ui-core`), а строка нажатия запоминается на `Began` и ведёт весь жест.
//!
//! Узлы сцены: корень страницы (тап-«страж») → окно списка с `Pan` → узел строк с `Press`; рядом — узел «‹» шапки.
//! Страница создаётся при открытии и снимается при закрытии: пока она открыта, `photo_root` скрыт (`Stage`).

use ui_core::geometry::{Point, Rect, Vector};
use ui_core::gesture::{
    GestureData, GestureEvent, GestureState, PanDirection, PanSpec, PressSpec, RecognizerSpec, TapSpec,
};
use ui_core::id::NodeId;
use ui_core::time::MonotonicNanos;
use ui_draw::color::{DisplayColor, Opacity};
use ui_draw::draw_list::DrawItem;
use ui_draw::geometry::{PxPoint, PxRect, PxSize};
use ui_kit::button::PressOutcome;
use ui_kit::environment::PageEnvironment;
use ui_kit::list::{GroupPlacement, GroupSpec, ListGroup, RowAccessory, RowEvent, RowOutcome, RowSpec};
use ui_kit::navigation::{HeaderPlacement, HeaderSpec, NavigationHeader};
use ui_kit::pan::PanUpdate;
use ui_kit::scroll_list::{ScrollAxis, ScrollList};
use ui_kit::view::{list_group_items, navigation_header_items};

use super::error::{WidgetError, element};
use super::intent::{ButtonId, ScreenGesture};
use super::kit::SceneKit;
use super::layers::{DrawLayers, Layer};
use super::{Ctx, Outputs, rect_item};
use crate::action::ScreenAction;
use crate::settings_page::{PageContent, RowIntent, SliderTarget, SliderValue, current_page};
use crate::settings_view::SettingsPage;

#[path = "settings_page_slider.rs"]
mod slider;

use slider::{SettingsWatermark, SliderDrafts, SliderInput};

/// Фон страницы: непрозрачный чёрный `[spec]` решение 355 («непрозрачная тёмная страница»): камера под ней на паузе,
/// кадр видоискателя не должен просвечивать.
const PAGE_BACKGROUND: DisplayColor = DisplayColor::BLACK;

/// Нажатая строка: группа и строка в ней. Фиксируется на `Began`, ведёт жест до конца.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PressedRow {
    group: usize,
    row: usize,
}

/// Построенная страница: узлы, раскладка и механика.
struct BuiltPage {
    content: PageContent,
    /// Корень страницы (его снятие убирает все узлы).
    root: NodeId,
    header: NavigationHeader,
    header_bottom_pt: f64,
    window: Rect,
    groups: Vec<ListGroup>,
    scroll: ScrollList,
    /// На сколько pt группы сдвинуты относительно построения (равно смещению списка в момент последней сверки).
    applied_offset_pt: f64,
    pressed: Option<PressedRow>,
    /// Строка со встроенным ползунком, которую сейчас тянут горизонтальным жестом.
    active_slider: Option<PressedRow>,
    /// Какие значения сейчас нарисованы в строках-ползунках (сверяются с желаемым в каждом `sync`).
    shown_sliders: Vec<(SliderTarget, SliderValue)>,
    /// Глубина маршрута при построении: рост глубины — переход вперёд (новая страница начинается с верха).
    depth: usize,
}

/// Виджет страницы настроек.
pub(crate) struct SettingsPageWidget {
    scene_root: NodeId,
    built: Option<BuiltPage>,
    /// Смещения прокрутки страниц, с которых ушли «вперёд»: «назад» возвращает на то же место, как в iOS.
    remembered_offsets: Vec<(SettingsPage, f64)>,
    /// Временное значение ползунка под пальцем / до подтверждения (переживает перестройку страницы).
    drafts: SliderDrafts,
    /// Состояние настроек на последней сверке: с ним сравнивается, пришёл ли ответ на отправленное значение.
    watermark: SettingsWatermark,
}

impl SettingsPageWidget {
    pub(crate) fn new(scene_root: NodeId) -> Self {
        Self {
            scene_root,
            built: None,
            remembered_offsets: Vec::new(),
            drafts: SliderDrafts::default(),
            watermark: SettingsWatermark {
                rejected_changes: 0,
                accepted_snapshots: 0,
            },
        }
    }

    /// Открыта ли страница в сцене.
    pub(crate) fn is_built(&self) -> bool {
        self.built.is_some()
    }

    /// Текущее смещение прокрутки, pt (проба тестов); `None` — страницы нет.
    #[cfg(test)]
    pub(crate) fn scroll_offset(&self, now: MonotonicNanos) -> Option<f64> {
        self.built.as_ref().map(|built| built.scroll.offset(now))
    }

    /// Содержимое страницы, как её видит виджет (проба тестов).
    #[cfg(test)]
    pub(crate) fn content(&self) -> Option<&PageContent> {
        self.built.as_ref().map(|built| &built.content)
    }

    /// Положение ползунка переключателя строки с подписью `label` (0 — выкл, 1 — вкл): проба тестов анимации.
    #[cfg(test)]
    pub(crate) fn knob_progress_of(&self, label: &str, now: MonotonicNanos) -> Option<f32> {
        let built = self.built.as_ref()?;
        for (group_content, group) in built.content.groups.iter().zip(&built.groups) {
            if let Some(row) = group_content.rows.iter().position(|row| row.label == label) {
                return group.visuals(now).get(row).map(|visual| visual.knob_progress);
            }
        }
        None
    }

    /// Рамка строки с подписью `label` в текущем положении прокрутки, pt (проба тестов касаний).
    #[cfg(test)]
    pub(crate) fn row_frame_of(&self, label: &str) -> Option<Rect> {
        let built = self.built.as_ref()?;
        for (group_content, group) in built.content.groups.iter().zip(&built.groups) {
            if let Some(row) = group_content.rows.iter().position(|row| row.label == label) {
                return group.row_frames().get(row).copied();
            }
        }
        None
    }

    /// Рамка кнопки «назад», pt (проба тестов касаний).
    #[cfg(test)]
    pub(crate) fn back_frame(&self) -> Option<Rect> {
        self.built.as_ref().map(|built| built.header.back_frame())
    }

    fn owns(intent: ScreenGesture) -> bool {
        matches!(
            intent,
            ScreenGesture::SettingsListPan
                | ScreenGesture::SettingsSliderPan
                | ScreenGesture::Press(ButtonId::SettingsRows | ButtonId::SettingsBack)
                | ScreenGesture::ButtonTapGuard(
                    ButtonId::SettingsRows | ButtonId::SettingsBack | ButtonId::SettingsPage
                )
        )
    }

    /// Выравнивает сцену по состоянию: открыть, закрыть, перестроить или только подтвердить переключатели.
    /// Возвращает `true`, если страница сейчас в сцене (`Stage` прячет по этому PHOTO).
    pub(crate) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<bool, WidgetError> {
        let Some(content) = current_page(ctx.state, &ctx.config.settings_page) else {
            self.close(kit)?;
            return Ok(false);
        };
        let depth = ctx.state.settings_view().route().depth();
        let view = ctx.state.settings_view();
        self.watermark = SettingsWatermark {
            rejected_changes: view.rejected_changes(),
            accepted_snapshots: view.accepted_snapshots(),
        };
        // Подтверждённое значение берётся из снимка, а не из строк текущей страницы: ползунок мог остаться
        // на странице, с которой ушли, и его ожидание всё равно должно закончиться.
        self.drafts.settle(
            |target| {
                view.snapshot()
                    .map(|snapshot| target.current_value(&snapshot.settings.video))
            },
            self.watermark,
        );
        let keep_layout = self
            .built
            .as_ref()
            .is_some_and(|built| built.content.same_layout_as(&content));
        if keep_layout {
            if let Some(built) = &mut self.built {
                built.confirm_accessories(&content, ctx)?;
                built.content = content;
            }
        } else {
            self.rebuild(kit, ctx, content, depth)?;
        }
        if let Some(built) = &mut self.built {
            built.follow_scroll(ctx.now)?;
            built.show_slider_values(&self.drafts, ctx)?;
        }
        Ok(true)
    }

    fn close(&mut self, kit: &mut SceneKit) -> Result<(), WidgetError> {
        if let Some(built) = self.built.take() {
            kit.remove_subtree(built.root)?;
        }
        self.remembered_offsets.clear();
        self.drafts = SliderDrafts::default();
        Ok(())
    }

    /// Строит страницу заново (смена страницы, текстов или набора строк). Смещение сохраняется для той же страницы,
    /// у новой («вперёд») начинается с верха, при «назад» возвращается к запомненному.
    fn rebuild(
        &mut self,
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        content: PageContent,
        depth: usize,
    ) -> Result<(), WidgetError> {
        let mut initial_offset_pt = 0.0;
        if let Some(old) = self.built.take() {
            let old_offset = old.scroll.offset(ctx.now);
            if old.content.page == content.page {
                initial_offset_pt = old_offset;
            } else {
                if depth > old.depth {
                    self.remembered_offsets.retain(|(page, _)| *page != old.content.page);
                    self.remembered_offsets.push((old.content.page, old_offset));
                } else if let Some((_, remembered)) =
                    self.remembered_offsets.iter().find(|(page, _)| *page == content.page)
                {
                    initial_offset_pt = *remembered;
                }
                self.remembered_offsets.retain(|(page, _)| *page != content.page);
            }
            kit.remove_subtree(old.root)?;
        }
        self.built = Some(BuiltPage::build(
            kit,
            ctx,
            self.scene_root,
            content,
            depth,
            initial_offset_pt,
        )?);
        Ok(())
    }

    /// Событие жеста; `false` — не наше.
    pub(crate) fn handle_gesture(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        if !Self::owns(event.intent) {
            return Ok(false);
        }
        let Some(built) = &mut self.built else {
            // Жест уже снятой страницы: его конец приходит как отмена, не считаем его чужим.
            return Ok(true);
        };
        let mut sliders = SliderInput {
            drafts: &mut self.drafts,
            watermark: self.watermark,
        };
        match event.intent {
            ScreenGesture::SettingsListPan => built.handle_pan(event)?,
            ScreenGesture::SettingsSliderPan => built.handle_slider_pan(event, &mut sliders, out)?,
            ScreenGesture::Press(ButtonId::SettingsBack) => built.handle_back(event, out)?,
            ScreenGesture::Press(ButtonId::SettingsRows) => built.handle_rows(event, &mut sliders, out)?,
            // Тап-«стражи» нужны только арбитражу.
            _ => {}
        }
        Ok(true)
    }

    /// Рисование: непрозрачный фон, список под шапкой (обрезан окном), шапка поверх.
    pub(crate) fn draw(&self, ctx: &Ctx<'_>, layers: &mut DrawLayers) -> Result<(), WidgetError> {
        let Some(built) = &self.built else {
            return Ok(());
        };
        built.draw(ctx, layers)
    }
}

impl BuiltPage {
    fn build(
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        scene_root: NodeId,
        content: PageContent,
        depth: usize,
        initial_offset_pt: f64,
    ) -> Result<Self, WidgetError> {
        let screen = ctx.geometry.screen();
        let environment = PageEnvironment {
            element: ctx.environment(screen.size.height),
            scale: ctx.px,
        };
        let top_pt = f64::from(
            ctx.state
                .safe_area()
                .thickness_px(shell_contract::edge_insets::ScreenEdge::Top),
        ) / f64::from(ctx.px.get());
        let bottom_pt = f64::from(
            ctx.state
                .safe_area()
                .thickness_px(shell_contract::edge_insets::ScreenEdge::Bottom),
        ) / f64::from(ctx.px.get());
        let header = NavigationHeader::new(
            &HeaderSpec {
                back_label: &content.back_label,
                title: &content.title,
            },
            HeaderPlacement {
                top_pt,
                width_pt: screen.size.width,
            },
            &environment,
        )
        .map_err(element("шапка настроек"))?;
        let header_bottom_pt = header.layout().bar.max_y();
        let window = Rect::from_xywh(
            0.0,
            header_bottom_pt,
            screen.size.width,
            (screen.size.height - header_bottom_pt).max(1.0),
        );

        let root = kit.add_node(scene_root, "settings_page", screen, screen)?;
        kit.add_recognizer(
            root,
            RecognizerSpec::Tap(TapSpec::default()),
            ScreenGesture::ButtonTapGuard(ButtonId::SettingsPage),
        )?;
        let back_node = kit.add_node(root, "settings_back", header.back_frame(), screen)?;
        kit.add_recognizer(
            back_node,
            RecognizerSpec::Tap(TapSpec::default()),
            ScreenGesture::ButtonTapGuard(ButtonId::SettingsBack),
        )?;
        kit.add_recognizer(
            back_node,
            RecognizerSpec::Press(PressSpec::default()),
            ScreenGesture::Press(ButtonId::SettingsBack),
        )?;
        let window_node = kit.add_node(root, "settings_window", window, screen)?;
        kit.add_recognizer(
            window_node,
            RecognizerSpec::Pan(PanSpec {
                direction: PanDirection::Vertical,
                ..PanSpec::default()
            }),
            ScreenGesture::SettingsListPan,
        )?;
        let rows_node = kit.add_node(window_node, "settings_rows", window, window)?;
        kit.add_recognizer(
            rows_node,
            RecognizerSpec::Tap(TapSpec::default()),
            ScreenGesture::ButtonTapGuard(ButtonId::SettingsRows),
        )?;
        kit.add_recognizer(
            rows_node,
            RecognizerSpec::Press(PressSpec::default()),
            ScreenGesture::Press(ButtonId::SettingsRows),
        )?;
        kit.add_recognizer(
            rows_node,
            RecognizerSpec::Pan(PanSpec {
                direction: PanDirection::Horizontal,
                ..PanSpec::default()
            }),
            ScreenGesture::SettingsSliderPan,
        )?;

        let list_tokens = &ctx.tokens.list;
        let mut groups = Vec::with_capacity(content.groups.len());
        let mut cursor_y = header_bottom_pt + list_tokens.group_spacing_pt;
        for group_content in &content.groups {
            let rows: Vec<RowSpec<'_>> = group_content
                .rows
                .iter()
                .map(|row| RowSpec {
                    label: &row.label,
                    value: row.value.as_deref(),
                    accessory: row.accessory,
                })
                .collect();
            let spec = GroupSpec {
                caption: group_content.caption.as_deref(),
                rows: &rows,
                footnote: group_content.footnote.as_deref(),
            };
            let placement = GroupPlacement::in_page(screen.size.width, cursor_y, list_tokens);
            let group = ListGroup::new(&spec, placement, &environment, ctx.now).map_err(element("группа настроек"))?;
            cursor_y += group.height_pt() + list_tokens.group_spacing_pt;
            groups.push(group);
        }
        // Высота содержимого от верха окна; снизу — безопасная зона, чтобы последняя группа выезжала из-под жеста «домой».
        let content_extent_pt = cursor_y - header_bottom_pt + bottom_pt;
        let scroll = ScrollList::along(
            ScrollAxis::Vertical,
            content_extent_pt,
            initial_offset_pt,
            &ctx.environment(window.size.height),
            ctx.now,
        )
        .map_err(element("прокрутка настроек"))?;
        kit.relayout_if_needed()?;
        Ok(Self {
            content,
            root,
            header,
            header_bottom_pt,
            window,
            groups,
            scroll,
            applied_offset_pt: 0.0,
            pressed: None,
            active_slider: None,
            shown_sliders: Vec::new(),
            depth,
        })
    }

    /// Переключатели и галочки следуют новому снимку: виджет только отражает подтверждённое состояние.
    fn confirm_accessories(&mut self, fresh: &PageContent, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        for (group_index, (old_group, new_group)) in self.content.groups.iter().zip(&fresh.groups).enumerate() {
            let Some(group) = self.groups.get_mut(group_index) else {
                continue;
            };
            for (row_index, (old_row, new_row)) in old_group.rows.iter().zip(&new_group.rows).enumerate() {
                // Строки-ползунки сверяет `show_slider_values`: у них ещё есть значение под пальцем.
                if matches!(new_row.accessory, RowAccessory::Slider(_)) {
                    continue;
                }
                if old_row.accessory != new_row.accessory {
                    group
                        .set_row_accessory(row_index, new_row.accessory, ctx.now)
                        .map_err(element("строка настроек"))?;
                }
            }
        }
        Ok(())
    }

    /// Сдвигает группы на текущее смещение списка (области нажатия и рисование сходятся).
    fn follow_scroll(&mut self, now: MonotonicNanos) -> Result<(), WidgetError> {
        let offset = self.scroll.offset(now);
        let delta = self.applied_offset_pt - offset;
        if delta == 0.0 {
            return Ok(());
        }
        for group in &mut self.groups {
            group
                .translate(Vector { dx: 0.0, dy: delta })
                .map_err(element("прокрутка настроек"))?;
        }
        self.applied_offset_pt = offset;
        Ok(())
    }

    fn handle_pan(&mut self, event: &GestureEvent<ScreenGesture>) -> Result<(), WidgetError> {
        if let Some(update) = PanUpdate::from_gesture(event.state, event.data).map_err(element("пан настроек"))?
        {
            self.scroll
                .apply_pan(event.time, update)
                .map_err(element("прокрутка настроек"))?;
        }
        Ok(())
    }

    fn handle_back(&mut self, event: &GestureEvent<ScreenGesture>, out: &mut Outputs) -> Result<(), WidgetError> {
        let outcome = self
            .header
            .handle_back_press(event.state, event.data)
            .map_err(element("«назад» настроек"))?;
        if outcome == PressOutcome::Activated {
            out.actions.push(ScreenAction::SettingsBackRequested);
        }
        Ok(())
    }

    /// Строка под пальцем определяется на `Began` и ведёт весь жест: прокрутка группы из-под пальца строку не меняет.
    fn handle_rows(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        sliders: &mut SliderInput<'_>,
        out: &mut Outputs,
    ) -> Result<(), WidgetError> {
        if event.state == GestureState::Began {
            self.pressed = self.row_at(event.data);
        }
        let Some(pressed) = self.pressed else {
            return Ok(());
        };
        if matches!(
            event.state,
            GestureState::Ended | GestureState::Cancelled | GestureState::Failed
        ) {
            self.pressed = None;
        }
        let Some(group) = self.groups.get_mut(pressed.group) else {
            return Ok(());
        };
        let outcome = group
            .handle_press(pressed.row, event.state, event.data)
            .map_err(element("нажатие строки настроек"))?;
        if let RowOutcome::Event(row_event) = outcome.outcome {
            self.emit_row_event(pressed, row_event, sliders, out);
        }
        Ok(())
    }

    fn row_at(&self, data: GestureData) -> Option<PressedRow> {
        let position: Point = data.position()?;
        // Нажатия вне окна (под шапкой) строк не касаются: шапка рисуется поверх и ловит свои касания сама.
        if !self.window.contains(position) {
            return None;
        }
        self.groups
            .iter()
            .enumerate()
            .find_map(|(group, list)| list.row_index_at(position).map(|row| PressedRow { group, row }))
    }

    /// Событие строки → действие: открыть подстраницу, просить изменить значение. Намерение берётся из последней модели.
    fn emit_row_event(
        &mut self,
        pressed: PressedRow,
        event: RowEvent,
        sliders: &mut SliderInput<'_>,
        out: &mut Outputs,
    ) {
        let Some(row) = self
            .content
            .groups
            .get(pressed.group)
            .and_then(|group| group.rows.get(pressed.row))
        else {
            return;
        };
        match (&row.intent, event) {
            (RowIntent::Open(page), RowEvent::Activated) => {
                out.actions.push(ScreenAction::SettingsPagePushed(*page));
            }
            (RowIntent::Choose(change), RowEvent::Activated) => {
                out.actions.push(ScreenAction::SettingChangeRequested(change.clone()));
            }
            (RowIntent::Toggle(target), RowEvent::SwitchToggled { to }) => {
                out.actions
                    .push(ScreenAction::SettingChangeRequested(target.change_for(to)));
            }
            (RowIntent::Slider { target, .. }, RowEvent::SliderValueTapped) => {
                out.actions.push(ScreenAction::SettingsSliderKeyboardRequested(*target));
            }
            // Тап по дорожке: значение под пальцем сразу видно и уходит один раз (если отличается от подтверждённого).
            (RowIntent::Slider { target, confirmed }, RowEvent::SliderChanged { fraction }) => {
                let tapped = target.value_at_fraction(fraction);
                if let Some(change) = sliders.drafts.commit(tapped, *confirmed, sliders.watermark) {
                    out.actions.push(ScreenAction::SettingChangeRequested(change));
                }
            }
            (RowIntent::RequestSafPicker(target), RowEvent::Activated) => {
                out.actions.push(ScreenAction::SafPickerRequested(*target));
            }
            (RowIntent::ClearJournals, RowEvent::Activated) => {
                out.actions.push(ScreenAction::ClearJournalsTapped);
            }
            (RowIntent::ClearScenes, RowEvent::Activated) => {
                out.actions.push(ScreenAction::ClearScenesTapped);
            }
            // Тумблер раздачи сцен: положение решает редьюсер (состояние экрана), поэтому `to` не нужен.
            (RowIntent::SceneSharing, RowEvent::SwitchToggled { .. }) => {
                out.actions.push(ScreenAction::SceneSharingTapped);
            }
            // Строка-уведомление не нажимается; остальные сочетания несовместимы с видом аксессуара.
            (RowIntent::Inert, _)
            | (
                RowIntent::Open(_)
                | RowIntent::Choose(_)
                | RowIntent::RequestSafPicker(_)
                | RowIntent::ClearJournals
                | RowIntent::ClearScenes,
                RowEvent::SwitchToggled { .. } | RowEvent::SliderValueTapped | RowEvent::SliderChanged { .. },
            )
            | (
                RowIntent::Toggle(_) | RowIntent::SceneSharing,
                RowEvent::Activated | RowEvent::SliderValueTapped | RowEvent::SliderChanged { .. },
            )
            | (RowIntent::Slider { .. }, RowEvent::Activated | RowEvent::SwitchToggled { .. }) => {}
        }
    }

    fn draw(&self, ctx: &Ctx<'_>, layers: &mut DrawLayers) -> Result<(), WidgetError> {
        let screen = ctx.geometry.screen();
        layers.push(
            Layer::Backdrop,
            rect_item(screen, PAGE_BACKGROUND, Opacity::OPAQUE, ctx.px),
        );
        let window_px = PxRect::new(
            PxPoint::new(ctx.px.px(self.window.min_x()), ctx.px.px(self.window.min_y())),
            PxSize::new(ctx.px.px(self.window.size.width), ctx.px.px(self.window.size.height)),
        );
        let mut items: Vec<DrawItem> = Vec::new();
        for group in &self.groups {
            // Группы вне окна не рисуются: страница длинная, на экране их пара.
            let frame = group.layout().frame;
            if frame.max_y() <= self.window.min_y() || frame.min_y() >= self.window.max_y() {
                continue;
            }
            let visuals = group.visuals(ctx.now);
            items.extend(
                list_group_items(group.layout(), &visuals, ctx.tokens, ctx.px).map_err(element("группа настроек"))?,
            );
        }
        layers.push_clipped(Layer::Content, window_px, items);
        // Шапка непрозрачна, в том числе под строкой состояния: содержимое уезжает под неё.
        let header_area = Rect::from_xywh(0.0, 0.0, screen.size.width, self.header_bottom_pt);
        layers.push(
            Layer::Content,
            rect_item(header_area, PAGE_BACKGROUND, Opacity::OPAQUE, ctx.px),
        );
        let header_items = navigation_header_items(self.header.layout(), self.header.back_state(), ctx.tokens, ctx.px)
            .map_err(element("шапка настроек"))?;
        layers.extend(Layer::Content, header_items);
        Ok(())
    }
}
