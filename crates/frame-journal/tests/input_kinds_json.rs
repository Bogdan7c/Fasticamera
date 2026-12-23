#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Перечень входов для инструмента на ПК: файл `scripts/flight_recorder_input_kinds.json` — единственный источник
//! правды Python-стороны (`scripts/flight_recorder_input_kinds.py`), а этот тест не даёт ему разойтись с `InputKind::ALL`.
//!
//! Если вид входа добавлен или переименован, тест падает с готовой командой обновления:
//! `FASTICAMERA_UPDATE_INPUT_KINDS=1 cargo test -p frame-journal --test input_kinds_json`
//! (образец — `FASTICAMERA_UPDATE_GOLDEN=1` у эталонов экрана).

use std::path::PathBuf;

use frame_journal::record::{InputKind, InputWireName};
use serde_json::Value;

/// Переменная окружения: `1` — не сверять, а переписать файл перечня по `InputKind::ALL`.
const UPDATE_ENV: &str = "FASTICAMERA_UPDATE_INPUT_KINDS";
/// Команда обновления, которую печатает падение.
const UPDATE_COMMAND: &str = "cargo test -p frame-journal --test input_kinds_json";
/// Пояснение в начале файла: кто его пишет и кто читает.
const FILE_NOTE: &str = "Перечень видов-входов журнала (k, подвид). Не править руками: файл порождает тест \
    crates/frame-journal/tests/input_kinds_json.rs из InputKind::ALL; читает scripts/flight_recorder_input_kinds.py. \
    Подвид sub - значение поля action у k=action и поля event у k=event; у прочих видов null. Поле reason есть только \
    там, где входом является часть событий подвида: тогда строка - вход, лишь когда её поле reason совпало.";

/// Путь к файлу перечня внутри репозитория: от каталога crate-а на два уровня вверх.
fn kinds_file_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("scripts")
        .join("flight_recorder_input_kinds.json")
}

/// Одна строка перечня: `{"k": "...", "sub": "..."|null}`, а у вида, чьё имя называет причину, ещё и `"reason"` (и
/// `"without"` — поле, с которым строка уже не вход) — форма, которую читает Python.
fn kind_entry_text(name: InputWireName) -> String {
    // Ключи в порядке `k`, `sub`, `reason`, `without` (для читаемости файла), значения экранирует serde_json; `None`
    // у `sub` пишется как `null`, остальные два пишутся только там, где они есть.
    let optional = |key: &str, value: Option<&str>| {
        value.map_or_else(String::new, |value| {
            format!(", \"{key}\": {}", serde_json::to_string(value).unwrap())
        })
    };
    let reason = optional("reason", name.reason);
    let without = optional("without", name.without);
    format!(
        "{{\"k\": {}, \"sub\": {}{reason}{without}}}",
        serde_json::to_string(name.kind).unwrap(),
        serde_json::to_string(&name.subkind).unwrap()
    )
}

/// Полный текст файла по `InputKind::ALL`: имена отсортированы, чтобы порядок объявления вариантов файл не трогал.
fn expected_file_text() -> String {
    let mut names: Vec<InputWireName> = InputKind::ALL.iter().map(|kind| kind.wire_name()).collect();
    names.sort();
    let lines: Vec<String> = names
        .into_iter()
        .map(|name| format!("    {}", kind_entry_text(name)))
        .collect();
    format!(
        "{{\n  \"comment\": {},\n  \"kinds\": [\n{}\n  ]\n}}\n",
        serde_json::to_string(FILE_NOTE).unwrap(),
        lines.join(",\n")
    )
}

#[test]
fn the_python_input_kinds_file_matches_input_kind_all() {
    let path = kinds_file_path();
    let expected = expected_file_text();
    if std::env::var(UPDATE_ENV).as_deref() == Ok("1") {
        std::fs::write(&path, &expected).expect("запись перечня входов");
        eprintln!("перечень входов записан: {}", path.display());
        return;
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "нет файла перечня входов {} ({error}). Создайте: {UPDATE_ENV}=1 {UPDATE_COMMAND}",
            path.display()
        )
    });
    assert_eq!(
        actual, expected,
        "scripts/flight_recorder_input_kinds.json разошёлся с InputKind::ALL (вид входа добавлен, убран или переименован). \
         Обновите файл: {UPDATE_ENV}=1 {UPDATE_COMMAND}, затем проверьте, что читателю входов на ПК этот вид знаком"
    );
}

#[test]
fn the_generated_file_is_valid_json_with_every_kind_exactly_once() {
    // Сам текст, который тест кладёт в файл, обязан быть JSON-ом нужной формы: Python читает его `json.load`.
    let parsed: Value = serde_json::from_str(&expected_file_text()).expect("текст перечня — JSON");
    let kinds = parsed["kinds"].as_array().expect("массив kinds");
    assert_eq!(kinds.len(), InputKind::ALL.len(), "по строке на каждый вид");
    for kind in InputKind::ALL {
        let name = kind.wire_name();
        let hits = kinds
            .iter()
            .filter(|entry| {
                entry["k"] == name.kind
                    && match name.subkind {
                        Some(subkind) => entry["sub"] == subkind,
                        None => entry["sub"].is_null(),
                    }
                    && match name.reason {
                        Some(reason) => entry["reason"] == reason,
                        None => entry["reason"].is_null(),
                    }
            })
            .count();
        assert_eq!(hits, 1, "{kind:?}: в перечне должен быть ровно один раз");
    }
}
