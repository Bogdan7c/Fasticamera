//! Отложенные возвраты: всё, что надо вернуть производителю, но нельзя делать под замком хаба.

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
}

impl Deferred {
    pub(super) fn release_unused_later(&mut self, lease: RawFrameLease) {
        self.unused_leases.push(lease);
    }

    pub(super) fn return_untouched_later(&mut self, frame: Box<dyn ProducerFrame>) {
        self.untouched_frames.push(frame);
    }

    /// Выполняет все возвраты. Зовётся строго без замка хаба.
    pub(super) fn finish(mut self) {
        self.run_returns();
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
