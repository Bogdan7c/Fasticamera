//! `focus_state`: план и прогресс автофокуса движка (слой `focus`).
//!
//! # Что и когда пишется
//! * при смене плана фокуса, режима потока или прогресса тапа (скан, итог): запись с причиной `changed`;
//! * повтор текущего состояния на первом событии нового файла журнала и после включения слоя (FR36).
//!
//! Движок сам вычисляет «вид» состояния ([`FocusView`]) из запроса в силе и исполнителя фокуса; журнал сравнивает вид
//! с последним записанным. Покадровое показание автофокуса HAL (`af_state`) пишет `focus_frame` потока кадров, а не
//! эта запись: поэтому смена одного только `af_state` при непрерывном AF записью `changed` не считается (иначе
//! охота фокуса давала бы десятки записей в секунду), хотя в самой записи он указан на момент записи.

use frame_journal::JournalLayer;
use frame_journal::record::{
    FocusPlanRecord, FocusProgressRecord, FocusRecord, FocusStateCause, FocusStateRecord, StreamIntent,
};

use super::EngineJournal;
use super::repeat::{RepeatLedger, RepeatReason};

/// Состояние фокуса, как его видит журнал. Копируемое значение без кучи.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::engine) struct FocusView {
    pub(in crate::engine) plan: FocusPlanRecord,
    pub(in crate::engine) capture_intent: StreamIntent,
    pub(in crate::engine) progress: FocusProgressRecord,
}

impl FocusView {
    /// Вид без показания HAL: им сравнивается «изменилось ли состояние» (см. шапку модуля).
    fn without_hal_reading(mut self) -> Self {
        if let FocusProgressRecord::Continuous { af_state } = &mut self.progress {
            *af_state = None;
        }
        self
    }
}

/// Память о записанном состоянии фокуса.
#[derive(Debug)]
pub(super) struct FocusStateJournal {
    /// Вид последней записи (без показания HAL); `None` — слой выключен или записи ещё не было.
    last_written: Option<FocusView>,
    ledger: RepeatLedger,
}

impl Default for FocusStateJournal {
    fn default() -> Self {
        Self {
            last_written: None,
            ledger: RepeatLedger::new(JournalLayer::Focus),
        }
    }
}

impl EngineJournal {
    /// Включён ли слой `focus`: пока нет, движок вид состояния даже не собирает.
    pub(in crate::engine) fn is_focus_layer_active(&self) -> bool {
        self.sink.is_layer_active(JournalLayer::Focus)
    }

    /// Слой выключен: память стёрта, чтобы включение посреди работы записало состояние заново.
    pub(in crate::engine) fn forget_focus_state(&mut self) {
        self.focus.last_written = None;
        // Проверка стирает и память повтора, если слой выключен.
        let _ = self.focus.ledger.check(&self.sink);
    }

    /// Движок сообщает текущий вид фокуса. Пишется запись `changed`, если вид изменился, или повтор (FR36), если он
    /// положен; иначе ничего. Вызывается, когда что-то могло поменяться: после отправки запроса, на результате кадра,
    /// по таймеру итога тапа.
    pub(in crate::engine) fn focus_state_observed(&mut self, view: FocusView) {
        let Some(check) = self.focus.ledger.check(&self.sink) else {
            self.focus.last_written = None;
            return;
        };
        let comparable = view.without_hal_reading();
        // «Изменилось» — только относительно уже записанного состояния: первая запись после включения слоя ничего не
        // меняла, она повторяет текущее состояние (`layer_enabled`).
        let changed = self.focus.last_written.is_some_and(|written| written != comparable);
        let cause = if changed {
            FocusStateCause::Changed
        } else {
            match check.owed {
                Some(RepeatReason::LayerEnabled) => FocusStateCause::LayerEnabled,
                Some(RepeatReason::JournalFileStart) => FocusStateCause::JournalFileStart,
                None => return,
            }
        };
        self.sink.emit_focus(|| {
            Ok(FocusRecord::FocusState(FocusStateRecord {
                cause,
                plan: view.plan,
                capture_intent: view.capture_intent,
                progress: view.progress,
            }))
        });
        self.focus.last_written = Some(comparable);
        self.focus.ledger.note_written(check);
    }
}
