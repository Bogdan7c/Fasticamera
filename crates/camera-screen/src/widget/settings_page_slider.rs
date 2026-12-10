//! Временное значение встроенных ползунков страницы настроек: ручка идёт за пальцем сразу, а настройка
//! записывается **один раз** — по отпусканию (или по тапу по дорожке).
//!
//! # Почему так
//! Раньше каждый шаг перетаскивания уходил владельцу настроек (`SettingChangeRequested` → применение → запись на
//! диск → снимок), а ручка двигалась только после снимка: задержка, рывки и шторм записей. Теперь:
//! * пока палец на дорожке, значение живёт здесь ([`DraftPhase::Dragging`]) и наружу не уходит;
//! * по отпусканию уходит одно изменение, если значение отличается от подтверждённого снимком;
//! * до подтверждения ([`DraftPhase::AwaitingConfirmation`]) страница показывает отправленное значение, чтобы
//!   ручка не прыгала назад к старому снимку; снимает это только снимок, **пришедший после отправки и несущий отправленное значение**, или
//!   отказ владельца. Чужой (старый, пришедший по другой правке) снимок отправленное не снимает: иначе ручка
//!   прыгала бы назад к значению, которое владелец ещё не успел заменить.
//!
//! Живого предпросмотра усиления звука нет и не нужно: пока страница открыта, камера и запись на паузе
//! (решение 350), слушать нечего. Поэтому все три ползунка одинаково пишутся только по отпусканию.
//!
//! Черновик ключуется параметром ([`SliderTarget`]), а не номером строки: смена сноски или фактов перестраивает
//! страницу, номера строк при этом не переживают, а параметр — да. У каждого ползунка свой черновик: отпустили
//! один и сразу взялись за другой — ожидание первого не затирается.
//!
//! Пока отправленное значение не подтверждено, новое значение сравнивается **с ним**, а не с устаревшим снимком:
//! 35 → 80 (отпустили) → снова 35 до прихода снимка должно уйти владельцу, иначе в итоге останется 80.

use settings_contract::SettingChange;
use ui_core::geometry::Point;
use ui_core::gesture::{GestureData, GestureEvent, GestureState};
use ui_kit::environment::PageEnvironment;
use ui_kit::list::{RowAccessory, RowSpec, SliderState};

use super::super::error::{WidgetError, element};
use super::super::intent::ScreenGesture;
use super::super::{Ctx, Outputs};
use super::{BuiltPage, PressedRow};
use crate::action::ScreenAction;
use crate::settings_page::{RowIntent, SliderTarget, SliderValue};

/// Что известно о настройках в момент последней сверки: с этим сравнивается «ответил ли владелец на отправленное».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SettingsWatermark {
    /// Сколько изменений владелец отверг за жизнь экрана.
    pub(super) rejected_changes: u32,
    /// Сколько снимков настроек экран принял к этому моменту.
    pub(super) accepted_snapshots: u64,
}

/// Значение, отправленное владельцу настроек и ещё не подтверждённое снимком.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Unconfirmed {
    value: SliderValue,
    /// Сколько отказов владельца было в момент отправки: рост числа отказов снимает ожидание.
    sent_after: SettingsWatermark,
}

impl Unconfirmed {
    /// Ожидание закончено: владелец что-то отверг либо ПОСЛЕ отправки пришёл снимок с отправленным значением.
    ///
    /// «После отправки» важно: подтверждённое значение в снимке до отправки может случайно совпасть с
    /// отправленным (тянули 0 → 100 → снова 0, пока снимок ещё показывает 0), и это не ответ владельца.
    fn is_settled(self, confirmed: Option<SliderValue>, now: SettingsWatermark) -> bool {
        let rejected = now.rejected_changes != self.sent_after.rejected_changes;
        let confirmed_after_send =
            now.accepted_snapshots > self.sent_after.accepted_snapshots && confirmed == Some(self.value);
        rejected || confirmed_after_send
    }
}

/// Стадия временного значения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DraftPhase {
    /// Палец ведёт ручку; наружу ничего не уходило. `unconfirmed` — отправленное раньше и ещё не подтверждённое
    /// значение этого же ползунка: с ним, а не со старым снимком, сравнивается значение при отпускании.
    Dragging { unconfirmed: Option<Unconfirmed> },
    /// Изменение отправлено; ждём снимок с этим значением или отказ.
    AwaitingConfirmation(Unconfirmed),
}

/// Временное значение одного ползунка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SliderDraft {
    /// Что показывать в строке: значение под пальцем или отправленное.
    value: SliderValue,
    phase: DraftPhase,
}

impl SliderDraft {
    /// Отправленное и ещё не подтверждённое значение этого ползунка (в любой стадии).
    fn unconfirmed(self) -> Option<Unconfirmed> {
        match self.phase {
            DraftPhase::Dragging { unconfirmed } => unconfirmed,
            DraftPhase::AwaitingConfirmation(unconfirmed) => Some(unconfirmed),
        }
    }

    /// Черновик, в котором остаётся только ожидание отправленного (палец оторван без новой отправки).
    fn back_to_unconfirmed(self) -> Option<Self> {
        self.unconfirmed().map(|unconfirmed| Self {
            value: unconfirmed.value,
            phase: DraftPhase::AwaitingConfirmation(unconfirmed),
        })
    }
}

/// Временные значения ползунков поверх подтверждённого снимка: не больше одного черновика на ползунок.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct SliderDrafts {
    drafts: Vec<SliderDraft>,
}

impl SliderDrafts {
    fn draft_of(&self, target: SliderTarget) -> Option<SliderDraft> {
        self.drafts.iter().copied().find(|draft| draft.value.target() == target)
    }

    /// Кладёт черновик на место прежнего черновика того же ползунка (или `None` — убирает его).
    fn put(&mut self, target: SliderTarget, draft: Option<SliderDraft>) {
        self.drafts.retain(|existing| existing.value.target() != target);
        self.drafts.extend(draft);
    }

    /// Палец взял дорожку (или ведёт её дальше): показываем значение под пальцем, наружу ничего не отправляем.
    /// Ещё не подтверждённая отправка этого ползунка запоминается, чтобы отпускание сравнивалось с ней.
    pub(super) fn drag_to(&mut self, value: SliderValue) {
        let target = value.target();
        let unconfirmed = self.draft_of(target).and_then(SliderDraft::unconfirmed);
        self.put(
            target,
            Some(SliderDraft {
                value,
                phase: DraftPhase::Dragging { unconfirmed },
            }),
        );
    }

    /// Ползунок, который сейчас ведёт палец (проба тестов).
    #[cfg(test)]
    pub(super) fn dragging_target(&self) -> Option<SliderTarget> {
        self.dragging_draft().map(|draft| draft.value.target())
    }

    fn dragging_draft(&self) -> Option<SliderDraft> {
        self.drafts
            .iter()
            .copied()
            .find(|draft| matches!(draft.phase, DraftPhase::Dragging { .. }))
    }

    /// Палец отпущен: одно изменение, если значение отличается от последнего известного владельцу — отправленного
    /// и ещё не подтверждённого, а при его отсутствии подтверждённого снимком (`confirmed`).
    /// Совпало — палец просто снимается (страница уже показывает это значение).
    pub(super) fn finish_drag(
        &mut self,
        confirmed: SliderValue,
        watermark: SettingsWatermark,
    ) -> Option<SettingChange> {
        let draft = self.dragging_draft()?;
        self.commit(draft.value, confirmed, watermark)
    }

    /// Жест сорвался (отмена ареной, пропажа строки): значение под пальцем забывается без отправки; ожидание
    /// ранее отправленного значения того же ползунка остаётся.
    pub(super) fn cancel_drag(&mut self) {
        if let Some(draft) = self.dragging_draft() {
            self.put(draft.value.target(), draft.back_to_unconfirmed());
        }
    }

    /// Значение под пальцем или тап по дорожке: отправляется сразу, если отличается от последнего известного
    /// владельцу значения этого ползунка — отправленного и не подтверждённого, иначе подтверждённого снимком.
    /// Сравнение со снимком, а не с прошлым жестом: повторный тап в ту же точку после ввода с клавиатуры снова
    /// срабатывает.
    pub(super) fn commit(
        &mut self,
        value: SliderValue,
        confirmed: SliderValue,
        watermark: SettingsWatermark,
    ) -> Option<SettingChange> {
        let target = value.target();
        let previous = self.draft_of(target);
        let last_known = previous
            .and_then(SliderDraft::unconfirmed)
            .map_or(confirmed, |unconfirmed| unconfirmed.value);
        if value == last_known {
            self.put(target, previous.and_then(SliderDraft::back_to_unconfirmed));
            return None;
        }
        self.put(
            target,
            Some(SliderDraft {
                value,
                phase: DraftPhase::AwaitingConfirmation(Unconfirmed {
                    value,
                    sent_after: watermark,
                }),
            }),
        );
        Some(value.change())
    }

    /// Что показывать в строке ползунка `target`, у которого подтверждено `confirmed`.
    pub(super) fn displayed_value(&self, target: SliderTarget, confirmed: SliderValue) -> SliderValue {
        self.draft_of(target).map_or(confirmed, |draft| draft.value)
    }

    /// Сверка с владельцем настроек: отправленное значение перестаёт показываться, когда снимок его подтвердил
    /// (`confirmed_of` — значение ползунка в последнем снимке) или владелец что-то отверг. Снимок с другим
    /// значением ожидание не снимает: он мог выйти до отправленной правки, а ответ на неё ещё в пути.
    pub(super) fn settle(
        &mut self,
        confirmed_of: impl Fn(SliderTarget) -> Option<SliderValue>,
        now: SettingsWatermark,
    ) {
        let settled_drafts = std::mem::take(&mut self.drafts);
        self.drafts = settled_drafts
            .into_iter()
            .filter_map(|draft| {
                let confirmed = confirmed_of(draft.value.target());
                match draft.phase {
                    DraftPhase::Dragging { unconfirmed } => {
                        let still_waiting = unconfirmed.filter(|sent| !sent.is_settled(confirmed, now));
                        Some(SliderDraft {
                            phase: DraftPhase::Dragging {
                                unconfirmed: still_waiting,
                            },
                            ..draft
                        })
                    }
                    DraftPhase::AwaitingConfirmation(sent) => (!sent.is_settled(confirmed, now)).then_some(draft),
                }
            })
            .collect();
    }
}

/// Что нужно обработчикам жестов для ползунков: черновик значения и отметка последней сверки с настройками.
pub(super) struct SliderInput<'a> {
    pub(super) drafts: &'a mut SliderDrafts,
    pub(super) watermark: SettingsWatermark,
}

/// Строки-ползунки страницы: жест по дорожке и показ значений (подтверждённых или под пальцем).
impl BuiltPage {
    /// Горизонтальный жест по дорожке: ручка идёт за пальцем (черновик), настройка уходит один раз по отпусканию.
    pub(super) fn handle_slider_pan(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        sliders: &mut SliderInput<'_>,
        out: &mut Outputs,
    ) -> Result<(), WidgetError> {
        if event.state == GestureState::Began {
            self.active_slider = self.slider_row_for_pan(event.data);
        }
        let Some(active) = self
            .active_slider
            .and_then(|row| self.slider_row(row).map(|slider| (row, slider)))
        else {
            // Строки уже нет (страницу перестроили посреди жеста): значение под пальцем забывается без отправки.
            if matches!(
                event.state,
                GestureState::Ended | GestureState::Cancelled | GestureState::Failed
            ) {
                sliders.drafts.cancel_drag();
                self.active_slider = None;
            }
            return Ok(());
        };
        let (row, (target, confirmed)) = active;
        if matches!(
            event.state,
            GestureState::Began | GestureState::Changed | GestureState::Ended
        ) && let Some(position) = event.data.position()
            && let Some(group) = self.groups.get(row.group)
        {
            let fraction = group
                .slider_fraction_for_x(row.row, position.x)
                .map_err(element("дорожка ползунка"))?;
            sliders.drafts.drag_to(target.value_at_fraction(fraction));
        }
        match event.state {
            GestureState::Ended => {
                if let Some(change) = sliders.drafts.finish_drag(confirmed, sliders.watermark) {
                    out.actions.push(ScreenAction::SettingChangeRequested(change));
                }
                self.active_slider = None;
            }
            GestureState::Cancelled | GestureState::Failed => {
                sliders.drafts.cancel_drag();
                self.active_slider = None;
            }
            _ => {}
        }
        Ok(())
    }

    /// Параметр и подтверждённое значение строки-ползунка `row` (`None` — строка не ползунок или её нет).
    fn slider_row(&self, row: PressedRow) -> Option<(SliderTarget, SliderValue)> {
        match self.content.groups.get(row.group)?.rows.get(row.row)?.intent {
            RowIntent::Slider { target, confirmed } => Some((target, confirmed)),
            _ => None,
        }
    }

    /// Рисует в строках-ползунках желаемое значение — подтверждённое снимком или черновик под пальцем. Строка
    /// пересчитывается на месте (название и значение подгоняются вместе) только когда показ действительно меняется.
    pub(super) fn show_slider_values(&mut self, drafts: &SliderDrafts, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        let screen = ctx.geometry.screen();
        let environment = PageEnvironment {
            element: ctx.environment(screen.size.height),
            scale: ctx.px,
        };
        let values = &ctx.config.settings_page.text.video.values;
        for (group_index, group_content) in self.content.groups.iter().enumerate() {
            for (row_index, row) in group_content.rows.iter().enumerate() {
                let RowIntent::Slider { target, confirmed } = row.intent else {
                    continue;
                };
                let wanted = drafts.displayed_value(target, confirmed);
                let shown = self
                    .shown_sliders
                    .iter()
                    .find(|(shown_target, _)| *shown_target == target);
                if shown.is_some_and(|(_, value)| *value == wanted) {
                    continue;
                }
                let value_text = wanted.value_text(values);
                let spec = RowSpec {
                    label: &row.label,
                    value: Some(&value_text),
                    accessory: RowAccessory::Slider(SliderState::from_fraction(wanted.fraction())),
                };
                if let Some(group) = self.groups.get_mut(group_index) {
                    group
                        .update_slider_row_in_place(row_index, &spec, &environment)
                        .map_err(element("ползунок настроек"))?;
                }
                self.shown_sliders.retain(|(shown_target, _)| *shown_target != target);
                self.shown_sliders.push((target, wanted));
            }
        }
        Ok(())
    }

    fn slider_row_for_pan(&self, data: GestureData) -> Option<PressedRow> {
        let touch_down = match data {
            GestureData::Pan {
                position, translation, ..
            } => Point::new(
                position.x - translation.from_touch_down.dx,
                position.y - translation.from_touch_down.dy,
            ),
            _ => data.position()?,
        };
        if !self.window.contains(touch_down) {
            return None;
        }
        self.groups
            .iter()
            .enumerate()
            .find_map(|(group, list)| list.slider_row_at(touch_down).map(|row| PressedRow { group, row }))
    }
}

#[cfg(test)]
mod tests {
    use video_contract::StabilizationSensitivity;

    use super::*;

    fn sensitivity(value: u8) -> SliderValue {
        SliderValue::Sensitivity(StabilizationSensitivity::try_from(value).expect("в диапазоне"))
    }

    const START: SettingsWatermark = SettingsWatermark {
        rejected_changes: 0,
        accepted_snapshots: 0,
    };
    /// Прошёл один снимок после отправки.
    const AFTER_SNAPSHOT: SettingsWatermark = SettingsWatermark {
        rejected_changes: 0,
        accepted_snapshots: 1,
    };

    #[test]
    fn a_drag_sends_nothing_until_release_and_then_exactly_one_change() {
        let mut drafts = SliderDrafts::default();
        for step in [40, 45, 50, 55] {
            drafts.drag_to(sensitivity(step));
            assert_eq!(
                drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(35)),
                sensitivity(step),
                "ручка идёт за пальцем без подтверждения"
            );
        }
        let sent = drafts.finish_drag(sensitivity(35), START);
        assert_eq!(sent, Some(sensitivity(55).change()));
        assert_eq!(
            drafts.finish_drag(sensitivity(35), START),
            None,
            "второго изменения нет"
        );
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(35)),
            sensitivity(55),
            "до подтверждения показывается отправленное, а не старый снимок"
        );
    }

    #[test]
    fn releasing_on_the_confirmed_value_sends_nothing() {
        let mut drafts = SliderDrafts::default();
        drafts.drag_to(sensitivity(35));
        assert_eq!(drafts.finish_drag(sensitivity(35), START), None);
        assert_eq!(drafts.dragging_target(), None);
    }

    #[test]
    fn a_repeat_tap_at_the_same_value_is_sent_again_once_the_confirmed_value_moved_away() {
        let mut drafts = SliderDrafts::default();
        assert_eq!(
            drafts.commit(sensitivity(80), sensitivity(35), START),
            Some(sensitivity(80).change())
        );
        // Снимок подтвердил 80, потом клавиатура поставила 20 — тот же тап в 80 снова должен уйти.
        drafts.settle(|_| Some(sensitivity(80)), AFTER_SNAPSHOT);
        assert_eq!(
            drafts.commit(sensitivity(80), sensitivity(20), START),
            Some(sensitivity(80).change())
        );
    }

    #[test]
    fn a_rejection_drops_the_sent_value_and_the_confirmed_one_shows_again() {
        let mut drafts = SliderDrafts::default();
        drafts.commit(sensitivity(80), sensitivity(35), START);
        drafts.settle(|_| Some(sensitivity(35)), AFTER_SNAPSHOT);
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(35)),
            sensitivity(80),
            "ответа ещё нет — держим отправленное"
        );
        let rejected = SettingsWatermark {
            rejected_changes: 1,
            accepted_snapshots: 0,
        };
        drafts.settle(|_| Some(sensitivity(35)), rejected);
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(35)),
            sensitivity(35)
        );
    }

    #[test]
    fn a_cancelled_drag_is_forgotten_without_sending() {
        let mut drafts = SliderDrafts::default();
        drafts.drag_to(sensitivity(90));
        drafts.cancel_drag();
        assert_eq!(drafts.finish_drag(sensitivity(35), START), None);
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(35)),
            sensitivity(35)
        );
    }

    #[test]
    fn a_draft_of_one_slider_does_not_show_on_another() {
        let mut drafts = SliderDrafts::default();
        drafts.drag_to(sensitivity(90));
        let gain = SliderValue::AudioGain(video_contract::AudioGainDb::default());
        assert_eq!(drafts.displayed_value(SliderTarget::VideoAudioGainDb, gain), gain);
    }

    #[test]
    fn a_snapshot_that_still_holds_the_old_value_is_not_the_answer_even_if_it_equals_the_sent_value() {
        let mut drafts = SliderDrafts::default();
        // Подтверждено 0, ушло 100, потом снова 0 (владелец ещё держит 100): снимок со старым 0 — не ответ.
        drafts.commit(sensitivity(100), sensitivity(0), START);
        assert_eq!(
            drafts.commit(sensitivity(0), sensitivity(0), START),
            Some(sensitivity(0).change()),
            "сравнение с отправленным 100, а не с устаревшим снимком"
        );
        drafts.settle(|_| Some(sensitivity(0)), START);
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(0)),
            sensitivity(0)
        );
        drafts.settle(|_| Some(sensitivity(100)), AFTER_SNAPSHOT);
        assert_eq!(
            drafts.dragging_target(),
            None,
            "снимок с чужим значением не снимает ожидание и не создаёт жест"
        );
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(100)),
            sensitivity(0),
            "снимок 100 не отвечает на отправленное 0: ручка не прыгает"
        );
        drafts.settle(|_| Some(sensitivity(0)), AFTER_SNAPSHOT);
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(77)),
            sensitivity(77),
            "снимок с отправленным значением после отправки снял ожидание"
        );
    }

    #[test]
    fn two_sliders_wait_independently_and_cancelling_one_keeps_the_other() {
        let mut drafts = SliderDrafts::default();
        let gain = SliderValue::AudioGain(video_contract::AudioGainDb::MAX);
        let gain_confirmed = SliderValue::AudioGain(video_contract::AudioGainDb::default());
        drafts.commit(sensitivity(80), sensitivity(35), START);
        drafts.drag_to(gain);
        drafts.cancel_drag();
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(35)),
            sensitivity(80)
        );
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoAudioGainDb, gain_confirmed),
            gain_confirmed
        );
        // Отпускание второго ползунка отправляет своё и не трогает ожидание первого.
        assert_eq!(drafts.commit(gain, gain_confirmed, START), Some(gain.change()));
        assert_eq!(
            drafts.displayed_value(SliderTarget::VideoStabilizationSensitivity, sensitivity(35)),
            sensitivity(80)
        );
    }
}
