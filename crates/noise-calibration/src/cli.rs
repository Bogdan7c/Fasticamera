//! Командная строка `noise-calibrate`: разбор аргументов руками (`std::env`, без внешних парсеров) и запуск.
//!
//! ```text
//! noise-calibrate analyze --series-root <dir> --index <INDEX.tsv> [--scene <имя>]... [--series <id>]...
//!                         [--tolerance 0.10] [--jobs N] [--keep-defective-pixels] [--write-table F] [--session ИМЯ] [--gate-source phone|table --table F] --out-json <file> --out-markdown <file>
//! ```

use std::path::PathBuf;

use crate::error::CalibrationError;
use crate::index::{SeriesSelection, read_index, select_series};
use crate::markdown::render_markdown;
use crate::pipeline::{analyze_entries, analyze_entries_against};
use crate::report::ReferenceModelKind;
use crate::settings::AnalysisSettings;
use crate::table_export::{DEFAULT_SESSION, device_of_entries, read_table_file, write_table_file};
use noise_model::NoiseModelSource;
use std::sync::Arc;

/// Аргументы команды `analyze`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalyzeArgs {
    /// Каталог с каталогами серий.
    pub series_root: PathBuf,
    /// Файл индекса серий.
    pub index: PathBuf,
    /// Отбор серий.
    pub selection: SeriesSelection,
    /// Допуск ворот.
    pub tolerance: Option<f64>,
    /// Число потоков.
    pub jobs: Option<usize>,
    /// Не исключать дефектные пиксели (для сравнения «до/после»).
    pub keep_defective_pixels: bool,
    /// Куда записать таблицу шума устройства (`--write-table`).
    pub write_table: Option<PathBuf>,
    /// Эталон ворот: профиль телефона или таблица (`--gate-source`).
    pub gate_source: GateSourceChoice,
    /// Таблица для ворот «таблица против замера» (`--table`).
    pub table: Option<PathBuf>,
    /// Сессия плана для происхождения таблицы (`--session`).
    pub session: String,
    /// Куда писать JSON.
    pub out_json: PathBuf,
    /// Куда писать markdown.
    pub out_markdown: PathBuf,
}

/// Какая модель служит эталоном ворот.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateSourceChoice {
    /// Профиль телефона из кадров (по умолчанию).
    Phone,
    /// Таблица устройства из файла `--table`.
    Table,
}

/// Что просили сделать.
#[derive(Debug, Clone, PartialEq)]
pub enum CliCommand {
    /// Показать справку.
    Help,
    /// Выполнить замер.
    Analyze(Box<AnalyzeArgs>),
}

/// Ошибка разбора аргументов (с подсказкой, что поправить).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsageError {
    /// Команды нет или неизвестна.
    #[error("нужна команда `analyze` (или --help); получено: {given:?}")]
    UnknownCommand { given: Option<String> },
    /// Неизвестный ключ.
    #[error("неизвестный аргумент {argument}")]
    UnknownArgument { argument: String },
    /// У ключа нет значения.
    #[error("у {argument} нет значения")]
    MissingValue { argument: String },
    /// Не задан обязательный ключ.
    #[error("не задан обязательный аргумент {argument}")]
    MissingRequired { argument: &'static str },
    /// `--table` и `--write-table` указывают на один файл: запись затёрла бы эталон ворот.
    #[error("--table и --write-table указывают на один файл {path:?}")]
    SameTablePath { path: PathBuf },
    /// Значение не разобралось.
    #[error("значение {value:?} аргумента {argument} не разобрано: {reason}")]
    BadValue {
        argument: String,
        value: String,
        reason: String,
    },
}

/// Текст справки.
pub const USAGE: &str = "noise-calibrate analyze --series-root <dir> --index <INDEX.tsv> \
[--scene <имя>]... [--series <id>]... [--tolerance 0.10] [--jobs N] --out-json <file> --out-markdown <file>";

/// Разбирает аргументы (без имени программы).
pub fn parse_args(args: &[String]) -> Result<CliCommand, UsageError> {
    let mut iter = args.iter();
    match iter.next().map(String::as_str) {
        Some("--help" | "-h") => return Ok(CliCommand::Help),
        Some("analyze") => {}
        other => {
            return Err(UsageError::UnknownCommand {
                given: other.map(str::to_owned),
            });
        }
    }
    let (mut series_root, mut index, mut out_json, mut out_markdown) = (None, None, None, None);
    let mut selection = SeriesSelection::default();
    let (mut tolerance, mut jobs) = (None, None);
    let mut keep_defective_pixels = false;
    let (mut write_table, mut table) = (None, None);
    let mut gate_source = GateSourceChoice::Phone;
    let mut session = DEFAULT_SESSION.to_owned();
    while let Some(argument) = iter.next() {
        let mut value = || {
            iter.next().cloned().ok_or_else(|| UsageError::MissingValue {
                argument: argument.clone(),
            })
        };
        match argument.as_str() {
            "--help" | "-h" => return Ok(CliCommand::Help),
            "--series-root" => series_root = Some(PathBuf::from(value()?)),
            "--index" => index = Some(PathBuf::from(value()?)),
            "--out-json" => out_json = Some(PathBuf::from(value()?)),
            "--out-markdown" => out_markdown = Some(PathBuf::from(value()?)),
            "--keep-defective-pixels" => keep_defective_pixels = true,
            "--write-table" => write_table = Some(PathBuf::from(value()?)),
            "--session" => session = value()?,
            "--table" => table = Some(PathBuf::from(value()?)),
            "--gate-source" => {
                let text = value()?;
                gate_source = match text.as_str() {
                    "phone" => GateSourceChoice::Phone,
                    "table" => GateSourceChoice::Table,
                    _ => {
                        return Err(UsageError::BadValue {
                            argument: argument.clone(),
                            value: text,
                            reason: "допустимо `phone` или `table`".to_owned(),
                        });
                    }
                };
            }
            "--scene" => selection.scenes.push(value()?),
            "--series" => selection.series_ids.push(value()?),
            "--tolerance" => {
                let text = value()?;
                let parsed: f64 = text
                    .parse()
                    .map_err(|error: std::num::ParseFloatError| UsageError::BadValue {
                        argument: argument.clone(),
                        value: text.clone(),
                        reason: error.to_string(),
                    })?;
                if !(parsed.is_finite() && parsed > 0.0) {
                    return Err(UsageError::BadValue {
                        argument: argument.clone(),
                        value: text,
                        reason: "допуск должен быть конечным числом больше нуля".to_owned(),
                    });
                }
                tolerance = Some(parsed);
            }
            "--jobs" => {
                let text = value()?;
                let parsed: usize = text
                    .parse()
                    .map_err(|error: std::num::ParseIntError| UsageError::BadValue {
                        argument: argument.clone(),
                        value: text.clone(),
                        reason: error.to_string(),
                    })?;
                if parsed == 0 {
                    return Err(UsageError::BadValue {
                        argument: argument.clone(),
                        value: text,
                        reason: "потоков должно быть не меньше одного".to_owned(),
                    });
                }
                jobs = Some(parsed);
            }
            other => {
                return Err(UsageError::UnknownArgument {
                    argument: other.to_owned(),
                });
            }
        }
    }
    if gate_source == GateSourceChoice::Table && table.is_none() {
        return Err(UsageError::MissingRequired { argument: "--table" });
    }
    if let (Some(read), Some(write)) = (&table, &write_table)
        && read == write
    {
        return Err(UsageError::SameTablePath { path: read.clone() });
    }
    Ok(CliCommand::Analyze(Box::new(AnalyzeArgs {
        series_root: series_root.ok_or(UsageError::MissingRequired {
            argument: "--series-root",
        })?,
        index: index.ok_or(UsageError::MissingRequired { argument: "--index" })?,
        selection,
        tolerance,
        jobs,
        keep_defective_pixels,
        write_table,
        gate_source,
        table,
        session,
        out_json: out_json.ok_or(UsageError::MissingRequired { argument: "--out-json" })?,
        out_markdown: out_markdown.ok_or(UsageError::MissingRequired {
            argument: "--out-markdown",
        })?,
    })))
}

/// Выполняет замер и пишет оба файла отчёта.
pub fn run_analyze(args: &AnalyzeArgs) -> Result<(), CalibrationError> {
    let mut settings = AnalysisSettings::default();
    if let Some(tolerance) = args.tolerance {
        settings.gate_tolerance = tolerance;
    }
    settings.exclude_defective_pixels = !args.keep_defective_pixels;
    if let Some(jobs) = args.jobs.and_then(std::num::NonZeroUsize::new) {
        settings.worker_threads = jobs;
    }
    let entries = read_index(&args.index)?;
    let selected = select_series(&entries, &args.selection)?;
    let mut report = match (args.gate_source, &args.table) {
        (GateSourceChoice::Table, Some(table_path)) => {
            let device = device_of_entries(&args.series_root, &selected)?;
            let table = read_table_file(table_path, &device)?;
            let reference = ReferenceModelKind::DeviceTable {
                path: table_path.display().to_string(),
                measured_on: table.provenance().measured_on.clone(),
            };
            let source = NoiseModelSource::DeviceTable(Arc::new(table));
            analyze_entries_against(&args.series_root, &selected, &settings, &source, reference)?
        }
        _ => analyze_entries(&args.series_root, &selected, &settings)?,
    };
    if let Some(table_path) = &args.write_table {
        report.table_file = Some(write_table_file(&report, table_path, &args.session)?);
    }
    write_file(&args.out_json, &serde_json::to_string_pretty(&report)?)?;
    write_file(&args.out_markdown, &render_markdown(&report))
}

fn write_file(path: &std::path::Path, content: &str) -> Result<(), CalibrationError> {
    std::fs::write(path, content).map_err(|source| CalibrationError::OutputIo {
        path: path.to_owned(),
        source,
    })
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
