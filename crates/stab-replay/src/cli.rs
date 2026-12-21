//! Командная строка `stab-replay`: разбор аргументов руками (как у `motion-measure`) и запуск.
//!
//! ```text
//! stab-replay <журнал.journal.jsonl> [--instance N] [--json] [--tolerances phone|exact|<файл.json>]
//!             [--spec-override <файл.json>] [--frames-out <файл.jsonl>]
//!             [--warm-up-ms N] [--no-memory-restore]
//! ```
//!
//! Коды выхода: `0` — совпало в допуске (или режим настройки), `1` — не совпало, `2` — журнал непригоден
//! (нет слоя, другая версия алгоритма, нет настроек, вход неполон) либо ошибка запуска.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::ReplayError;
use crate::journal_reader::read_journal;
use crate::policy::{MemoryRestore, ReplayPolicy};
use crate::run::{ReplayOutcome, ReplayRequest, replay_journal};
use crate::text_report::render_text;
use crate::tolerances::Tolerances;

/// Подсказка по использованию.
pub const USAGE: &str = "использование:\n  stab-replay <журнал.journal.jsonl> [--instance N] [--json] \
[--tolerances phone|exact|<файл.json>] [--spec-override <файл.json>] [--frames-out <файл.jsonl>] \
[--warm-up-ms N] [--no-memory-restore]\n\
коды выхода: 0 — совпало, 1 — не совпало, 2 — журнал непригоден или вход неполон, \
3 — схема журнала повтору неизвестна";

/// Откуда брать допуски.
#[derive(Debug, Clone, PartialEq)]
pub enum ToleranceSource {
    /// Телефон ↔ ПК (умолчание).
    Phone,
    /// ПК ↔ ПК: бит в бит.
    Exact,
    /// Файл JSON: поля поверх допусков по умолчанию.
    File(PathBuf),
}

/// Аргументы командной строки.
#[derive(Debug, Clone, PartialEq)]
pub struct CliArgs {
    pub journal: PathBuf,
    pub instance: Option<u32>,
    pub json: bool,
    pub tolerances: ToleranceSource,
    pub spec_override: Option<PathBuf>,
    pub frames_out: Option<PathBuf>,
    pub warm_up_ms: Option<u32>,
    pub no_memory_restore: bool,
}

/// Что просили сделать.
#[derive(Debug, Clone, PartialEq)]
pub enum CliCommand {
    Help,
    Replay(Box<CliArgs>),
}

/// Ошибка командной строки.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsageError {
    #[error("не указан файл журнала")]
    MissingJournal,
    #[error("неизвестный аргумент {argument}")]
    UnknownArgument { argument: String },
    #[error("у {argument} нет значения")]
    MissingValue { argument: String },
    #[error("{argument}: значение «{value}» не годится: {reason}")]
    BadValue {
        argument: String,
        value: String,
        reason: String,
    },
}

/// Разбирает аргументы (без имени программы).
pub fn parse_args(args: &[String]) -> Result<CliCommand, UsageError> {
    if args.iter().any(|argument| argument == "--help" || argument == "-h") {
        return Ok(CliCommand::Help);
    }
    let mut journal = None;
    let mut parsed = CliArgs {
        journal: PathBuf::new(),
        instance: None,
        json: false,
        tolerances: ToleranceSource::Phone,
        spec_override: None,
        frames_out: None,
        warm_up_ms: None,
        no_memory_restore: false,
    };
    let mut iter = args.iter();
    while let Some(argument) = iter.next() {
        let mut value_of = |name: &str| {
            iter.next().cloned().ok_or_else(|| UsageError::MissingValue {
                argument: name.to_owned(),
            })
        };
        match argument.as_str() {
            "--json" => parsed.json = true,
            "--no-memory-restore" => parsed.no_memory_restore = true,
            "--instance" => parsed.instance = Some(number_of("--instance", &value_of("--instance")?)?),
            "--warm-up-ms" => parsed.warm_up_ms = Some(number_of("--warm-up-ms", &value_of("--warm-up-ms")?)?),
            "--tolerances" => {
                parsed.tolerances = match value_of("--tolerances")?.as_str() {
                    "phone" => ToleranceSource::Phone,
                    "exact" => ToleranceSource::Exact,
                    path => ToleranceSource::File(PathBuf::from(path)),
                };
            }
            "--spec-override" => parsed.spec_override = Some(PathBuf::from(value_of("--spec-override")?)),
            "--frames-out" => parsed.frames_out = Some(PathBuf::from(value_of("--frames-out")?)),
            other if other.starts_with("--") => {
                return Err(UsageError::UnknownArgument {
                    argument: other.to_owned(),
                });
            }
            path => journal = Some(PathBuf::from(path)),
        }
    }
    parsed.journal = journal.ok_or(UsageError::MissingJournal)?;
    Ok(CliCommand::Replay(Box::new(parsed)))
}

fn number_of(argument: &str, value: &str) -> Result<u32, UsageError> {
    value
        .parse()
        .map_err(|error: std::num::ParseIntError| UsageError::BadValue {
            argument: argument.to_owned(),
            value: value.to_owned(),
            reason: error.to_string(),
        })
}

/// Читает файл JSON-объекта.
fn read_json_object(path: &Path, what: &str) -> Result<Value, ReplayError> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| ReplayError::BadOverride(format!("{what} {}: {error}", path.display())))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| ReplayError::BadOverride(format!("{what} {}: {error}", path.display())))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(ReplayError::BadOverride(format!(
            "{what} {}: ожидается объект JSON",
            path.display()
        )))
    }
}

fn tolerances_of(source: &ToleranceSource) -> Result<Tolerances, ReplayError> {
    match source {
        ToleranceSource::Phone => Ok(Tolerances::PHONE_VS_PC),
        ToleranceSource::Exact => Ok(Tolerances::EXACT),
        ToleranceSource::File(path) => {
            let value = read_json_object(path, "--tolerances")?;
            serde_json::from_value(value)
                .map_err(|error| ReplayError::BadOverride(format!("--tolerances {}: {error}", path.display())))
        }
    }
}

/// Собирает запрос повтора из аргументов.
pub fn request_of(args: &CliArgs) -> Result<ReplayRequest, ReplayError> {
    let mut policy = ReplayPolicy::default();
    if let Some(milliseconds) = args.warm_up_ms {
        policy.warm_up_past_ns = i64::from(milliseconds) * 1_000_000;
    }
    if args.no_memory_restore {
        policy.memory = MemoryRestore::Disabled;
    }
    let spec_override = args
        .spec_override
        .as_deref()
        .map(|path| read_json_object(path, "--spec-override"))
        .transpose()?;
    Ok(ReplayRequest {
        instance: args.instance,
        tolerances: tolerances_of(&args.tolerances)?,
        policy,
        spec_override,
    })
}

/// Записывает ряды `--frames-out` построчно (JSONL).
fn write_rows(path: &Path, outcome: &ReplayOutcome) -> Result<(), ReplayError> {
    let output_error = |source| ReplayError::Output {
        path: path.display().to_string(),
        source,
    };
    let file = std::fs::File::create(path).map_err(output_error)?;
    let mut writer = std::io::BufWriter::new(file);
    for row in &outcome.rows {
        let line = serde_json::to_string(row).map_err(|error| output_error(std::io::Error::other(error)))?;
        writeln!(writer, "{line}").map_err(output_error)?;
    }
    writer.flush().map_err(output_error)
}

/// Выполняет команду: печатает отчёт в `out`, возвращает код выхода.
pub fn execute(args: &CliArgs, out: &mut dyn Write) -> Result<u8, ReplayError> {
    let request = request_of(args)?;
    let log = read_journal(&args.journal)?;
    let outcome = replay_journal(&log, &request)?;
    if let Some(path) = &args.frames_out {
        write_rows(path, &outcome)?;
    }
    let rendered = if args.json {
        serde_json::to_string_pretty(&outcome.report).map_err(|error| ReplayError::Output {
            path: "stdout".to_owned(),
            source: std::io::Error::other(error),
        })?
    } else {
        render_text(&outcome.report)
    };
    writeln!(out, "{rendered}").map_err(|source| ReplayError::Output {
        path: "stdout".to_owned(),
        source,
    })?;
    Ok(outcome.report.exit_code)
}
