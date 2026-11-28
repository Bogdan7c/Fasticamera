//! Память белой, какой её видит движок, когда настройки пользователя владеют правилом возврата (решение 347).
//!
//! # Зачем обёртка
//! Правило возврата и скорость слежения принадлежат `app-config` (`settings.json`), а `white.json` для них стал
//! зеркалом, которое читает только разовый перенос из прежней версии (`LegacyWhiteSource`):
//! * `save_resume_rule` ПЕРЕДАЁТСЯ: иначе в `white.json` осталось бы правило времён до настроек, и если
//!   `settings.json` позже испортится и уйдёт в карантин, отметка «перенесено» пропадёт, а повторный перенос
//!   вернул бы устаревшее правило поверх нового выбора человека. Каждая смена правила приходит от движка
//!   командой, которую приложение шлёт по снимку настроек, поэтому зеркало идёт следом за настройками;
//! * `save_follow` ПЕРЕДАЁТСЯ: в `white.json` по-прежнему живёт режим слежения («Auto» — память камеры, а не
//!   настройка). Скорость в этой записи — такое же зеркало;
//! * `save` и `flush` без изменений: последняя белая и сброс при уходе в фон работают как раньше.
//!
//! Что побеждает при запуске, решает не зеркало, а `startup`: стартовые части памяти берутся из снимка настроек
//! (правило и скорость), поэтому значение из `white.json` движок никогда не читает.

use camera_core::white::{WhiteFollowRecord, WhiteMemory, WhiteMemoryRecord, WhiteResumeRule};

/// Обёртка над настоящей памятью белой; см. доку модуля.
pub struct SettingsOwnedWhiteMemory {
    inner: Box<dyn WhiteMemory>,
    /// Сколько раз правило передано в зеркало `white.json`: видно в тестах и отладке.
    mirrored_rule_saves: u64,
}

impl SettingsOwnedWhiteMemory {
    /// Оборачивает настоящую память.
    pub fn new(inner: Box<dyn WhiteMemory>) -> Self {
        Self {
            inner,
            mirrored_rule_saves: 0,
        }
    }

    /// Сколько раз правило передано в зеркало `white.json`.
    pub fn mirrored_rule_saves(&self) -> u64 {
        self.mirrored_rule_saves
    }
}

impl WhiteMemory for SettingsOwnedWhiteMemory {
    fn save(&mut self, record: WhiteMemoryRecord) {
        self.inner.save(record);
    }

    fn save_resume_rule(&mut self, rule: WhiteResumeRule) {
        // Владелец правила — `settings.json`; `white.json` держим зеркалом, чтобы повторный перенос после
        // порчи настроек не вернул устаревшее правило.
        self.mirrored_rule_saves += 1;
        self.inner.save_resume_rule(rule);
    }

    fn save_follow(&mut self, record: WhiteFollowRecord) {
        self.inner.save_follow(record);
    }

    fn flush(&mut self) {
        self.inner.flush();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use camera_contract::control::{ColorTemperature, Tint, WhiteBalanceSetting};
    use camera_core::white::RememberedOrigin;

    use super::*;

    /// Запись вызовов настоящей памяти.
    #[derive(Default)]
    struct Calls {
        saved: u32,
        rules: Vec<WhiteResumeRule>,
        follows: Vec<WhiteFollowRecord>,
        flushed: u32,
    }

    struct RecordingMemory(Arc<Mutex<Calls>>);

    impl WhiteMemory for RecordingMemory {
        fn save(&mut self, _record: WhiteMemoryRecord) {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).saved += 1;
        }
        fn save_resume_rule(&mut self, rule: WhiteResumeRule) {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).rules.push(rule);
        }
        fn save_follow(&mut self, record: WhiteFollowRecord) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .follows
                .push(record);
        }
        fn flush(&mut self) {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).flushed += 1;
        }
    }

    #[test]
    fn the_rule_follow_flush_and_the_white_itself_all_pass_through() {
        let calls = Arc::new(Mutex::new(Calls::default()));
        let mut memory = SettingsOwnedWhiteMemory::new(Box::new(RecordingMemory(Arc::clone(&calls))));

        memory.save_resume_rule(WhiteResumeRule::KeepLast);
        let follow = WhiteFollowRecord::default();
        memory.save_follow(follow);
        memory.flush();
        memory.save(WhiteMemoryRecord {
            setting: WhiteBalanceSetting {
                temperature: ColorTemperature::from_kelvin(3_000.0).expect("температура"),
                tint: Tint::from_duv(0.0).expect("оттенок"),
            },
            origin: RememberedOrigin::Manual,
        });

        let calls = calls.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(
            calls.rules,
            vec![WhiteResumeRule::KeepLast],
            "правило уходит в зеркало white.json"
        );
        assert_eq!(memory.mirrored_rule_saves(), 1, "передача посчитана");
        assert_eq!(calls.follows, vec![follow], "режим слежения переходит в white.json");
        assert_eq!(calls.flushed, 1);
        assert_eq!(calls.saved, 1, "последняя белая пишется как раньше");
    }
}
