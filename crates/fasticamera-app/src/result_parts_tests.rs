//! Тесты протокола частей результата: сборка без потерь, лимит строки с учётом экранирования,
//! предел размера, общий с ПК эталон.

use std::path::PathBuf;

use serde_json::Value;

use super::*;

/// Разбор одной строки части так, как это делает ПК (`scripts/smoke_result_parts.py`).
struct ParsedPart {
    group_id: String,
    part_index: usize,
    part_count: usize,
    json_bytes: usize,
    fragment: String,
}

fn parse_part(line: &str) -> ParsedPart {
    let body = line.strip_prefix(RESULT_PART_PREFIX).expect("префикс части");
    let record: Value = serde_json::from_str(body).expect("тело части — JSON");
    ParsedPart {
        group_id: record["id"].as_str().expect("id").to_owned(),
        part_index: usize::try_from(record["i"].as_u64().expect("i")).expect("i влезает в usize"),
        part_count: usize::try_from(record["n"].as_u64().expect("n")).expect("n влезает в usize"),
        json_bytes: usize::try_from(record["len"].as_u64().expect("len")).expect("len влезает в usize"),
        fragment: record["d"].as_str().expect("d").to_owned(),
    }
}

/// Собирает JSON по протоколу и проверяет всё, что проверяет ПК: одну группу, номера по порядку,
/// число частей, длину и контрольную сумму.
fn reassemble(lines: &[String]) -> String {
    let parts: Vec<ParsedPart> = lines.iter().map(|line| parse_part(line)).collect();
    let first = parts.first().expect("хотя бы одна часть");
    let mut assembled = String::new();
    for (expected_index, part) in parts.iter().enumerate() {
        assert_eq!(part.group_id, first.group_id, "одна группа");
        assert_eq!(part.part_count, parts.len(), "n равно числу выданных строк");
        assert_eq!(part.json_bytes, first.json_bytes);
        assert_eq!(part.part_index, expected_index, "части идут по порядку");
        assembled.push_str(&part.fragment);
    }
    assert_eq!(assembled.len(), first.json_bytes, "полная длина сошлась");
    assert_eq!(
        format!("{:08x}", crc32_ieee(assembled.as_bytes())),
        first.group_id,
        "контрольная сумма сошлась"
    );
    assembled
}

fn assert_every_line_fits_logcat(lines: &[String]) {
    for (index, line) in lines.iter().enumerate() {
        assert!(
            line.len() <= LOGCAT_MAX_TEXT_BYTES,
            "часть {index}: {} байт при пределе {LOGCAT_MAX_TEXT_BYTES}",
            line.len()
        );
    }
}

/// Разбивает, проверяет лимит строк и обратную сборку; возвращает строки.
fn split_and_verify(json: &str) -> Vec<String> {
    let lines = split_into_part_lines(json).expect("делится на части");
    assert_every_line_fits_logcat(&lines);
    assert_eq!(reassemble(&lines), json, "сборка байт-в-байт тот же JSON");
    lines
}

#[test]
fn crc32_matches_the_standard_check_value() {
    // Стандартный контрольный вектор CRC-32/IEEE; он же у `zlib.crc32` на ПК.
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32_ieee(b""), 0);
}

#[test]
fn russian_text_with_quotes_and_backslashes_survives_the_round_trip() {
    let note = "Отчёт «video»: путь C:\\clips\\take \"один\" — готово ✓ 😀; ".repeat(200);
    let json = serde_json::json!({"scenario": "video", "report": {"notes": note}}).to_string();
    assert!(json.len() > 3 * LOGCAT_MAX_TEXT_BYTES, "тест должен быть многочастным");
    let lines = split_and_verify(&json);
    assert!(lines.len() >= 3, "частей: {}", lines.len());
}

#[test]
fn worst_case_escaping_inflation_still_fits_every_line() {
    // Кавычки удваиваются при экранировании, управляющие символы раздуваются в шесть раз.
    for symbol in ['"', '\\', '\u{1}', '\n', 'ы', '😀'] {
        let json = symbol.to_string().repeat(MAX_PARTED_JSON_BYTES / symbol.len_utf8());
        assert!(json.len() <= MAX_PARTED_JSON_BYTES);
        split_and_verify(&json);
    }
}

#[test]
fn cut_never_lands_inside_a_character_whatever_the_alignment() {
    // Двухбайтовые и четырёхбайтовые символы с разным сдвигом: разрез попадает в разные места
    // относительно границы бюджета. Если бы разрез шёл по байтам, `&str`-срез упал бы или склейка разошлась.
    for shift in 0..8 {
        for symbol in ["ы", "😀", "\"ы"] {
            let json = format!("{}{}", "a".repeat(shift), symbol.repeat(4_000));
            split_and_verify(&json);
        }
    }
}

#[test]
fn short_and_empty_json_become_one_part() {
    for json in ["", "{}", r#"{"a":1}"#] {
        let lines = split_and_verify(json);
        assert_eq!(lines.len(), 1, "{json:?}");
    }
}

#[test]
fn json_at_the_limit_is_split_and_one_byte_over_is_an_explicit_error() {
    let at_limit = "z".repeat(MAX_PARTED_JSON_BYTES);
    split_and_verify(&at_limit);

    let over_limit = "z".repeat(MAX_PARTED_JSON_BYTES + 1);
    let error = split_into_part_lines(&over_limit).expect_err("сверх предела — ошибка");
    assert_eq!(
        error,
        ResultPartsError::TooLarge {
            json_bytes: MAX_PARTED_JSON_BYTES + 1,
            max_bytes: MAX_PARTED_JSON_BYTES,
        }
    );
    assert!(error.to_string().contains("не помещается"), "{error}");
}

#[test]
fn group_id_depends_only_on_content_so_echo_copies_share_it() {
    let json = "ы".repeat(5_000);
    let first = split_and_verify(&json);
    let second = split_and_verify(&json);
    assert_eq!(first, second, "повторная выдача — те же строки");
    let other = split_and_verify(&"ъ".repeat(5_000));
    assert_ne!(parse_part(&first[0]).group_id, parse_part(&other[0]).group_id);
}

/// Эталон протокола, общий с python-тестом `scripts/tests/test_smoke_result_parts.py`.
fn reference_fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/tests/fixtures/smoke/result_parts_reference.json")
}

/// Фиксированный вход эталона: русский текст, кавычки, обратные слеши, 4-байтовый символ и
/// управляющие символы (в JSON они уже экранированы, во фрагменте экранируются ещё раз).
fn reference_json() -> String {
    let notes = "Отчёт сценария «video»: путь C:\\clips\\take \"один\" — готово ✓ 😀; ".repeat(70);
    serde_json::json!({
        "scenario": "video",
        "status": "passed",
        "report": {"notes": notes, "breaks": "первая\nвторая\tтретья"},
    })
    .to_string()
}

/// Регенерация эталона (только когда протокол меняют осознанно и вместе с python-сборщиком):
/// `cargo test -p fasticamera-app --lib result_parts::tests::regenerate_reference_fixture -- --ignored`
#[test]
#[ignore = "пишет файл эталона; запускать вручную при осознанной смене протокола"]
fn regenerate_reference_fixture() {
    let json = reference_json();
    let lines = split_into_part_lines(&json).expect("делится на части");
    let fixture = serde_json::json!({
        "comment": "Эталон протокола FASTICAMERA_RESULT_PART: фиксированный JSON и ровно те строки, что выдаёт издатель (Rust). Не править руками: регенерация — см. result_parts_tests.rs.",
        "json": json,
        "lines": lines,
    });
    let text = serde_json::to_string_pretty(&fixture).expect("сериализация эталона");
    std::fs::write(reference_fixture_path(), format!("{text}\n")).expect("запись эталона");
}

#[test]
fn publisher_emits_exactly_the_reference_lines() {
    let text = std::fs::read_to_string(reference_fixture_path()).expect("файл эталона");
    let fixture: Value = serde_json::from_str(&text).expect("эталон — JSON");
    let json = reference_json();
    assert_eq!(
        fixture["json"].as_str().expect("json эталона"),
        json,
        "вход эталона изменился"
    );
    let expected_lines: Vec<String> = fixture["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .map(|line| line.as_str().expect("строка эталона").to_owned())
        .collect();
    assert!(expected_lines.len() >= 3, "эталон должен быть многочастным");
    assert_eq!(split_into_part_lines(&json).expect("части"), expected_lines);
}
