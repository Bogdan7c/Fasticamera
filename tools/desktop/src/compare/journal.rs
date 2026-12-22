//! Журнал «чёрного ящика» в порядке сквозного номера `n`.
//!
//! Порядок строк файла — не порядок отдачи записей: поток записи сливает полосы приёмника пачками за такт
//! (`frame_journal`, `writer::queues`), и где пройдёт граница пачки, решает настоящее время. Номер же выдаётся
//! отправителю подряд (E134), поэтому в пошаговом режиме он у двух прогонов одинаков.
//!
//! # Что есть в файле
//! * `header` и `footer` — без `n`; первый сравнивается первым, второй — последним;
//! * у всех остальных строк `n` есть;
//! * первый номер файла произволен: счётчик живёт дольше файла, а старая предыстория уходит без следа. Поэтому
//!   наименьший номер берётся отдельным проходом, а не предполагается;
//! * дыра внутри файла — потерянная запись: она называется расхождением.
//!
//! # Память
//! Ждущие своей очереди строки держатся в буфере не больше окна. Окно заполнилось (или файл кончился), а номера нет —
//! это дыра, чтение идёт дальше. Если такой номер всё-таки приходит позже, окно было мало: честная ошибка.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::num::NonZeroUsize;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use super::files::{FileClass, FilePair, RunFolder};
use super::lines::{Side, report_line_differences, report_unpaired_line};
use super::report::{CompareReport, ComparedFile, Divergence};

/// Место строки в порядке сравнения; порядок вариантов и есть порядок.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Header,
    Number(u64),
    Footer,
}

struct Entry {
    key: Key,
    /// Номер строки в файле.
    line: u64,
    value: Value,
}

/// Пропущенные номера `first..=last`, замеченные перед строкой `line`.
struct Hole {
    first: u64,
    last: u64,
    line: u64,
}

struct OrderedJournal<'a> {
    name: &'a str,
    side: Side<'a>,
    window: NonZeroUsize,
    /// Прочитанные строки, чей номер ещё не подошёл.
    pending: BTreeMap<u64, (u64, Value)>,
    /// Какой номер отдавать следующим.
    expected: u64,
    header_checked: bool,
    footer: Option<Entry>,
    /// Был ли `footer`: без него журнал оборван.
    closed: bool,
    exhausted: bool,
}

impl<'a> OrderedJournal<'a> {
    fn open(run: &'a RunFolder, name: Option<&'a str>, window: NonZeroUsize) -> Result<Self, String> {
        let lowest = match name {
            Some(name) => lowest_number(&run.file(name))?,
            None => None,
        };
        Ok(Self {
            name: name.unwrap_or_default(),
            side: Side::open(run, FileClass::Journal, name)?,
            window,
            pending: BTreeMap::new(),
            expected: lowest.unwrap_or_default(),
            header_checked: false,
            footer: None,
            closed: false,
            exhausted: false,
        })
    }

    /// Следующая запись по порядку номеров; замеченные дыры дописываются в `holes`.
    fn next(&mut self, holes: &mut Vec<Hole>) -> Result<Option<Entry>, String> {
        loop {
            if let Some((line, value)) = self.pending.remove(&self.expected) {
                let key = Key::Number(self.expected);
                self.expected += 1;
                return Ok(Some(Entry { key, line, value }));
            }
            if !self.exhausted && self.pending.len() < self.window.get() {
                if let Some(header) = self.read()? {
                    return Ok(Some(header));
                }
                continue;
            }
            // Ждать больше нечего или негде: ожидаемого номера нет.
            let Some((&found, &(line, _))) = self.pending.first_key_value() else {
                return Ok(self.footer.take());
            };
            holes.push(Hole {
                first: self.expected,
                last: found - 1,
                line,
            });
            self.expected = found;
        }
    }

    /// Читает одну строку в буфер; `header` возвращает сразу.
    fn read(&mut self) -> Result<Option<Entry>, String> {
        let Some(value) = self.side.next()? else {
            self.exhausted = true;
            return Ok(None);
        };
        let line = self.side.lines;
        let at = |why: String| format!("{}, строка {line}: {why}", self.name);
        let first_line = !std::mem::replace(&mut self.header_checked, true);
        if self.closed {
            return Err(at("строка после footer".to_owned()));
        }
        if first_line && value["k"] == "header" {
            return Ok(Some(Entry {
                key: Key::Header,
                line,
                value,
            }));
        }
        if value["k"] == "footer" {
            self.closed = true;
            self.footer = Some(Entry {
                key: Key::Footer,
                line,
                value,
            });
            return Ok(None);
        }
        let number = value["n"]
            .as_u64()
            .ok_or_else(|| at("у записи нет номера n".to_owned()))?;
        if number < self.expected {
            return Err(at(format!(
                "номер {number} повторён или пришёл позже, чем вмещает окно переупорядочивания ({} строк)",
                self.window
            )));
        }
        if self.pending.insert(number, (line, value)).is_some() {
            return Err(at(format!("номер {number} повторён")));
        }
        Ok(None)
    }
}

/// Наименьший номер записи в файле. Битые строки здесь пропускаются: их с местом назовёт основной проход.
fn lowest_number(path: &Path) -> Result<Option<u64>, String> {
    #[derive(Deserialize)]
    struct Numbered {
        n: Option<u64>,
    }
    let failed = |error: std::io::Error| format!("{} не читается: {error}", path.display());
    let mut lowest: Option<u64> = None;
    for text in BufReader::new(File::open(path).map_err(failed)?).split(b'\n') {
        if let Ok(Numbered { n: Some(number) }) = serde_json::from_slice(&text.map_err(failed)?) {
            lowest = Some(lowest.map_or(number, |known| known.min(number)));
        }
    }
    Ok(lowest)
}

fn report_holes(file: &str, run: &str, holes: &mut Vec<Hole>, report: &mut CompareReport) {
    for hole in holes.drain(..) {
        report.add(Divergence {
            file: file.to_owned(),
            line: hole.line,
            record: "дыра в номерах".to_owned(),
            seq: None,
            field: "n".to_owned(),
            left: Some(Value::from(format!("нет номеров {}..={} {run}", hole.first, hole.last))),
            right: None,
        });
    }
}

/// Сравнивает пару журналов: записи сопоставляются по номеру.
pub(super) fn compare_pair(
    pair: &FilePair,
    left_run: &RunFolder,
    right_run: &RunFolder,
    window: NonZeroUsize,
    report: &mut CompareReport,
) -> Result<(), String> {
    let file = pair.label();
    let mut left = OrderedJournal::open(left_run, pair.left.as_deref(), window)?;
    let mut right = OrderedJournal::open(right_run, pair.right.as_deref(), window)?;
    let (mut left_holes, mut right_holes) = (Vec::new(), Vec::new());
    let mut first = left.next(&mut left_holes)?;
    let mut second = right.next(&mut right_holes)?;
    loop {
        report_holes(&file, "в первом прогоне", &mut left_holes, report);
        report_holes(&file, "во втором прогоне", &mut right_holes, report);
        // Отсутствующая сторона «больше любой»: её хвост уходит в непарные.
        let order = match (&first, &second) {
            (None, None) => break,
            (Some(one), Some(other)) => one.key.cmp(&other.key),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
        };
        match order {
            std::cmp::Ordering::Equal => {
                if let (Some(one), Some(other)) = (&first, &second) {
                    report_line_differences(pair.class, &file, one.line, &one.value, &other.value, report);
                }
                first = left.next(&mut left_holes)?;
                second = right.next(&mut right_holes)?;
            }
            std::cmp::Ordering::Less => {
                if let Some(one) = first.take() {
                    report_unpaired_line(pair.class, &file, one.line, Some(one.value), None, report);
                }
                first = left.next(&mut left_holes)?;
            }
            std::cmp::Ordering::Greater => {
                if let Some(other) = second.take() {
                    report_unpaired_line(pair.class, &file, other.line, None, Some(other.value), report);
                }
                second = right.next(&mut right_holes)?;
            }
        }
    }
    report.files.push(ComparedFile {
        name: file.clone(),
        left_lines: left.side.lines,
        right_lines: right.side.lines,
    });
    // Один закрытый и один оборванный уже названы расхождением; два оборванных совпали бы молча.
    if !left.closed && !right.closed {
        return Err(format!("{file}: журнал оборван у обоих прогонов, строки footer нет"));
    }
    Ok(())
}
