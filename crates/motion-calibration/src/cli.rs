//! Командная строка `motion-measure`: разбор аргументов руками (без внешних парсеров) и запуск.
//!
//! ```text
//! motion-measure analyze --series-root <dir> --index <INDEX.tsv> [--scene <подстрока>]... [--series <id>]...
//!                        --profile <camera-motion.json> --out-json <f> --out-markdown <f>
//!                        [--max-pairs N] [--clock-scan-ms от:до:шаг] [--jobs N] [--pairs-detail]
//! ```

use std::path::{Path, PathBuf};

use camera_motion::DeviceMotionProfile;
use noise_calibration::index::read_index;

use crate::error::MeasureError;
use crate::markdown::render_markdown;
use crate::pipeline::{SeriesFilter, analyze_entries, select_entries};
use crate::series_run::RunOptions;
use crate::settings::{ClockScanRange, MeasureSettings};

/// Подсказка по использованию.
pub const USAGE: &str = "использование:\n  motion-measure analyze --series-root <каталог> --index <INDEX.tsv> \
[--scene <подстрока>]... [--series <номер>]... --profile <camera-motion.json> --out-json <файл> \
--out-markdown <файл> [--max-pairs N] [--clock-scan-ms от:до:шаг] [--jobs N] [--pairs-detail]";

/// Аргументы команды `analyze`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalyzeArgs {
    pub series_root: PathBuf,
    pub index: PathBuf,
    pub filter: SeriesFilter,
    pub profile: PathBuf,
    pub out_json: PathBuf,
    pub out_markdown: PathBuf,
    pub max_pairs: Option<usize>,
    pub clock_scan: ClockScanRange,
    pub jobs: Option<usize>,
    pub pairs_detail: bool,
}

/// Что просили сделать.
#[derive(Debug, Clone, PartialEq)]
pub enum CliCommand {
    Help,
    Analyze(Box<AnalyzeArgs>),
}

/// Ошибка командной строки.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsageError {
    #[error("нужна команда `analyze` (или --help); получено: {given:?}")]
    UnknownCommand { given: Option<String> },
    #[error("неизвестный аргумент {argument}")]
    UnknownArgument { argument: String },
    #[error("у {argument} нет значения")]
    MissingValue { argument: String },
    #[error("не задан обязательный аргумент {argument}")]
    MissingRequired { argument: &'static str },
    #[error("{argument}: значение «{value}» не годится: {reason}")]
    BadValue {
        argument: String,
        value: String,
        reason: String,
    },
}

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
    let mut series_root = None;
    let mut index = None;
    let mut profile = None;
    let mut out_json = None;
    let mut out_markdown = None;
    let mut filter = SeriesFilter::default();
    let mut max_pairs = None;
    let mut clock_scan = ClockScanRange::default();
    let mut jobs = None;
    let mut pairs_detail = false;
    while let Some(argument) = iter.next() {
        let mut value = || {
            iter.next().cloned().ok_or_else(|| UsageError::MissingValue {
                argument: argument.clone(),
            })
        };
        match argument.as_str() {
            "--series-root" => series_root = Some(PathBuf::from(value()?)),
            "--index" => index = Some(PathBuf::from(value()?)),
            "--profile" => profile = Some(PathBuf::from(value()?)),
            "--out-json" => out_json = Some(PathBuf::from(value()?)),
            "--out-markdown" => out_markdown = Some(PathBuf::from(value()?)),
            "--scene" => filter.scene_substrings.push(value()?),
            "--series" => filter.series_ids.push(value()?),
            "--pairs-detail" => pairs_detail = true,
            "--max-pairs" => max_pairs = Some(positive_count(argument, &value()?)?),
            "--jobs" => jobs = Some(positive_count(argument, &value()?)?),
            "--clock-scan-ms" => {
                let text = value()?;
                clock_scan = ClockScanRange::parse(&text).ok_or_else(|| UsageError::BadValue {
                    argument: argument.clone(),
                    value: text,
                    reason: "ожидалось от:до:шаг в миллисекундах, шаг больше нуля, от не больше до".to_owned(),
                })?;
            }
            other => {
                return Err(UsageError::UnknownArgument {
                    argument: other.to_owned(),
                });
            }
        }
    }
    Ok(CliCommand::Analyze(Box::new(AnalyzeArgs {
        series_root: series_root.ok_or(UsageError::MissingRequired {
            argument: "--series-root",
        })?,
        index: index.ok_or(UsageError::MissingRequired { argument: "--index" })?,
        filter,
        profile: profile.ok_or(UsageError::MissingRequired { argument: "--profile" })?,
        out_json: out_json.ok_or(UsageError::MissingRequired { argument: "--out-json" })?,
        out_markdown: out_markdown.ok_or(UsageError::MissingRequired {
            argument: "--out-markdown",
        })?,
        max_pairs,
        clock_scan,
        jobs,
        pairs_detail,
    })))
}

fn positive_count(argument: &str, text: &str) -> Result<usize, UsageError> {
    let bad = |reason: String| UsageError::BadValue {
        argument: argument.to_owned(),
        value: text.to_owned(),
        reason,
    };
    let parsed: usize = text
        .parse()
        .map_err(|error: std::num::ParseIntError| bad(error.to_string()))?;
    if parsed == 0 {
        return Err(bad("нужно число не меньше единицы".to_owned()));
    }
    Ok(parsed)
}

/// Читает и проверяет профиль движения.
pub fn read_profile(path: &Path) -> Result<DeviceMotionProfile, MeasureError> {
    let text = std::fs::read_to_string(path).map_err(|source| MeasureError::ProfileIo {
        path: path.to_owned(),
        source,
    })?;
    DeviceMotionProfile::parse(&text).map_err(|source| MeasureError::ProfileInvalid {
        path: path.to_owned(),
        source,
    })
}

/// Выполняет замер и пишет оба файла отчёта.
pub fn run_analyze(args: &AnalyzeArgs) -> Result<(), MeasureError> {
    // Профиль читается первым: опечатка в нём не должна стоить долгого чтения серий.
    let profile = read_profile(&args.profile)?;
    let entries = read_index(&args.index)?;
    let selected = select_entries(&entries, &args.filter)?;
    let settings = MeasureSettings {
        clock_scan: args.clock_scan,
        ..MeasureSettings::default()
    };
    let jobs = args.jobs.unwrap_or_else(default_jobs);
    let options = RunOptions {
        max_pairs: args.max_pairs,
        pair_details: args.pairs_detail,
    };
    let report = analyze_entries(&args.series_root, &selected, &profile, &settings, options, jobs)?;
    write_file(&args.out_json, &serde_json::to_string_pretty(&report)?)?;
    write_file(&args.out_markdown, &render_markdown(&report))
}

/// Потоков по умолчанию: по числу ядер, но не больше восьми (каждая серия держит в памяти несколько
/// пирамид 12-мегапиксельных кадров).
fn default_jobs() -> usize {
    std::thread::available_parallelism().map_or(1, |count| count.get().min(8))
}

fn write_file(path: &Path, content: &str) -> Result<(), MeasureError> {
    std::fs::write(path, content).map_err(|source| MeasureError::OutputIo {
        path: path.to_owned(),
        source,
    })
}
