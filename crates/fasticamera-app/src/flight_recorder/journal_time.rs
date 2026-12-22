//! Часы меток «чёрного ящика»: часы приложения, поданные журналу уже после его запуска.
//!
//! Служба журнала создаётся РАНЬШЕ приложения (она переживает отказы сборки и ловит панику запуска), а часы
//! приложения приходят только с частями платформы. Поэтому служба получает при создании эту связку, а
//! [`assemble_app`](crate::app_assembly::assemble_app) первым же шагом привязывает к ней свои часы: забыть это сборка
//! приложения не может, и экземпляр часов тот же, что у камеры и рендера. Так метки записей и метки кадров остаются на
//! одной шкале и при часах сцены (пауза, замедление). До привязки — настоящие часы устройства.

use std::sync::{Arc, OnceLock};

use frame_journal::JournalClock;
use shell_contract::time_source::SharedTimeSource;

/// Итог привязки часов приложения к журналу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalTimeAttachment {
    /// Журнал с этого момента метит записи часами приложения.
    Attached,
    /// Часы уже привязаны и не заменяются: шкала меток не должна меняться посреди файла.
    AlreadyAttached,
    /// Журнала нет — метить нечего.
    Unavailable,
}

/// Связка «служба журнала → часы приложения». Клоны делят одну привязку.
#[derive(Debug, Clone, Default)]
pub struct JournalTime {
    bound: Arc<OnceLock<SharedTimeSource>>,
}

impl JournalTime {
    /// Привязывает часы приложения; повторная привязка отклоняется.
    pub(super) fn attach(&self, time: SharedTimeSource) -> JournalTimeAttachment {
        match self.bound.set(time) {
            Ok(()) => JournalTimeAttachment::Attached,
            Err(_already_bound) => JournalTimeAttachment::AlreadyAttached,
        }
    }
}

impl JournalClock for JournalTime {
    /// Зовётся с потока отрисовки: не ждёт, не берёт замков и не выделяет память. Отказ чтения даёт ноль — так же
    /// ведут себя и собственные часы журнала ([`frame_journal::boottime_ns`]).
    fn boottime_ns(&self) -> u64 {
        match self.bound.get() {
            Some(time) => time
                .boottime()
                .map_or(0, |moment| u64::try_from(moment.as_nanos()).unwrap_or(0)),
            None => frame_journal::boottime_ns(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
    use shell_contract::time_source::fake::ManualTimeSource;

    use super::*;

    /// Метка на миллион секунд: настоящие часы устройства такой не дадут.
    const FAR_NS: i64 = 1_000_000_000_000_000;

    fn manual_at(boottime_ns: i64) -> Arc<ManualTimeSource> {
        ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(boottime_ns))
    }

    #[test]
    fn before_the_application_clock_is_attached_the_journal_uses_the_device_clock() {
        let journal_clock = JournalTime::default();
        let before = frame_journal::boottime_ns();
        let stamp = journal_clock.boottime_ns();
        assert!((before..=frame_journal::boottime_ns()).contains(&stamp), "{stamp}");
    }

    #[test]
    fn every_clone_stamps_with_the_attached_clock_and_a_second_one_is_refused() {
        let service_side = JournalTime::default();
        let writer_side = service_side.clone();
        let application = manual_at(FAR_NS);

        assert_eq!(
            service_side.attach(application.clone()),
            JournalTimeAttachment::Attached
        );
        application.advance(Duration::from_nanos(7));
        assert_eq!(writer_side.boottime_ns(), FAR_NS.unsigned_abs() + 7);

        // Вторые часы не подменяют шкалу открытого файла.
        assert_eq!(writer_side.attach(manual_at(1)), JournalTimeAttachment::AlreadyAttached);
        assert_eq!(service_side.boottime_ns(), FAR_NS.unsigned_abs() + 7);
    }
}
