//! Происхождение записей-входов: кто подал действие или настройку, если это не человек за экраном (`sim-10`).
//!
//! # Зачем
//! На ПК записанную сцену «нажимает» инструмент, а агент может поверх неё поменять настройку. В журнале такого прогона
//! записи действий обязаны отличаться от человеческих. Само действие пишет его владелец (движок камеры, лента настроек)
//! и об инструменте не знает, поэтому подающий заранее говорит приёмнику: «следующая запись вида X — моя».
//!
//! # Правила
//! * Нет отметки — в строке нет поля `origin`: обычный человек и телефон пишут строки прежнего вида и размера.
//! * Одна отметка — одна запись того же вида (по порядку). Настройки и вид картинки владелец пишет «разницей» сразу за
//!   несколько правок, поэтому такая запись забирает все отметки своего вида; есть среди них агентская — запись агентская.
//! * Отметка живёт ограниченное время по часам журнала: отвергнутая владельцем команда записи не породит, и её отметка
//!   не должна достаться чужому действию позже.
//! * Повтор состояния в начале файла (`cause = journal_file_start`) отметок не забирает: это не действие.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::record::InputKind;

/// Кто подал вход, если это не человек за экраном.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordOrigin {
    /// Повтор записанного на телефоне действия сцены.
    Recorded,
    /// Правка агента поверх записанного.
    Agent,
}

struct Mark {
    kind: InputKind,
    origin: RecordOrigin,
    /// После этого момента по часам журнала отметка недействительна, нс.
    expires_ns: u64,
}

/// Ожидающие отметки. Пока их нет (всегда на телефоне), отдача записи стоит одну атомарную загрузку и замка не берёт.
#[derive(Default)]
pub(crate) struct Attribution {
    armed: AtomicBool,
    marks: Mutex<Vec<Mark>>,
}

impl Attribution {
    pub(crate) fn expect(&self, kind: InputKind, origin: RecordOrigin, expires_ns: u64) {
        let mut marks = self.lock();
        marks.push(Mark {
            kind,
            origin,
            expires_ns,
        });
        self.armed.store(true, Ordering::Release);
    }

    pub(crate) fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }

    /// Происхождение записи вида `kind`, отданной в момент `now_ns`; просроченные отметки при этом забываются.
    pub(crate) fn claim(&self, kind: InputKind, now_ns: u64) -> Option<RecordOrigin> {
        let mut marks = self.lock();
        marks.retain(|mark| mark.expires_ns >= now_ns);
        let claimed = if matches!(kind, InputKind::SettingsChange | InputKind::LookRecipe) {
            let agent = marks
                .iter()
                .any(|mark| mark.kind == kind && mark.origin == RecordOrigin::Agent);
            let any = marks.iter().any(|mark| mark.kind == kind);
            marks.retain(|mark| mark.kind != kind);
            any.then_some(if agent {
                RecordOrigin::Agent
            } else {
                RecordOrigin::Recorded
            })
        } else {
            marks
                .iter()
                .position(|mark| mark.kind == kind)
                .map(|index| marks.remove(index).origin)
        };
        self.armed.store(!marks.is_empty(), Ordering::Release);
        claimed
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Mark>> {
        self.marks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
