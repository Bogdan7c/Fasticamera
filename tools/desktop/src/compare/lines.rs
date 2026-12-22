//! Построчный проход пары файлов.
//!
//! Журнал «чёрного ящика» сравнивается по сквозным номерам записей (модуль `journal`). Остальные файлы прогона пишутся
//! в порядке событий, поэтому строка `N` одного прогона сравнивается со строкой `N` другого: перестановка там —
//! расхождение.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use serde_json::Value;

use super::diff::differences;
use super::files::{FileClass, FilePair, RunFolder};
use super::report::{CompareReport, ComparedFile, Divergence};
use super::{CompareOptions, journal};

/// Читатель строк одного файла; отсутствующий файл — пустой.
pub(super) struct Side<'a> {
    run: &'a RunFolder,
    class: FileClass,
    source: Option<(PathBuf, BufReader<File>)>,
    buffer: Vec<u8>,
    pub(super) lines: u64,
}

impl<'a> Side<'a> {
    pub(super) fn open(run: &'a RunFolder, class: FileClass, name: Option<&str>) -> Result<Self, String> {
        let source = name
            .map(|name| {
                let path = run.file(name);
                File::open(&path)
                    .map(|file| (path.clone(), BufReader::new(file)))
                    .map_err(|error| format!("{} не открывается: {error}", path.display()))
            })
            .transpose()?;
        Ok(Self {
            run,
            class,
            source,
            buffer: Vec::new(),
            lines: 0,
        })
    }

    /// Следующая строка в сравнимом виде; её номер в файле — [`Self::lines`].
    pub(super) fn next(&mut self) -> Result<Option<Value>, String> {
        let Some((path, reader)) = &mut self.source else {
            return Ok(None);
        };
        self.buffer.clear();
        let read = reader
            .read_until(b'\n', &mut self.buffer)
            .map_err(|error| format!("{} не читается: {error}", path.display()))?;
        if read == 0 {
            return Ok(None);
        }
        self.lines += 1;
        let broken = |why: String| format!("{}, строка {}: битая строка: {why}", path.display(), self.lines);
        let Some(text) = self.buffer.strip_suffix(b"\n") else {
            return Err(broken("нет конца строки, запись оборвана".to_owned()));
        };
        let line = self.run.read_line(self.class, text).map_err(broken)?;
        Ok(Some(line))
    }
}

/// Вид записи и номер кадра приложения.
pub(super) fn describe(class: FileClass, line: &Value) -> (String, Option<u64>) {
    let text = |key: &str| line.get(key).and_then(Value::as_str);
    let number = |key: &str| line.get(key).and_then(Value::as_u64);
    match class {
        FileClass::Journal => {
            let kind = text("k").unwrap_or("?");
            let record = match text("event").or_else(|| text("action")) {
                Some(name) => format!("{kind}/{name}"),
                None => kind.to_owned(),
            };
            (record, number("seq").or_else(|| number("shown_seq")))
        }
        // `seq` журнала заглушек — номер обращения, а не кадра; номера проигрывателя — кадры сцены, а не приложения.
        FileClass::PlatformCalls => (
            format!("{}.{}", text("service").unwrap_or("?"), text("call").unwrap_or("?")),
            None,
        ),
        FileClass::Replay => (text("kind").unwrap_or("?").to_owned(), None),
        FileClass::VideoSums => ("video_sum".to_owned(), number("seq")),
        FileClass::ScreenSums => ("screen_sum".to_owned(), number("shown_seq")),
    }
}

/// Расхождения двух строк одной пары, стоящих друг против друга.
pub(super) fn report_line_differences(
    class: FileClass,
    file: &str,
    line: u64,
    first: &Value,
    second: &Value,
    report: &mut CompareReport,
) {
    let mut found = Vec::new();
    differences(first, second, "", &mut found);
    if found.is_empty() {
        return;
    }
    let (record, seq) = describe(class, first);
    for difference in found {
        report.add(Divergence {
            file: file.to_owned(),
            line,
            record: record.clone(),
            seq,
            field: difference.path,
            left: difference.left,
            right: difference.right,
        });
    }
}

/// Строка, которая есть только у одного прогона.
pub(super) fn report_unpaired_line(
    class: FileClass,
    file: &str,
    line: u64,
    first: Option<Value>,
    second: Option<Value>,
    report: &mut CompareReport,
) {
    let Some(present) = first.as_ref().or(second.as_ref()) else {
        return;
    };
    let (record, seq) = describe(class, present);
    report.add(Divergence {
        file: file.to_owned(),
        line,
        record,
        seq,
        field: String::new(),
        left: first,
        right: second,
    });
}

pub(super) fn compare_pair(
    pair: &FilePair,
    left_run: &RunFolder,
    right_run: &RunFolder,
    options: CompareOptions,
    report: &mut CompareReport,
) -> Result<(), String> {
    if pair.class == FileClass::Journal {
        return journal::compare_pair(pair, left_run, right_run, options.reorder_window, report);
    }
    let file = pair.label();
    let mut left = Side::open(left_run, pair.class, pair.left.as_deref())?;
    let mut right = Side::open(right_run, pair.class, pair.right.as_deref())?;
    let mut number = 0;
    loop {
        let (first, second) = (left.next()?, right.next()?);
        number += 1;
        match (first, second) {
            (None, None) => break,
            (Some(first), Some(second)) => {
                report_line_differences(pair.class, &file, number, &first, &second, report);
            }
            // Хвост: у одной стороны строки кончились.
            (first, second) => report_unpaired_line(pair.class, &file, number, first, second, report),
        }
    }
    report.files.push(ComparedFile {
        name: file.clone(),
        left_lines: left.lines,
        right_lines: right.lines,
    });
    Ok(())
}
