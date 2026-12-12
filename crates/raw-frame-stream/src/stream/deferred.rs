//! Отложенные возвраты: всё, что надо вернуть производителю, но нельзя делать под замком хаба.
//! Туда же — строки лога о потерях камеры (печать под замком хаба держала бы колбэк камеры) и записи журнала
//! («чёрного ящика»): их отдача тоже происходит строго после отпускания замка хаба.

use frame_journal::JournalSink;

use super::camera_loss_watch::CameraLossLogEvent;
use super::journal::{DeferredJournal, JournalCollection};
use crate::lease::RawFrameLease;
use crate::producer_frame::{ProducerFrame, ReleaseFences};

/// Копилка возвратов, которую хаб собирает под замком и выполняет уже после его отпускания.
///
/// Причина: возврат буфера камере берёт замок `AImageReader` (`AImage_deleteAsync`), а колбэки
/// камеры в этот момент могут звать нас, держа тот же замок. Держать замок хаба поверх замка
/// камеры значит рисковать взаимной блокировкой — поэтому под замком мы только решаем,
/// что вернуть, а возвращаем после.
#[must_use = "возвраты надо выполнить: finish() после отпускания замка хаба"]
#[derive(Default)]
pub(super) struct Deferred {
    /// Лизинги, которых GPU не касался (вытеснены, сброшены при смене эпохи).
    unused_leases: Vec<RawFrameLease>,
    /// Кадры, которые не успели стать лизингом (чужая эпоха, остановка потока).
    untouched_frames: Vec<Box<dyn ProducerFrame>>,
    /// Строки лога о потерях камеры, решённые под замком (первая дыра отрезка, итог отрезка).
    camera_loss_log: Vec<CameraLossLogEvent>,
    /// Записи журнала, решённые под замком (кадр опубликован, камера потеряла кадры); без кучи на обычном кадре.
    journal: DeferredJournal,
}

impl Deferred {
    /// Копилка вызова хаба; `journal` — собирать ли записи журнала (подключён и включён ли он).
    pub(super) fn collecting_journal(journal: JournalCollection) -> Self {
        let mut deferred = Self::default();
        deferred.journal = DeferredJournal::collecting(journal);
        deferred
    }

    /// Записи журнала этого вызова (только для заполнения под замком).
    pub(super) fn journal_mut(&mut self) -> &mut DeferredJournal {
        &mut self.journal
    }

    /// Отдаёт накопленные записи журнала приёмнику. Зовётся строго без замка хаба, до [`Self::finish`].
    pub(super) fn emit_journal(&mut self, sink: &JournalSink) {
        self.journal.emit_to(sink);
    }

    pub(super) fn release_unused_later(&mut self, lease: RawFrameLease) {
        self.unused_leases.push(lease);
    }

    pub(super) fn return_untouched_later(&mut self, frame: Box<dyn ProducerFrame>) {
        self.untouched_frames.push(frame);
    }

    pub(super) fn log_camera_loss_later(&mut self, event: CameraLossLogEvent) {
        self.camera_loss_log.push(event);
    }

    /// Выполняет все возвраты и печатает отложенные строки лога. Зовётся строго без замка хаба.
    pub(super) fn finish(mut self) {
        self.run_returns();
        for event in std::mem::take(&mut self.camera_loss_log) {
            event.write_to_log();
        }
    }

    /// Выполняет накопленное и опустошает копилку (повторный вызов — no-op).
    fn run_returns(&mut self) {
        for lease in std::mem::take(&mut self.unused_leases) {
            lease.release_unused();
        }
        for frame in std::mem::take(&mut self.untouched_frames) {
            // GPU кадр не видел: fence-ов нет, буфер свободен сразу.
            frame.return_to_producer(ReleaseFences::default());
        }
    }
}

/// Страховка от паники: если `operation` в `StreamHub::with_state` упала до `finish()`, копилка
/// всё равно вернёт буферы камере, а не выбросит лизинги (это была бы утечка, решение 43).
///
/// Безопасность относительно замка хаба: в `with_state` `Deferred` объявлен ДО блока с guard-ом
/// замка, поэтому при раскрутке стека guard отпускается первым, а `Drop` копилки идёт уже без
/// замка хаба — тот же порядок замков, что и в штатном `finish()`.
impl Drop for Deferred {
    fn drop(&mut self) {
        self.run_returns();
    }
}
