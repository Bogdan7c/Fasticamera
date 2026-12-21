//! Чтение журнала `*.journal.jsonl`: строка за строкой, типами `frame-journal` (E33).
//!
//! Что делает читатель с каждой строкой:
//! * горячие виды слоя (`stab_input`, `stab_frame`, `gyro_samples`, `stab_control`, `stab_grid`) читаются
//!   `StabilizationRecord::parse_line`;
//! * `stab_config` читается своим типом; заголовок, итог и события журнала — маленькими локальными формами
//!   (в `frame-journal` их типы только пишущие), остальные виды пропускаются и считаются;
//! * последняя строка без перевода строки в конце, не читающаяся как JSON, — оборванный хвост журнала
//!   (процесс убит до закрытия): пропускается и честно отмечается;
//! * нечитаемая строка в середине — ошибка: тихо терять записи повтор не вправе.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;

use frame_journal::input_reader::NEWEST_SUPPORTED_SCHEMA;
use frame_journal::record::{StabConfigRecord, StabilizationRecord};
use serde::Deserialize;

use crate::error::{ReplayError, SchemaFound};
use crate::gyro_pool::GyroPool;
use crate::journal_log::{HeaderInfo, InstanceAccumulator, JournalLog, LaneLoss};

/// Только вид строки: читается быстро и без выделений, остальные поля пропускаются.
#[derive(Deserialize)]
struct KindOnly<'a> {
    #[serde(borrow)]
    k: Cow<'a, str>,
}

/// Нужные повтору поля заголовка.
#[derive(Deserialize)]
struct HeaderLine {
    #[serde(default)]
    schema: Option<u32>,
    #[serde(default)]
    layers: Vec<String>,
    #[serde(default)]
    stab_full_grid: bool,
}

/// Событие журнала: интересна только потеря записей.
#[derive(Deserialize)]
struct EventLine {
    t: u64,
    event: String,
    #[serde(default)]
    count: u64,
    #[serde(default)]
    lane: Option<String>,
}

/// Читает файл журнала.
pub fn read_journal(path: &Path) -> Result<JournalLog, ReplayError> {
    let text = std::fs::read_to_string(path).map_err(|source| ReplayError::Io {
        path: path.display().to_string(),
        source,
    })?;
    parse_journal(&text)
}

/// Разбирает текст журнала (то же, что [`read_journal`], но без файла: так проверяют читатель в тестах).
pub fn parse_journal(text: &str) -> Result<JournalLog, ReplayError> {
    let ends_with_newline = text.ends_with('\n');
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    let mut log = JournalLog::default();
    let mut accumulators: BTreeMap<u32, InstanceAccumulator> = BTreeMap::new();
    let mut gyro_samples = Vec::new();

    for (index, line) in lines.iter().enumerate() {
        let is_last = index + 1 == lines.len();
        match read_line(line, &mut log, &mut accumulators, &mut gyro_samples) {
            Ok(()) => {
                // Схему проверяем сразу после заголовка: последующие строки новой схемы не разбираем вовсе.
                if let Some(header) = &log.header {
                    check_schema_is_known(header.schema)?;
                }
            }
            // Оборванный хвост: последняя строка, у которой не дописан даже перевод строки.
            Err(_) if is_last && !ends_with_newline => log.truncated_tail = true,
            Err(message) => {
                return Err(ReplayError::MalformedLine {
                    line_number: index + 1,
                    message,
                });
            }
        }
    }

    log.gyro = GyroPool::new(gyro_samples);
    log.instances = accumulators
        .into_iter()
        .map(|(instance, accumulator)| (instance, accumulator.finish(instance)))
        .collect();
    Ok(log)
}

/// Схема заголовка должна быть известна повтору: 1…`NEWEST_SUPPORTED_SCHEMA`. Нет поля, ноль и более новая схема —
/// явный отказ (`UnsupportedJournalSchema`): формат новой схемы мог измениться, и «повторить как получится» значило бы
/// угадывать. Схемы 1–3 читаются одинаково: `n` (схема 3) — лишнее поле, которое повтор не использует.
fn check_schema_is_known(schema: Option<u32>) -> Result<(), ReplayError> {
    let found = match schema {
        None => SchemaFound::Missing,
        Some(version) if (1..=NEWEST_SUPPORTED_SCHEMA).contains(&version) => return Ok(()),
        Some(version) => SchemaFound::Version(version),
    };
    Err(ReplayError::UnsupportedJournalSchema {
        found,
        newest_known: NEWEST_SUPPORTED_SCHEMA,
    })
}

/// Читает одну строку в журнал; текст ошибки — для сообщения с номером строки.
fn read_line(
    line: &str,
    log: &mut JournalLog,
    accumulators: &mut BTreeMap<u32, InstanceAccumulator>,
    gyro_samples: &mut Vec<frame_journal::record::GyroSample>,
) -> Result<(), String> {
    let kind: KindOnly<'_> = serde_json::from_str(line).map_err(|error| error.to_string())?;
    match &*kind.k {
        "stab_input" | "stab_frame" | "gyro_samples" | "stab_control" | "stab_grid" => {
            let (_, record) = StabilizationRecord::parse_line(line).map_err(|error| error.to_string())?;
            store_hot_record(record, accumulators, gyro_samples);
        }
        "stab_config" => {
            let config: StabConfigRecord = serde_json::from_str(line).map_err(|error| error.to_string())?;
            log.configs.push(config);
        }
        "header" => {
            let header: HeaderLine = serde_json::from_str(line).map_err(|error| error.to_string())?;
            log.header = Some(HeaderInfo {
                schema: header.schema,
                layers: header.layers,
                stab_full_grid: header.stab_full_grid,
            });
        }
        "footer" => log.footer_present = true,
        "event" => {
            let event: EventLine = serde_json::from_str(line).map_err(|error| error.to_string())?;
            if event.event == "journal_records_lost" && event.lane.as_deref() == Some("stabilization") {
                log.lane_losses.push(LaneLoss {
                    t_ns: event.t,
                    count: event.count,
                });
            }
        }
        _ => log.skipped_lines += 1,
    }
    Ok(())
}

/// Кладёт горячую запись в накопитель её экземпляра (отсчёты гироскопа — в общий пул).
fn store_hot_record(
    record: StabilizationRecord,
    accumulators: &mut BTreeMap<u32, InstanceAccumulator>,
    gyro_samples: &mut Vec<frame_journal::record::GyroSample>,
) {
    match record {
        StabilizationRecord::GyroSamples(batch) => gyro_samples.extend(batch.samples()),
        StabilizationRecord::StabInput(input) => accumulators.entry(input.instance).or_default().inputs.push(input),
        StabilizationRecord::StabFrame(frame) => accumulators.entry(frame.instance).or_default().frames.push(frame),
        StabilizationRecord::StabControl(control) => {
            accumulators.entry(control.instance).or_default().controls.push(control);
        }
        StabilizationRecord::StabGrid(grid) => {
            accumulators
                .entry(grid.instance())
                .or_default()
                .grids
                .insert(grid.frame_id(), grid);
        }
    }
}
