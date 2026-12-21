//! Входы человека с привязкой к кадру (sim-05, E135): запись действия вместе с ответом камеры, который движок обработал
//! последним, и намерение объектива «как получено».
//!
//! # Правила
//! * ключ кадра (`after`) ставит движок: только он знает, какой ответ камеры успел обработать к моменту приёма входа.
//!   Берётся последний результат кадра, который видит движок (образец — якорь `last_result` записи `ae_request`, E41);
//!   у номера кадра и метки сенсора нет нашего порядкового номера (`seq`): его ведёт поток кадров, а не движок;
//! * ключа нет, пока движок не обработал ни одного ответа (поток ещё не шёл или сессию пересоздали) или ответ не нёс
//!   метки сенсора: действие тогда пишется без `after`, как прежние записи основы, и читатель видит его место среди
//!   кадров только по сквозному номеру `n`;
//! * входы пишутся ВСЕГДА, когда журнал включён, независимо от слоёв (FR108): через `emit_base`;
//! * журнал только наблюдает (E10): ни одна ветка движка не зависит от того, что здесь записано.

use camera_contract::zoom::LensIntent;
use frame_journal::record::{ActionRecord, AnchoredAction, BaseRecord, FrameAnchor};

use super::{EngineJournal, translate};
use crate::engine::CameraEngine;

impl EngineJournal {
    /// Действие человека, которое движок принял сейчас (`cause = command`), после кадра `after` (если он известен).
    pub(super) fn emit_input_action(&self, action: ActionRecord, after: Option<FrameAnchor>) {
        self.sink.emit_base(|| match after {
            Some(anchor) => BaseRecord::AnchoredAction(AnchoredAction::after_frame(action, anchor)),
            // Без кадра запись обычная: в строке тот же `k = "action"`, поля `after` просто нет.
            None => BaseRecord::Action(action),
        });
    }

    /// Состояние действия, повторённое в начале нового файла журнала (`cause = journal_file_start`, E136).
    pub(super) fn emit_repeated_input_action(&self, action: ActionRecord, after: Option<FrameAnchor>) {
        self.sink
            .emit_base(|| BaseRecord::AnchoredAction(AnchoredAction::repeated_at_file_start(action, after)));
    }
}

impl CameraEngine {
    /// Кадр, который движок обработал последним (E135). Годится как ключ входа, только если у ответа есть метка сенсора.
    pub(in crate::engine) fn input_frame_anchor(&self) -> Option<FrameAnchor> {
        let last = self.three_a.last_seen_result()?;
        Some(FrameAnchor {
            sensor_ns: last.sensor_timestamp?.as_nanos(),
            seq: None,
            frame_number: Some(last.frame_number.0),
        })
    }

    /// Движок получил из ящика намерение объектива `received`; `previous` — предыдущее полученное (E43).
    ///
    /// Ящик сам схлопывает промежуточные значения колеса зума («последнее побеждает»), поэтому пишется то, что движок
    /// реально получил. Значение, у которого все поля (сторона, увеличение, жест, спрос на тёплые камеры) те же, что у
    /// предыдущего, записи не даёт.
    pub(in crate::engine) fn journal_lens_intent_received(&self, previous: Option<LensIntent>, received: LensIntent) {
        if !self.journal.is_base_active() {
            return;
        }
        let action = translate::lens_intent(received);
        if previous.map(translate::lens_intent) == Some(action) {
            return;
        }
        self.journal.emit_input_action(action, self.input_frame_anchor());
    }
}
