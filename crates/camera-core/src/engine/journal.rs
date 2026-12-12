//! Отдача записей движка камеры в журнал («чёрный ящик», план flight-recorder).
//!
//! Движок — владелец двух фактов, которых больше никто не видит: завершённая смена объектива
//! (`CameraEvent::LensSwitched`) и откат частоты потока (`CameraEvent::StreamDegraded`). События движка
//! читают только сценарии (`drain_events` разрушающий), поэтому в журнал их отдаёт сам движок — в месте,
//! где факт рождается, а не потребитель потом.
//!
//! Инварианты:
//! * журнал только наблюдает: у движка нет ни одной ветки, зависящей от того, включён ли журнал;
//! * отдача не ждёт (`JournalSink::emit_base` — атомарная проверка + `try_send`), движок крутится на потоке
//!   камеры, и журнал его не тормозит;
//! * по умолчанию приёмник выключен (`JournalSink::disabled()`): без `CameraEngine::with_journal` записей нет.

use camera_contract::ids::LensRole;
use frame_journal::JournalSink;
use frame_journal::record::{ActionRecord, BaseRecord, EventRecord, StaticLabel};

use crate::backend::ConfigureFailure;

/// Приёмник журнала внутри движка и два намерения отдачи.
#[derive(Debug, Default)]
pub(super) struct EngineJournal {
    sink: JournalSink,
}

impl EngineJournal {
    pub(super) fn new(sink: JournalSink) -> Self {
        Self { sink }
    }

    /// Смена объектива завершена: первый кадр камеры `to` пришёл.
    ///
    /// Возврат на тот же объектив (`from == to`, откат отменённой или провалившейся смены) сменой не
    /// считается — так же, как в счётчике `switches_completed`, — и записи не даёт.
    pub(super) fn lens_switched(&self, from: LensRole, to: LensRole) {
        if from == to {
            return;
        }
        self.sink.emit_base(|| {
            BaseRecord::Action(ActionRecord::LensSwitched {
                camera: StaticLabel::new(to.name()),
            })
        });
    }

    /// Частота потока откатилась на запасную из-за отказа `failure`.
    pub(super) fn stream_degraded(&self, failure: &ConfigureFailure) {
        self.sink.emit_base(|| {
            BaseRecord::Event(EventRecord::StreamDegraded {
                reason: Some(StaticLabel::new(failure.journal_label())),
            })
        });
    }
}
