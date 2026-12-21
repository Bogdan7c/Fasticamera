#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Читатель входов (E140): круговой путь «писатель → файл → читатель», устойчивость к испорченным решениям, версии схемы.

mod common;

use std::path::Path;

use common::inputs::{anchored_action_example, input_example};
use common::{TempDir, begin, enable, end, one_of_each_kind, service_in};
use frame_journal::input_reader::{
    InputReadError, JournalInput, JournalInputs, OrdinalGap, parse_journal_inputs, read_journal_inputs,
};
use frame_journal::record::{BaseRecord, InputCause, InputKind};
use frame_journal::{JournalConfig, JournalDesired, JournalLayer, JournalService, LayerSet};

/// Пишет журнал: все примеры входов (действия — трижды: просто, с привязкой, с привязкой и причиной «начало файла»)
/// вперемешку с записями решений. Возвращает путь и входы, которые читатель обязан вернуть, в порядке отдачи.
fn write_journal_with_inputs(service: &JournalService) -> (std::path::PathBuf, Vec<JournalInput>) {
    let sink = service.sink();
    let path = begin(service, "inputs.mov");
    let mut expected = Vec::new();
    let mut decisions = one_of_each_kind(1)
        .into_iter()
        .filter(|record| !matches!(record, BaseRecord::CameraFrame(_)))
        .cycle();
    for kind in InputKind::ALL {
        let (record, input) = input_example(kind);
        sink.emit_base(|| record);
        expected.push(input);
        sink.emit_base(|| decisions.next().unwrap());
        for cause in [InputCause::Command, InputCause::JournalFileStart] {
            if let Some((record, input)) = anchored_action_example(kind, cause) {
                sink.emit_base(|| record);
                expected.push(input);
                sink.emit_base(|| decisions.next().unwrap());
            }
        }
    }
    end(service);
    (path, expected)
}

fn available(inputs: JournalInputs) -> (u32, Vec<frame_journal::input_reader::InputLine>, Vec<OrdinalGap>) {
    match inputs {
        JournalInputs::Available {
            schema,
            lines,
            ordinal_gaps,
            ..
        } => (schema, lines, ordinal_gaps),
        other => panic!("ждали входы, получили {other:?}"),
    }
}

fn journal_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn every_input_kind_written_by_the_writer_is_read_back_by_the_reader() {
    let temp = TempDir::new("reader-roundtrip");
    let service = service_in(temp.path(), common::fast_config());
    enable(&service);
    let (path, expected) = write_journal_with_inputs(&service);

    let (schema, lines, gaps) = available(read_journal_inputs(&path).unwrap());

    assert_eq!(schema, 3);
    let read: Vec<JournalInput> = lines.iter().map(|line| line.input.clone()).collect();
    assert_eq!(read, expected, "входы вернулись теми же значениями и в порядке отдачи");
    // Каждый вид входа встретился хотя бы раз: перечень не потерял ни одного.
    for kind in InputKind::ALL {
        assert!(read.iter().any(|input| input.kind() == kind), "{kind:?} не прочитан");
    }
    assert!(
        lines.windows(2).all(|pair| pair[0].n < pair[1].n),
        "входы идут по возрастанию n"
    );
    assert!(lines.iter().all(|line| line.t_ns > 0), "метка времени отдачи прочитана");
    assert!(gaps.is_empty(), "ничего не потеряно, дыр в номерах нет: {gaps:?}");
}

#[test]
fn settings_payloads_are_written_as_json_not_as_an_escaped_string() {
    let temp = TempDir::new("reader-json-payload");
    let service = service_in(temp.path(), common::fast_config());
    enable(&service);
    let (path, _) = write_journal_with_inputs(&service);

    let text = journal_text(&path);
    let state_line = text
        .lines()
        .find(|line| line.contains(r#""k":"settings_state""#))
        .unwrap();
    assert!(
        state_line.contains(r#""settings":{"video":{"fps":60},"white":{"keep":true}}"#),
        "{state_line}"
    );
    let parsed: serde_json::Value = serde_json::from_str(state_line).unwrap();
    assert!(parsed["settings"].is_object(), "настройки — объект, а не строка");
    assert_eq!(parsed["cause"], "journal_file_start");
    assert_eq!(parsed["pinned"], serde_json::json!(["video.fps"]));
}

/// Журнал с испорченными записями РЕШЕНИЙ даёт те же входы, что чистый: читатель тел решений не разбирает.
#[test]
fn damaged_decision_records_do_not_change_the_inputs() {
    let temp = TempDir::new("reader-damaged");
    let service = service_in(temp.path(), common::fast_config());
    enable(&service);
    let (path, expected) = write_journal_with_inputs(&service);
    let clean_text = journal_text(&path);
    let JournalInputs::Available {
        lines: clean_lines,
        ordinal_gaps: clean_gaps,
        skipped_by_kind: clean_skipped,
        ..
    } = parse_journal_inputs(&clean_text).unwrap()
    else {
        panic!("ждали входы");
    };
    assert_eq!(clean_lines.len(), expected.len());
    assert!(clean_gaps.is_empty());

    let mut damaged: Vec<String> = clean_text.lines().map(str::to_owned).collect();
    let mut replaced_n = None;
    let mut garbled = 0;
    for line in &mut damaged {
        if line.contains(r#""k":"video_step""#) && garbled == 0 {
            // Слово словаря, которого нет, и мусорные поля.
            *line = line.replace(
                r#""outcome":"submitted""#,
                r#""outcome":"slovo_iz_budushchego","junk":{"x":[1,2,{"y":null}]}"#,
            );
            garbled += 1;
        } else if line.contains(r#""k":"muxer_packet""#) && replaced_n.is_none() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            replaced_n = Some(value["n"].as_u64().unwrap());
            *line = "это вообще не JSON {{{".to_owned();
        }
    }
    assert_eq!(garbled, 1);
    let damaged_text = format!("{}\n", damaged.join("\n"));

    let (_, lines, gaps) = available(parse_journal_inputs(&damaged_text).unwrap());
    let JournalInputs::Available {
        unreadable_lines,
        skipped_by_kind,
        ..
    } = parse_journal_inputs(&damaged_text).unwrap()
    else {
        unreachable!()
    };

    assert_eq!(lines, clean_lines, "входы те же, что в чистом журнале");
    assert_eq!(unreadable_lines, 1, "одна не-JSON строка посчитана и не уронила чтение");
    let lost_n = replaced_n.unwrap();
    assert_eq!(
        gaps,
        vec![OrdinalGap {
            first_missing: lost_n,
            last_missing: lost_n
        }],
        "место нечитаемой строки видно дырой в номерах"
    );
    assert_eq!(
        skipped_by_kind.get("video_step"),
        clean_skipped.get("video_step"),
        "запись решения с неизвестным словом пропущена по виду, как и чистая"
    );
    assert_eq!(
        skipped_by_kind.get("muxer_packet").copied().unwrap_or(0) + 1,
        clean_skipped["muxer_packet"],
        "заменённая строка выпала из счёта пропущенных и попала в нечитаемые"
    );
}

#[test]
fn inputs_come_back_ordered_by_n_not_by_position_in_the_file() {
    let temp = TempDir::new("reader-order");
    let service = service_in(temp.path(), common::fast_config());
    enable(&service);
    let (path, expected) = write_journal_with_inputs(&service);
    let text = journal_text(&path);
    let mut body: Vec<&str> = text.lines().collect();
    let header = body.remove(0);
    body.reverse();
    let shuffled = format!("{header}\n{}\n", body.join("\n"));

    let (_, lines, _) = available(parse_journal_inputs(&shuffled).unwrap());

    let read: Vec<JournalInput> = lines.into_iter().map(|line| line.input).collect();
    assert_eq!(read, expected, "порядок задаёт номер n, а не строка файла");
}

#[test]
fn a_journal_of_schema_two_or_one_has_no_inputs_and_says_so() {
    for schema in [1, 2] {
        let text = format!(
            "{{\"k\":\"header\",\"schema\":{schema}}}\n{{\"t\":1,\"k\":\"action\",\"action\":\"exposure_bias\",\"ev\":1.0}}\n"
        );
        assert_eq!(
            parse_journal_inputs(&text).unwrap(),
            JournalInputs::PredatesInputs { schema },
            "схема {schema}"
        );
    }
}

#[test]
fn a_newer_schema_is_refused_with_a_clear_message() {
    let error = parse_journal_inputs("{\"k\":\"header\",\"schema\":4}\n").unwrap_err();
    assert!(
        matches!(error, InputReadError::UnsupportedSchema { found: 4 }),
        "{error:?}"
    );
    assert!(error.to_string().contains("новее"), "{error}");
}

#[test]
fn a_file_that_is_not_a_journal_is_refused() {
    for (text, why) in [
        ("", "пустой файл"),
        ("{\"k\":\"footer\"}\n", "первая строка не заголовок"),
        ("{\"k\":\"header\"}\n", "в заголовке нет схемы"),
        ("совсем не json\n", "первая строка не JSON"),
    ] {
        let error = parse_journal_inputs(text).unwrap_err();
        assert!(matches!(error, InputReadError::NotAJournal { .. }), "{why}: {error:?}");
    }
}

#[test]
fn an_input_line_that_cannot_be_read_is_an_error_naming_its_line() {
    let temp = TempDir::new("reader-bad-input");
    let service = service_in(temp.path(), common::fast_config());
    enable(&service);
    let (path, _) = write_journal_with_inputs(&service);
    let text = journal_text(&path);
    let mut body: Vec<String> = text.lines().map(str::to_owned).collect();
    let index = body
        .iter()
        .position(|line| line.contains(r#""action":"exposure_bias""#))
        .unwrap();
    body[index] = body[index].replace(r#""ev":-0.5"#, r#""ev":"не число""#);
    let broken = format!("{}\n", body.join("\n"));

    let error = parse_journal_inputs(&broken).unwrap_err();

    match error {
        InputReadError::BadInputLine { line_number, kind, .. } => {
            assert_eq!(line_number, index + 1);
            assert_eq!(kind, "action/exposure_bias");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_cut_last_line_is_a_truncated_tail_not_a_lost_input() {
    let temp = TempDir::new("reader-truncated");
    let service = service_in(temp.path(), common::fast_config());
    enable(&service);
    let (path, expected) = write_journal_with_inputs(&service);
    let text = journal_text(&path);
    let mut body: Vec<&str> = text.lines().collect();
    body.pop(); // итог
    let last = body.pop().unwrap();
    let cut = &last[..last.len() / 2];
    let cut_text = format!("{}\n{cut}", body.join("\n"));

    let inputs = parse_journal_inputs(&cut_text).unwrap();

    let JournalInputs::Available {
        lines,
        truncated_tail,
        unreadable_lines,
        ..
    } = inputs
    else {
        panic!("ждали входы");
    };
    assert!(truncated_tail);
    assert_eq!(unreadable_lines, 0, "оборванный хвост не считается испорченной строкой");
    assert!(lines.len() >= expected.len() - 1, "прочитано всё, кроме оборванного");
}

#[test]
fn a_file_cut_in_the_middle_of_a_cyrillic_letter_is_a_truncated_tail_but_a_broken_whole_line_is_an_error() {
    let temp = TempDir::new("reader-cut-utf8");
    let service = service_in(temp.path(), common::fast_config());
    enable(&service);
    let (path, expected) = write_journal_with_inputs(&service);
    let text = journal_text(&path);
    let mut body: Vec<&str> = text.lines().collect();
    body.pop(); // итог: файл оборван, итога нет
    let whole_lines = format!("{}\n", body.join("\n"));
    // Писатель успел записать половину строки, и обрыв пришёлся на середину буквы «и» (2 байта в UTF-8).
    let cut_line = "{\"t\":1,\"n\":999999,\"k\":\"settings_change\",\"label\":\"при".as_bytes();
    let mut cut_file = whole_lines.clone().into_bytes();
    cut_file.extend_from_slice(&cut_line[..cut_line.len() - 1]);
    let cut_path = temp.path().join("cut-in-letter.journal.jsonl");
    std::fs::write(&cut_path, &cut_file).unwrap();

    let JournalInputs::Available {
        lines,
        truncated_tail,
        unreadable_lines,
        ..
    } = read_journal_inputs(&cut_path).expect("оборванная буква в хвосте — не порча файла")
    else {
        panic!("ждали входы");
    };
    assert!(truncated_tail, "хвост с оборванной буквой — оборванная строка");
    assert_eq!(unreadable_lines, 0);
    assert_eq!(lines.len(), expected.len(), "все целые строки прочитаны");

    // Та же порча внутри целой строки (после неё есть перевод строки) — это испорченный файл, а не обрыв записи.
    let mut broken_file = cut_file.clone();
    broken_file.push(b'\n');
    let broken_path = temp.path().join("broken-in-the-middle.journal.jsonl");
    std::fs::write(&broken_path, &broken_file).unwrap();
    let refused = read_journal_inputs(&broken_path).expect_err("неверный UTF-8 в целой строке — ошибка");
    assert!(matches!(refused, InputReadError::Io { .. }), "{refused:?}");
}

#[test]
fn without_a_layer_the_inputs_are_still_written() {
    // FR108: записи-входы пишутся при любых слоях, в том числе когда слоёв нет вовсе.
    let temp = TempDir::new("reader-no-layers");
    let service = service_in(temp.path(), JournalConfig::default());
    service.set_desired(JournalDesired::enabled(LayerSet::empty()));
    let (path, expected) = write_journal_with_inputs(&service);
    let (_, lines, _) = available(read_journal_inputs(&path).unwrap());
    assert_eq!(lines.len(), expected.len());

    let temp = TempDir::new("reader-all-layers");
    let service = service_in(temp.path(), JournalConfig::default());
    service.set_desired(JournalDesired::enabled(
        LayerSet::empty()
            .with(JournalLayer::Stabilization)
            .with(JournalLayer::SpeedEncoder),
    ));
    let (path, expected) = write_journal_with_inputs(&service);
    let (_, lines, _) = available(read_journal_inputs(&path).unwrap());
    assert_eq!(lines.len(), expected.len(), "слои входов не меняют");
}
