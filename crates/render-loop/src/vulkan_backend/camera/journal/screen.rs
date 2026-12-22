//! Записи экрана: `screen_tick` на КАЖДЫЙ тик, который дошёл до бэкенда показа, и `screen_presented` на каждую
//! запись реального времени показа.
//!
//! # Откуда берутся факты тика
//! Исход тика ([`PresentOutcome`]) бэкенд сообщает потоку одним значением, и часть различий в нём слита:
//! «показ отложен» и «показан» оба — `Presented`; «экран занят» и «прошлый показ ещё ждёт GPU» оба — `TimedOut`.
//! Эти различия рождаются глубже (сессия камеры знает, отложен ли показ, и какой кадр камеры в картинке; кадр
//! экрана знает причину пропуска), поэтому места рождения кладут факты в [`ScreenJournalState`], а обёртка тика
//! (`AttachedDisplay::render_and_present`) забирает их и отдаёт запись. Факты живут ровно один тик.
//!
//! # Поколение swapchain
//! Номера показов (`present_id`) начинаются заново при каждом пересоздании цепочки и новой surface, поэтому
//! запись несёт `swapchain_gen`, растущий на всё время жизни бэкенда (состояние лежит в статистике видоискателя,
//! которая переживает surface).
//!
//! # Часы
//! Реальные времена показа драйвер даёт на `CLOCK_MONOTONIC`, а метки журнала и время сенсора — `BOOTTIME`.
//! В записи `screen_presented` время переводится на `BOOTTIME` (сдвиг между часами читается в момент отдачи).
//!
//! # Чего здесь нет
//! Тик, пропущенный потоком до бэкенда (сход на ближнюю линию пейсинга, уничтожение surface на подходе), в схеме
//! v1 исхода не имеет и записи не получает: в бэкенд он не доходит.

use frame_journal::record::{BaseRecord, ScreenPresentedRecord, ScreenTickOutcome, ScreenTickRecord};
use gpu_vulkan::swapchain::PastPresentation;

use super::RenderJournal;
use crate::backend::PresentOutcome;
use shell_contract::time_source::TimeSource;

/// Почему тик вернул `TimedOut` (их различает только место рождения).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend) enum TickCause {
    /// Картинка swapchain не освободилась за бюджет acquire (экран занят).
    ScreenBusy,
    /// Прошлый кадр экрана ещё ждёт готовности GPU, чтобы уйти на показ.
    PreviousPresentPending,
}

/// Показ, на который тик отдал кадр.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend) struct PresentedTick {
    /// Номер показа (как в записях времени показа драйвера).
    pub present_id: u32,
    /// Показ отдан не сразу: он ждёт готовности кадра на GPU.
    pub deferred: bool,
}

/// Кадр камеры, который виден в картинке тика.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend) struct ShownFrame {
    /// Наш порядковый номер кадра.
    pub seq: u64,
    /// Метка сенсора кадра, нс.
    pub sensor_ns: i64,
}

/// Факты одного тика, собранные местами рождения.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend) struct TickFacts {
    cause: Option<TickCause>,
    presented: Option<PresentedTick>,
    shown: Option<ShownFrame>,
}

/// Состояние записей экрана внутри [`RenderJournal`].
#[derive(Debug, Default)]
pub(in crate::vulkan_backend) struct ScreenJournalState {
    /// Поколение swapchain: 0 — цепочки ещё не было, дальше растёт на каждое создание и пересоздание.
    swapchain_gen: u64,
    /// Факты текущего тика.
    tick: TickFacts,
    /// Последний кадр, который тик показал НОВЫМ (фото-режим): пока видеопуть не взведён, повторная компоновка
    /// показывает именно его.
    last_new_frame: Option<ShownFrame>,
}

/// Исход тика для записи по исходу бэкенда и собранным фактам.
pub(in crate::vulkan_backend) fn screen_tick_outcome(outcome: &PresentOutcome, facts: &TickFacts) -> ScreenTickOutcome {
    match outcome {
        PresentOutcome::Presented => match facts.presented {
            Some(presented) if presented.deferred => ScreenTickOutcome::Deferred,
            _ => ScreenTickOutcome::Presented,
        },
        PresentOutcome::SkippedUnchanged => ScreenTickOutcome::SkippedUnchanged,
        PresentOutcome::DisplaySuppressed => ScreenTickOutcome::Suppressed,
        PresentOutcome::NeedsRecreate => ScreenTickOutcome::NeedsRecreate,
        PresentOutcome::SurfaceLost => ScreenTickOutcome::SurfaceLost,
        PresentOutcome::TimedOut => match facts.cause {
            Some(TickCause::PreviousPresentPending) => ScreenTickOutcome::SkippedPreviousPresentPending,
            // Другой причины у таймаута нет; без названной места рождения это «экран занят».
            Some(TickCause::ScreenBusy) | None => ScreenTickOutcome::SkippedScreenBusy,
        },
        PresentOutcome::Failed(_) => ScreenTickOutcome::Failed,
    }
}

/// Запись `screen_tick` по номеру тика, поколению цепочки, исходу и фактам (чистая функция: проверяется без GPU).
pub(in crate::vulkan_backend) fn screen_tick_record(
    tick: u64,
    swapchain_gen: u64,
    outcome: &PresentOutcome,
    facts: &TickFacts,
) -> ScreenTickRecord {
    let tick_outcome = screen_tick_outcome(outcome, facts);
    // Номер показа и показанный кадр имеют смысл только у тика, ушедшего в показ.
    let went_to_present = matches!(tick_outcome, ScreenTickOutcome::Presented | ScreenTickOutcome::Deferred);
    let presented = facts.presented.filter(|_| went_to_present);
    let shown = facts.shown.filter(|_| went_to_present);
    ScreenTickRecord {
        tick,
        outcome: tick_outcome,
        swapchain_gen,
        present_id: presented.map(|presented| u64::from(presented.present_id)),
        shown_seq: shown.map(|shown| shown.seq),
        shown_sensor_ns: shown.map(|shown| shown.sensor_ns),
    }
}

/// Запись `screen_presented` по записи времени показа драйвера. `boottime_minus_monotonic_ns` — сдвиг между
/// часами `BOOTTIME` и `MONOTONIC` в момент отдачи.
pub(in crate::vulkan_backend) fn screen_presented_record(
    past: &PastPresentation,
    swapchain_gen: u64,
    boottime_minus_monotonic_ns: i64,
) -> ScreenPresentedRecord {
    ScreenPresentedRecord {
        swapchain_gen,
        present_id: u64::from(past.present_id),
        actual_ns: past.actual.as_nanos().saturating_add(boottime_minus_monotonic_ns),
        desired_ns: past
            .desired
            .map(|desired| desired.as_nanos().saturating_add(boottime_minus_monotonic_ns)),
    }
}

/// Сдвиг `BOOTTIME − MONOTONIC` сейчас, нс. Оба чтения — из часов порта: метки журнала живут на его шкале.
/// `None` — часы не прочитались.
fn boottime_minus_monotonic_now(time: &dyn TimeSource) -> Option<i64> {
    let monotonic = time.monotonic().ok()?.as_nanos();
    let boottime = time.boottime().ok()?.as_nanos();
    Some(boottime.saturating_sub(monotonic))
}

impl RenderJournal {
    /// Создана новая цепочка показа (новая surface или пересоздание): номера показов начинаются заново.
    pub(in crate::vulkan_backend) fn begin_swapchain(&mut self) {
        self.screen.swapchain_gen = self.screen.swapchain_gen.saturating_add(1);
    }

    /// Место рождения назвало причину пропуска тика.
    pub(in crate::vulkan_backend) fn note_tick_cause(&mut self, cause: TickCause) {
        self.screen.tick.cause = Some(cause);
    }

    /// Тик ушёл в показ `presented`; `shown` — кадр камеры в его картинке (`None` — кадра камеры на экране нет).
    pub(in crate::vulkan_backend) fn note_tick_presented(
        &mut self,
        presented: PresentedTick,
        shown: Option<ShownFrame>,
    ) {
        self.screen.tick.presented = Some(presented);
        self.screen.tick.shown = shown;
    }

    /// Тик показал кадр камеры новым (фото-режим): повторная компоновка до взвода видео покажет его же.
    pub(in crate::vulkan_backend) fn note_new_frame_shown(&mut self, frame: ShownFrame) {
        self.screen.last_new_frame = Some(frame);
    }

    /// Последний кадр, показанный новым (см. [`Self::note_new_frame_shown`]).
    pub(in crate::vulkan_backend) fn last_new_frame_shown(&self) -> Option<ShownFrame> {
        self.screen.last_new_frame
    }

    /// Тик закончен: запись `screen_tick`, факты тика забываются (в любом состоянии приёмника).
    pub(in crate::vulkan_backend) fn emit_screen_tick(&mut self, tick: u64, outcome: &PresentOutcome) {
        let facts = std::mem::take(&mut self.screen.tick);
        let swapchain_gen = self.screen.swapchain_gen;
        self.sink
            .emit_base(|| BaseRecord::ScreenTick(screen_tick_record(tick, swapchain_gen, outcome, &facts)));
    }

    /// Система сообщила реальное время показа: запись `screen_presented`.
    pub(in crate::vulkan_backend) fn emit_screen_presented(&self, past: &PastPresentation, time: &dyn TimeSource) {
        if !self.sink.is_base_active() {
            return;
        }
        let Some(offset) = boottime_minus_monotonic_now(time) else {
            tracing::warn!(
                target: "fasticamera::render::journal",
                present_id = past.present_id,
                "часы порта не прочитались: время показа не записано в журнал"
            );
            return;
        };
        let swapchain_gen = self.screen.swapchain_gen;
        self.sink
            .emit_base(|| BaseRecord::ScreenPresented(screen_presented_record(past, swapchain_gen, offset)));
    }
}

#[cfg(test)]
mod tests {
    use shell_contract::clock::BoottimeNanos;
    use shell_contract::time_source::fake::ManualTimeSource;

    use shell_contract::clock::MonotonicNanos;

    use super::*;
    use crate::backend::BackendError;

    fn past(present_id: u32, desired: Option<i64>, actual: i64) -> PastPresentation {
        PastPresentation {
            present_id,
            desired: desired.map(MonotonicNanos::from_nanos),
            actual: MonotonicNanos::from_nanos(actual),
            earliest: MonotonicNanos::from_nanos(actual),
            margin: std::time::Duration::ZERO,
        }
    }

    fn facts_presented(present_id: u32, deferred: bool, shown: Option<ShownFrame>) -> TickFacts {
        TickFacts {
            cause: None,
            presented: Some(PresentedTick { present_id, deferred }),
            shown,
        }
    }

    #[test]
    fn every_present_outcome_gets_the_journal_outcome_of_its_birth_place() {
        let none = TickFacts::default();
        let deferred = facts_presented(5, true, None);
        let immediate = facts_presented(6, false, None);
        let pending = TickFacts {
            cause: Some(TickCause::PreviousPresentPending),
            ..TickFacts::default()
        };
        let busy = TickFacts {
            cause: Some(TickCause::ScreenBusy),
            ..TickFacts::default()
        };
        let failed = PresentOutcome::Failed(BackendError {
            operation: "queue_present".to_owned(),
            reason: "x".to_owned(),
        });
        let cases = [
            (PresentOutcome::Presented, &immediate, ScreenTickOutcome::Presented),
            (PresentOutcome::Presented, &deferred, ScreenTickOutcome::Deferred),
            (
                PresentOutcome::SkippedUnchanged,
                &none,
                ScreenTickOutcome::SkippedUnchanged,
            ),
            (PresentOutcome::DisplaySuppressed, &none, ScreenTickOutcome::Suppressed),
            (PresentOutcome::NeedsRecreate, &none, ScreenTickOutcome::NeedsRecreate),
            (PresentOutcome::SurfaceLost, &none, ScreenTickOutcome::SurfaceLost),
            (
                PresentOutcome::TimedOut,
                &pending,
                ScreenTickOutcome::SkippedPreviousPresentPending,
            ),
            (PresentOutcome::TimedOut, &busy, ScreenTickOutcome::SkippedScreenBusy),
            (PresentOutcome::TimedOut, &none, ScreenTickOutcome::SkippedScreenBusy),
            (failed, &none, ScreenTickOutcome::Failed),
        ];
        for (outcome, facts, expected) in cases {
            assert_eq!(screen_tick_outcome(&outcome, facts), expected, "{outcome:?}");
        }
    }

    #[test]
    fn a_presented_tick_carries_its_present_id_and_shown_camera_frame() {
        let shown = ShownFrame {
            seq: 42,
            sensor_ns: 9_000,
        };
        let record = screen_tick_record(
            17,
            3,
            &PresentOutcome::Presented,
            &facts_presented(8, false, Some(shown)),
        );
        assert_eq!(
            (
                record.tick,
                record.swapchain_gen,
                record.present_id,
                record.shown_seq,
                record.shown_sensor_ns
            ),
            (17, 3, Some(8), Some(42), Some(9_000))
        );
        assert_eq!(record.outcome, ScreenTickOutcome::Presented);
    }

    #[test]
    fn a_tick_that_did_not_present_has_neither_present_id_nor_shown_frame() {
        // Факты прошлого присутствия не должны протечь в тик, который не ушёл в показ.
        let stale = facts_presented(8, false, Some(ShownFrame { seq: 1, sensor_ns: 1 }));
        let record = screen_tick_record(2, 1, &PresentOutcome::SkippedUnchanged, &stale);
        assert_eq!(
            (record.present_id, record.shown_seq, record.shown_sensor_ns),
            (None, None, None)
        );
    }

    /// Сдвиг берётся из обоих чтений часов порта, а не из настоящих часов машины.
    #[test]
    fn the_boottime_offset_comes_from_the_port_clocks() {
        let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1_000), BoottimeNanos::from_nanos(5_000));
        assert_eq!(boottime_minus_monotonic_now(time.as_ref()), Some(4_000));
        time.advance(std::time::Duration::from_secs(1));
        assert_eq!(
            boottime_minus_monotonic_now(time.as_ref()),
            Some(4_000),
            "обе шкалы идут вместе"
        );
    }

    #[test]
    fn presented_times_move_from_monotonic_to_boottime_with_the_clock_offset() {
        let record = screen_presented_record(&past(9, Some(1_000), 1_500), 2, 700);
        assert_eq!(
            (
                record.swapchain_gen,
                record.present_id,
                record.actual_ns,
                record.desired_ns
            ),
            (2, 9, 2_200, Some(1_700))
        );
        let without_desired = screen_presented_record(&past(10, None, 2_000), 2, -100);
        assert_eq!((without_desired.actual_ns, without_desired.desired_ns), (1_900, None));
    }

    #[test]
    fn swapchain_generation_only_grows_and_facts_live_one_tick() {
        let mut journal = RenderJournal::default();
        journal.begin_swapchain();
        journal.begin_swapchain();
        journal.note_tick_cause(TickCause::ScreenBusy);
        journal.emit_screen_tick(1, &PresentOutcome::TimedOut);
        assert_eq!(journal.screen.swapchain_gen, 2);
        assert_eq!(journal.screen.tick, TickFacts::default(), "факты тика забыты");
    }
}
