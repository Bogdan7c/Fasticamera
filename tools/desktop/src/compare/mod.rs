//! Сравнитель двух прогонов (`sim-10`): «одна сцена, одна сборка, одни настройки — те же решения и те же суммы кадров».
//!
//! Вход — две папки прогона, выход — [`CompareReport`] для машинного вывода и код выхода.
//!
//! # Что лежит в папке прогона
//! * `fingerprint.json` — [`RunFingerprint`]: чем прогон задан; без него прогоны не сравниваются;
//! * `*.jsonl` в корне папки: журналы «чёрного ящика» (все имена, кроме названных ниже);
//! * [`VIDEO_SUMS_FILE_NAME`], [`SCREEN_SUMS_FILE_NAME`] — суммы кадров ([`VideoSumLine`], [`ScreenSumLine`]);
//! * `platform-calls.jsonl`, `replay.jsonl` — журналы заглушек и проигрывателя.
//!
//! # Инварианты
//! * файлы читаются построчно и целиком в память не берутся (журнал бывает в сотни мегабайт);
//! * порядок строк журнала ничего не значит (он зависит от того, как поток записи нарезал пачки): записи
//!   сопоставляются по сквозному номеру `n`, а дыра в номерах называется расхождением;
//! * не сравниваются только названные замеры настоящего времени (`frame_journal::measured`, `lag_ms` проигрывателя) и
//!   приставка с путём папки прогона; всё остальное обязано совпасть побитово;
//! * «не смогли прочитать» — не «совпали»: битая строка и оборванный с обеих сторон журнал дают
//!   [`Verdict::Incomparable`] с названным местом.
//!
//! Модули: [`fingerprint`] — отпечаток; `files` — что в папке и как читать каждый файл; `lines` — построчный проход
//! пары; `journal` — порядок журнала по `n`; `diff` — расхождения двух значений; [`report`] — итог; `sums` — строки сумм кадров.

mod diff;
mod files;
pub mod fingerprint;
mod journal;
mod lines;
pub mod report;
mod sums;
#[cfg(test)]
mod tests;

use std::num::NonZeroUsize;
use std::path::Path;

pub use fingerprint::{FINGERPRINT_FILE_NAME, RunFingerprint};
pub use report::{CompareReport, ComparedFile, Divergence, Verdict};
pub use sums::{SCREEN_SUMS_FILE_NAME, ScreenSumLine, VIDEO_SUMS_FILE_NAME, VideoSumLine};

/// Настройки сравнения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompareOptions {
    /// Сколько первых расхождений перечислить в отчёте; считаются все.
    pub listed_divergences: usize,
    /// Сколько строк журнала можно держать в памяти, ожидая очередной номер `n`. Должно быть не меньше пачки потока
    /// записи (сумма ёмкостей очередей журнала); мало — честная ошибка, а не неверный итог.
    pub reorder_window: NonZeroUsize,
}

/// Сравнивает две папки прогона. Ошибки чтения не теряются: они становятся причиной [`Verdict::Incomparable`].
pub fn compare_runs(left: &Path, right: &Path, options: CompareOptions) -> CompareReport {
    let mut report = CompareReport::new(options.listed_divergences);
    if let Err(reason) = compare_into(left, right, options, &mut report) {
        report.mark_incomparable(reason);
    }
    report.finish()
}

fn compare_into(left: &Path, right: &Path, options: CompareOptions, report: &mut CompareReport) -> Result<(), String> {
    fingerprint::require_equal(left, right)?;
    let left_run = files::RunFolder::open(left)?;
    let right_run = files::RunFolder::open(right)?;
    for pair in files::pair_files(&left_run, &right_run)? {
        lines::compare_pair(&pair, &left_run, &right_run, options, report)?;
    }
    Ok(())
}
