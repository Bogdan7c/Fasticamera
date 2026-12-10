//! Передача длинного результата сценария несколькими строками logcat (протокол «частей»).
//!
//! Зачем: одна запись logcat — не больше `LOGCAT_MAX_TEXT_BYTES` (~4000 байт). Раньше отчёт
//! длиннее заменялся провалом «не помещается», и сценарий вроде `video` падал не из-за
//! поведения приложения, а из-за размера отчёта. Теперь потолок снят на уровне транспорта:
//! длинный JSON режется на части, ПК собирает их обратно (`scripts/smoke_result_parts.py`),
//! а проверяльщики отчётов по-прежнему получают один словарь.
//!
//! Формат строки (контракт с ПК; эталон — `scripts/tests/fixtures/smoke/result_parts_reference.json`):
//!
//! ```text
//! FASTICAMERA_RESULT_PART {"id":"1a2b3c4d","i":0,"n":3,"len":9100,"d":"<фрагмент JSON отчёта>"}
//! ```
//!
//! * `id` — CRC-32 (IEEE, 8 hex-цифр) всего JSON отчёта. Он одновременно имя группы и контрольная
//!   сумма: одинаковые копии (эхо результата, решение 58) делят id, разные отчёты — нет;
//! * `i` / `n` — номер части с нуля и число частей; ключ части на ПК — `(id, i)`, дубли безвредны;
//! * `len` — полная длина JSON в байтах UTF-8 (вторая проверка целостности);
//! * `d` — фрагмент исходного JSON как JSON-строка. Экранирование делает строку самодостаточной:
//!   пробелы на краях строки logcat (их может срезать logcat или adb) ничего не ломают.
//!
//! Фрагменты режутся только по границам символов UTF-8 (в отчётах русский текст), а размер
//! считается с учётом экранирования (`"` и `\` удваиваются), поэтому каждая итоговая строка
//! не длиннее лимита записи logcat.
//!
//! Верхний предел полного размера — [`MAX_PARTED_JSON_BYTES`].

use serde::Serialize;

use crate::logging::record::LOGCAT_MAX_TEXT_BYTES;

/// Префикс строки части результата в logcat. Не начинается с `FASTICAMERA_RESULT ` (с пробелом),
/// поэтому старый разбор одиночной строки части не принимает за результат.
pub const RESULT_PART_PREFIX: &str = "FASTICAMERA_RESULT_PART ";

/// Верхний предел полного JSON отчёта, который передаём частями, байт.
///
/// 32 КиБ: буфер logcat `main` на телефоне — 256 КиБ и он общий с камерой, а результат
/// повторяется 5 раз (`result_echo`): 5 × 32 КиБ = 160 КиБ — ещё помещается целиком. Это в 8 раз
/// больше прежнего потолка одной записи (≈ 4 КиБ) — отчёты сессий вроде `video` с большим запасом.
/// Отчёт крупнее — не данные для logcat: полные данные кладут стадиями `detail_*` или файлом.
pub const MAX_PARTED_JSON_BYTES: usize = 32 * 1024;

/// Почему результат нельзя передать частями.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResultPartsError {
    /// Отчёт больше [`MAX_PARTED_JSON_BYTES`]: это единственный случай провала «не помещается».
    #[error("отчёт {json_bytes} байт не помещается в logcat даже частями (предел {max_bytes} байт)")]
    TooLarge { json_bytes: usize, max_bytes: usize },
    /// Часть вышла длиннее записи logcat. Недостижимо при верном расчёте бюджета; ошибка есть, чтобы
    /// сбой расчёта стал явным провалом, а не молча обрезанной строкой.
    #[error("часть результата {part_index} занимает {line_bytes} байт при пределе {max_bytes}")]
    PartTooLong {
        part_index: usize,
        line_bytes: usize,
        max_bytes: usize,
    },
    /// Фрагмент или заголовок части не сериализовался.
    #[error("часть результата не сериализована: {0}")]
    Serialization(String),
}

/// Тело строки части (то, что идёт после [`RESULT_PART_PREFIX`]).
#[derive(Serialize)]
struct PartRecord<'part> {
    id: &'part str,
    i: usize,
    n: usize,
    len: usize,
    d: &'part str,
}

/// Режет JSON отчёта на строки logcat «`FASTICAMERA_RESULT_PART {...}`», каждая не длиннее
/// `LOGCAT_MAX_TEXT_BYTES`. Склейка фрагментов `d` по возрастанию `i` даёт исходный JSON байт-в-байт.
pub fn split_into_part_lines(json: &str) -> Result<Vec<String>, ResultPartsError> {
    if json.len() > MAX_PARTED_JSON_BYTES {
        return Err(ResultPartsError::TooLarge {
            json_bytes: json.len(),
            max_bytes: MAX_PARTED_JSON_BYTES,
        });
    }
    let fragments = split_into_fragments(json, fragment_budget_bytes()?)?;
    let group_id = format!("{:08x}", crc32_ieee(json.as_bytes()));
    let part_count = fragments.len();
    fragments
        .iter()
        .enumerate()
        .map(|(part_index, fragment)| {
            let line = part_line(&group_id, part_index, part_count, json.len(), fragment)?;
            if line.len() > LOGCAT_MAX_TEXT_BYTES {
                return Err(ResultPartsError::PartTooLong {
                    part_index,
                    line_bytes: line.len(),
                    max_bytes: LOGCAT_MAX_TEXT_BYTES,
                });
            }
            Ok(line)
        })
        .collect()
}

/// Собирает одну строку части. Единственное место, где формат строки задан целиком.
fn part_line(
    group_id: &str,
    part_index: usize,
    part_count: usize,
    json_bytes: usize,
    fragment: &str,
) -> Result<String, ResultPartsError> {
    let record = PartRecord {
        id: group_id,
        i: part_index,
        n: part_count,
        len: json_bytes,
        d: fragment,
    };
    let body = serde_json::to_string(&record).map_err(|error| ResultPartsError::Serialization(error.to_string()))?;
    Ok(format!("{RESULT_PART_PREFIX}{body}"))
}

/// Сколько байт ЭКРАНИРОВАННОГО фрагмента помещается в строку: лимит записи минус префикс и
/// заголовок части с самыми длинными числами (`i`, `n`, `len` не больше предела полного размера).
fn fragment_budget_bytes() -> Result<usize, ResultPartsError> {
    let worst_case_header = part_line(
        "ffffffff",
        MAX_PARTED_JSON_BYTES,
        MAX_PARTED_JSON_BYTES,
        MAX_PARTED_JSON_BYTES,
        "",
    )?;
    Ok(LOGCAT_MAX_TEXT_BYTES.saturating_sub(worst_case_header.len()))
}

/// Режет JSON на фрагменты так, чтобы экранированный фрагмент не превышал `budget_bytes`,
/// и разрез не попадал внутрь символа UTF-8. Пустой JSON — один пустой фрагмент.
fn split_into_fragments(json: &str, budget_bytes: usize) -> Result<Vec<&str>, ResultPartsError> {
    let mut fragments = Vec::new();
    let mut fragment_start = 0;
    let mut escaped_bytes = 0;
    for (char_start, symbol) in json.char_indices() {
        let symbol_escaped_bytes = escaped_len(symbol)?;
        if escaped_bytes + symbol_escaped_bytes > budget_bytes && char_start > fragment_start {
            fragments.push(&json[fragment_start..char_start]);
            fragment_start = char_start;
            escaped_bytes = 0;
        }
        escaped_bytes += symbol_escaped_bytes;
    }
    // Остаток (или весь пустой JSON) — последний фрагмент.
    fragments.push(&json[fragment_start..]);
    Ok(fragments)
}

/// Длина символа внутри JSON-строки после экранирования (без кавычек): считаем настоящим
/// сериализатором, а не таблицей, чтобы расчёт не разошёлся с тем, что реально печатается.
fn escaped_len(symbol: char) -> Result<usize, ResultPartsError> {
    const QUOTES_BYTES: usize = 2;
    serde_json::to_string(&symbol)
        .map(|quoted| quoted.len() - QUOTES_BYTES)
        .map_err(|error| ResultPartsError::Serialization(error.to_string()))
}

/// CRC-32 (IEEE 802.3, как `zlib.crc32` в Python). Своя реализация: контрольная сумма — единственное,
/// что нужно от внешнего мира, ради неё новый крейт не добавляем. Побитовая: отчёты ≤ 32 КиБ.
pub(crate) fn crc32_ieee(bytes: &[u8]) -> u32 {
    /// Отражённый полином IEEE 802.3.
    const POLYNOMIAL: u32 = 0xEDB8_8320;
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let lowest_bit_set = crc & 1 == 1;
            crc >>= 1;
            if lowest_bit_set {
                crc ^= POLYNOMIAL;
            }
        }
    }
    !crc
}

#[cfg(test)]
#[path = "result_parts_tests.rs"]
mod tests;
