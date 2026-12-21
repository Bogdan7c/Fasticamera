//! Доска пометок источника: чего источник не исполнил, чего у него нет и что с чем несравнимо (E53, E54, E67).
//!
//! Пометка — состояние, а не событие: одна и та же просьба не заводит вторую строку, а исполнимая просьба убирает
//! прежнюю пометку. Продукт доски не видит: её показывает панель инструмента и команда агента.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

/// О чём пометка: по ключу новая пометка заменяет прежнюю.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NoticeKey(String);

impl NoticeKey {
    /// Ключ словами латиницей: `frame_rate`, `focus`, `settings.stabilization.strength`.
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    /// Текст ключа: для журнала и команд агента.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Какого рода пометка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoticeKind {
    /// Приложение попросило, источник не исполнил.
    NotFulfilled,
    /// У источника этого нет вовсе.
    Unavailable,
    /// Участок нельзя сравнивать с телефоном (разгон, дыра рекордера).
    NotComparable,
    /// Настройки или версии источника и сборки разошлись.
    Mismatch,
    /// Темп: показ отстал, поток начат заново.
    Pace,
}

impl NoticeKind {
    /// Имя для журнала прогона и команд агента.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NotFulfilled => "not_fulfilled",
            Self::Unavailable => "unavailable",
            Self::NotComparable => "not_comparable",
            Self::Mismatch => "mismatch",
            Self::Pace => "pace",
        }
    }
}

/// Одна пометка.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub key: NoticeKey,
    pub kind: NoticeKind,
    /// Что показать человеку: по-русски, одной строкой.
    pub text: String,
}

/// Что стало с доской после записи: журнал прогона пишет только изменения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeChange {
    /// Доска изменилась.
    Changed,
    /// Ровно такая пометка уже стояла (или убирать было нечего).
    Unchanged,
}

/// Доска пометок. Клоны смотрят на одну доску.
#[derive(Debug, Clone, Default)]
pub struct NoticeBoard {
    notices: Arc<Mutex<BTreeMap<NoticeKey, Notice>>>,
}

impl NoticeBoard {
    /// Ставит пометку, заменяя прежнюю с тем же ключом.
    pub fn raise(&self, notice: Notice) -> NoticeChange {
        let mut notices = self.lock();
        if notices.get(&notice.key) == Some(&notice) {
            return NoticeChange::Unchanged;
        }
        notices.insert(notice.key.clone(), notice);
        NoticeChange::Changed
    }

    /// Убирает пометку: просьба стала исполнимой.
    pub fn clear(&self, key: &NoticeKey) -> NoticeChange {
        match self.lock().remove(key) {
            Some(_) => NoticeChange::Changed,
            None => NoticeChange::Unchanged,
        }
    }

    /// Все пометки по возрастанию ключа.
    pub fn snapshot(&self) -> Vec<Notice> {
        self.lock().values().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<NoticeKey, Notice>> {
        // Карта пометок целостна после любой операции: отравление замка чужой паникой ей не вредит.
        self.notices.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
