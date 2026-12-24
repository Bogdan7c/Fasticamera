//! Читатель журнала одной стороны сверки (телефон — из сцены, порт — из папки прогона).
//!
//! Модуль закрыт внутри `reconcile` нарочно: в журнале телефона лежат его решения, а порту их знать нельзя (E92).
//! Читает его только сверка и только готового прогона.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde_json::Value;

/// Приставка вида записи сводки шейдера: у каждой стадии свой вид (`sums:denoise_temporal`).
pub(super) const SUMS_KIND_PREFIX: &str = "sums:";

/// Запись журнала.
#[derive(Debug, Clone)]
pub(super) struct Record {
    /// Порядок отдачи записей приёмнику: сквозной номер `n`, а в журнале схемы 2, где его нет, — момент `t`.
    pub(super) order: u64,
    /// Вид: поле `k`; у события — имя события; у сводки — `sums:<стадия>`.
    pub(super) kind: String,
    /// Метка сенсора кадра, к которому запись относится, в часах своей стороны; `None` — запись без ключа.
    pub(super) sensor_ns: Option<i64>,
    /// Строка целиком.
    pub(super) body: Value,
}

/// Журнал стороны.
#[derive(Debug, Clone, Default)]
pub(super) struct SideLog {
    /// Версия схемы из заголовка.
    pub(super) schema: Option<u64>,
    /// Включённые слои из заголовка.
    pub(super) layers: BTreeSet<String>,
    /// Порог F выбора гомографии из заголовка; `None` — сборка стороны его ещё не писала.
    pub(super) model_f_threshold: Option<f64>,
    /// Сборка приложения из заголовка (`app.revision`); `None` — в заголовке её нет.
    pub(super) app_revision: Option<String>,
    /// Ячеек сетки шумодава (по первой сводке свёртки по времени или чтения); `None` — таких сводок нет.
    pub(super) denoise_cells: Option<u64>,
    /// Записи по возрастанию `n`.
    pub(super) records: Vec<Record>,
    /// Что в журнале неполно: сказать в отчёте.
    pub(super) warnings: Vec<String>,
}

/// Читает журнал. Нечитаемая строка в середине — ошибка; оборванный хвост без перевода строки — предупреждение.
pub(super) fn read(path: &Path) -> Result<SideLog, String> {
    let failed = |error: std::io::Error| format!("журнал {} не читается: {error}", path.display());
    let mut reader = BufReader::new(File::open(path).map_err(failed)?);
    let mut log = SideLog::default();
    let mut closed = false;
    let mut numberless = false;
    let mut text = String::new();
    let mut line_number = 0_u64;
    loop {
        text.clear();
        if reader.read_line(&mut text).map_err(failed)? == 0 {
            break;
        }
        line_number += 1;
        if text.trim().is_empty() {
            continue;
        }
        let body: Value = match serde_json::from_str(&text) {
            Ok(body) => body,
            Err(_) if !text.ends_with('\n') => {
                log.warnings.push("последняя строка журнала оборвана".to_owned());
                break;
            }
            Err(error) => return Err(format!("{}, строка {line_number}: {error}", path.display())),
        };
        match body["k"].as_str() {
            Some("header") => {
                log.schema = body["schema"].as_u64();
                log.model_f_threshold = body["settings"]["denoise_model_f_threshold"].as_f64();
                log.app_revision = body["app"]["revision"].as_str().map(str::to_owned);
                log.layers = body["layers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|layer| layer.as_str().map(str::to_owned))
                    .collect();
            }
            Some("footer") => {
                closed = true;
                if let Some(lost) = body["records_lost"].as_u64().filter(|lost| *lost > 0) {
                    log.warnings.push(format!("журнал потерял {lost} записей"));
                }
            }
            Some(kind) => {
                numberless |= body["n"].is_null();
                if log.denoise_cells.is_none()
                    && matches!(body["stage"].as_str(), Some("denoise_temporal" | "denoise_readout"))
                {
                    let side = |place: usize| body["extent"][place].as_u64();
                    log.denoise_cells = side(0).zip(side(1)).map(|(width, height)| width * height);
                }
                log.records.push(record(kind, body.clone()).ok_or_else(|| {
                    format!(
                        "{}, строка {line_number}: у записи нет ни номера n, ни момента t",
                        path.display()
                    )
                })?);
            }
            None => return Err(format!("{}, строка {line_number}: у строки нет вида k", path.display())),
        }
    }
    if !closed {
        log.warnings.push("журнал не закрыт (нет строки footer)".to_owned());
    }
    if numberless {
        log.warnings
            .push("у записей нет сквозного номера n (старая схема): порядок взят по моменту записи t".to_owned());
    }
    // Сортировка устойчивая: при равных моментах остаётся порядок строк.
    log.records.sort_by_key(|record| record.order);
    Ok(log)
}

fn record(kind: &str, body: Value) -> Option<Record> {
    let order = body["n"].as_u64().or_else(|| body["t"].as_u64())?;
    let kind = match kind {
        "event" => body["event"].as_str().unwrap_or(kind).to_owned(),
        "shader_summary" => format!("{SUMS_KIND_PREFIX}{}", body["stage"].as_str().unwrap_or_default()),
        _ => kind.to_owned(),
    };
    // Ключ кадра у разных видов называется по-разному.
    let sensor_ns = match kind.as_str() {
        "ae_proposal_review" => body["measured_sensor_ns"].as_i64(),
        "answers_taken" => body["source"]["sensor_ns"].as_i64(),
        _ => body["sensor_ns"].as_i64(),
    };
    Some(Record {
        order,
        kind,
        sensor_ns,
        body,
    })
}
