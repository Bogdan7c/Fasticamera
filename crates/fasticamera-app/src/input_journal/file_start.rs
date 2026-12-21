//! Книга «для какого файла журнала состояние уже повторено» (E136, образец FR36).
//!
//! Файл журнала начинается с двухсекундной предыстории: состояние, которое владелец пишет только при изменении,
//! остаётся за её пределами. Владелец повторяет своё состояние САМ, а журнал лишь сообщает «начался новый файл»
//! ([`JournalSink::file_epoch`]).
//!
//! В отличие от движка камеры, у владельцев приложения повторять нужно и первый файл: настройки и вид приходят с
//! диска, а не из умолчаний, поэтому «ничего не слышали, повторять нечего» здесь неверно. Книга стартует с
//! «не повторено» — лишний повтор безвреден, а пропущенный был бы дефектом.

use frame_journal::{JournalFileEpoch, JournalSink};

/// Для какого файла журнала состояние уже повторено.
#[derive(Debug, Default)]
pub struct FileStartLedger {
    repeated_for: Option<JournalFileEpoch>,
}

/// Повтор нужен для файла с этим номером (им же помечается запись: файл, открывшийся между проверкой и записью,
/// вызовет повтор на следующей проверке, а не потеряется).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepeatDue {
    epoch: JournalFileEpoch,
}

impl FileStartLedger {
    /// Нужен ли повтор сейчас. `None` — журнал выключен или для этого файла уже повторено. Одна атомарная загрузка.
    pub fn check(&mut self, sink: &JournalSink) -> Option<RepeatDue> {
        if !sink.is_base_active() {
            // Выключенный журнал забывает книгу: включится — первый же файл получит повтор.
            self.repeated_for = None;
            return None;
        }
        let epoch = sink.file_epoch();
        (self.repeated_for != Some(epoch)).then_some(RepeatDue { epoch })
    }

    /// Состояние отдано приёмнику: для этого файла повтор не нужен.
    pub fn note_repeated(&mut self, due: RepeatDue) {
        self.repeated_for = Some(due.epoch);
    }
}
