//! Порча строк журнала для тестов: правка одного отсчёта, удаление записи, правка числа в записи кадра.

use serde_json::Value;

/// Вид строки журнала.
pub fn kind_of(line: &str) -> String {
    let value: Value = serde_json::from_str(line).expect("строка журнала — JSON");
    value["k"].as_str().unwrap_or_default().to_owned()
}

/// Правит первую строку, для которой `select` вернул `true`: разбирает JSON, отдаёт `edit` и пишет обратно.
/// Возвращает индекс исправленной строки.
pub fn edit_first(lines: &mut [String], select: impl Fn(&Value) -> bool, edit: impl FnOnce(&mut Value)) -> usize {
    let index = lines
        .iter()
        .position(|line| select(&serde_json::from_str::<Value>(line).expect("строка — JSON")))
        .expect("нужная строка есть в журнале");
    let mut value: Value = serde_json::from_str(&lines[index]).expect("строка — JSON");
    edit(&mut value);
    lines[index] = serde_json::to_string(&value).expect("строка в JSON");
    index
}

/// Время `ts` каждого отсчёта пачки `gyro_samples`.
pub fn gyro_times(value: &Value) -> Vec<i64> {
    value["ts"]
        .as_array()
        .expect("ts — массив")
        .iter()
        .map(|time| time.as_i64().expect("время — целое"))
        .collect()
}

/// Текст журнала из строк (с завершающим переводом строки).
pub fn join(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}
