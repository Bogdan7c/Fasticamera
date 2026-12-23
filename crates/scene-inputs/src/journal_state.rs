//! Что журнал сцены говорит о входах: четыре честных состояния вместо «пусто» (E89, E140).
//!
//! Журнал открывается сразу при открытии сцены, но его беды сцену не роняют: кадры, датчики и снимки читаются в своих
//! файлах и без него. Поэтому «журнала нет», «журнал старой схемы» и «журнал не читается» — состояния, а не ошибки
//! `open`. Порт, которому нужны входы, обязан разобрать состояние, и молча принять непроверенное не получится.

use std::collections::BTreeMap;

use frame_journal::input_reader::{
    InputLine, InputReadError, JournalInputs, OrdinalGap, PaceRecords, read_journal_inputs,
};
use raw_series::scene::{JournalLink, SCENE_FORMAT_VERSION, SceneFacts, SceneReadError, SceneReader, SealCheck};
use thiserror::Error;

/// Входы журнала, прочитанные из файла схемы 3.
#[derive(Debug, Clone, PartialEq)]
pub struct AvailableInputs {
    /// Схема журнала.
    pub schema: u32,
    /// Сверена ли сумма файла журнала с печатью манифеста (у оборванной сцены сверять не с чем).
    pub file_check: SealCheck,
    /// Входы по возрастанию сквозного номера `n` (E134), а не в порядке строк файла.
    pub lines: Vec<InputLine>,
    /// Дыры в номерах всех строк файла: потерянная запись названа дырой, но не видом.
    pub ordinal_gaps: Vec<OrdinalGap>,
    /// Сколько строк не прочиталось как JSON-объект с видом (кроме оборванного хвоста): вход среди них мог быть.
    pub unreadable_lines: u64,
    /// Последняя строка файла оборвана: процесс убит до закрытия журнала.
    pub truncated_tail: bool,
    /// Писала ли сборка записи «времени железа» (ответы видеокарты, потери с ключом, пропуски): без них их
    /// отсутствие ничего не значит.
    pub pace_records: PaceRecords,
}

impl AvailableInputs {
    /// Сколько входов каждого вида. Ключ — подпись вида из журнала (`record_start`, `camera_frame`).
    pub fn counts_by_kind(&self) -> BTreeMap<&'static str, u64> {
        let mut counts = BTreeMap::new();
        for line in &self.lines {
            *counts.entry(crate::kind_label(line.input.kind())).or_default() += 1;
        }
        counts
    }
}

/// Почему журнала со входами в сцене нет.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalAbsence {
    /// Закрывая сцену, приложение записало, что журнала при ней нет; причина — его словами.
    NotLinkedAtClosing { reason: String },
    /// Сцена оборвана, а в её каталоге нет файла журнала.
    NoFileInSceneDirectory,
    /// Серия версии 1: журнала у неё не бывает.
    LegacySeriesHasNoJournal,
}

/// Журнал есть, но прочитать его как журнал входов нельзя.
#[derive(Debug, Error)]
pub enum JournalProblem {
    /// Файл журнала не нашёлся однозначно или его сумма не сошлась с печатью манифеста.
    #[error("журнал сцены не удалось найти или проверить: {0}")]
    Locating(SceneReadError),
    /// Файл есть и цел, но это не журнал схем 1–3, схема новее известной или входная строка не разбирается.
    #[error("журнал сцены не читается как журнал входов: {0}")]
    Reading(InputReadError),
}

/// Состояние входов журнала сцены.
#[derive(Debug)]
pub enum JournalInputsState {
    /// Журнал схемы 3 прочитан.
    Available(AvailableInputs),
    /// Журнал схем 1–2: записей-входов в нём нет (E140). Кадры, датчики и снимки сцены при этом читаются.
    PredatesInputs { schema: u32, file_check: SealCheck },
    /// Журнала при сцене нет, причина названа.
    Absent(JournalAbsence),
    /// Журнал есть, но его нельзя использовать: неоднозначное имя, сбитая печать, не журнал, неизвестная схема,
    /// испорченная входная строка. Сцена без входов недопустима для порта: это дефект, а не «пусто».
    Unreadable(JournalProblem),
}

impl JournalInputsState {
    /// Читает журнал сцены.
    pub(crate) fn load(reader: &SceneReader) -> Self {
        let file = match reader.journal_file() {
            Ok(Some(file)) => file,
            Ok(None) => return Self::Absent(absence_of(reader.facts())),
            Err(error) => return Self::Unreadable(JournalProblem::Locating(error)),
        };
        match read_journal_inputs(&file.path) {
            Ok(JournalInputs::Available {
                schema,
                lines,
                ordinal_gaps,
                skipped_by_kind: _,
                unreadable_lines,
                truncated_tail,
                pace_records,
            }) => Self::Available(AvailableInputs {
                schema,
                file_check: file.check,
                lines,
                ordinal_gaps,
                unreadable_lines,
                truncated_tail,
                pace_records,
            }),
            Ok(JournalInputs::PredatesInputs { schema }) => Self::PredatesInputs {
                schema,
                file_check: file.check,
            },
            Err(error) => Self::Unreadable(JournalProblem::Reading(error)),
        }
    }
}

/// Причина, по которой `journal_file()` ответил «журнала нет»: читатель формата сворачивает три случая в один.
fn absence_of(facts: &SceneFacts) -> JournalAbsence {
    match &facts.journal {
        Some(JournalLink::Missing { reason }) => JournalAbsence::NotLinkedAtClosing { reason: reason.clone() },
        // Связи в манифесте нет: серия версии 1 журнала не имела, а сцена версии 2 без итога — оборвана.
        Some(JournalLink::Linked { .. }) | None if facts.format_version != SCENE_FORMAT_VERSION => {
            JournalAbsence::LegacySeriesHasNoJournal
        }
        Some(JournalLink::Linked { .. }) | None => JournalAbsence::NoFileInSceneDirectory,
    }
}
