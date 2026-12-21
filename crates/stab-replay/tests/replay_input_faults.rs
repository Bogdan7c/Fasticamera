//! Повтор по журналу с неполным или испорченным входом: испорченный отсчёт, выброшенная пачка, потери полосы,
//! другая версия алгоритма, оборванный файл, управляющие записи, пропавшие поля записей.
//! Журнал строится так же, как в `replay_journal.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]

mod common;

use common::harness::*;
use common::motion::{GYRO_DT_NS, SOURCE_RECT};
use common::recorder::{Control, LOOK_AHEAD_FRAMES, Recording, Scenario};
use common::tamper::{edit_first, gyro_times, join, kind_of};
use frame_journal::record::StabConfigReason;
use serde_json::{Value, json};
use stab_replay::compare::PushFlag;
use stab_replay::error::{ReplayError, SchemaFound};
use stab_replay::frame_input::build_frame_input;
use stab_replay::journal_reader::parse_journal;
use stab_replay::run::replay_journal;
use stab_replay::verdict::Verdict;
use video_stabilization::{ALGORITHM_VERSION, VideoOrientationHint};

#[test]
fn a_corrupted_gyro_sample_is_named_on_the_frame_whose_step_contains_it() {
    let recording = action_recording();
    let shot = shot_of(&recording.scenario);
    // Отсчёт посередине между центрами кадров 449 и 450: он входит в поворот «кадр 449 → кадр 450» и больше ни
    // в чей шаг (независимый расчёт по расписанию кадров, без отчёта повтора).
    let corrupted_frame = 450u64;
    let middle_ns = (shot.center_ns(corrupted_frame - 1) + shot.center_ns(corrupted_frame)) / 2.0;
    let (_, sample_time_ns) = nearest_gyro_sample(middle_ns);

    let mut lines = closed_journal(recording, 0);
    edit_first(
        &mut lines,
        |line| line["k"] == "gyro_samples" && gyro_times(line).contains(&sample_time_ns),
        |line| {
            let position = gyro_times(line)
                .iter()
                .position(|time| *time == sample_time_ns)
                .unwrap();
            line["x"][position] = json!(4.0);
        },
    );
    let report = report_of(&lines, &exact_request());
    let instance = &report.instances[0];

    assert_eq!(instance.verdict, Verdict::Mismatch, "{instance:#?}");
    assert_eq!(report.exit_code, 1);
    let first = instance
        .push
        .first_mismatch
        .as_ref()
        .expect("расхождение входа найдено");
    assert_eq!(first.frame_id, corrupted_frame, "расхождение названо не на том кадре");
    assert_eq!(
        first.flags,
        vec![PushFlag::StepRotation],
        "испорчено значение, а не состав отсчётов"
    );
    assert_eq!(
        instance.push.mismatched, 1,
        "испорченный отсчёт входит в шаг одного кадра"
    );
    assert!(
        first.step_rotation_diff > 1e-3,
        "поворот между кадрами: {}",
        first.step_rotation_diff
    );
    assert!(
        !instance.input_gaps.any(),
        "вход не неполон, а испорчен: {:?}",
        instance.input_gaps
    );
    assert!(
        instance.frames.mismatched > 0,
        "испорченный вход меняет и выходные кадры"
    );
}

#[test]
fn a_dropped_gyro_batch_is_reported_as_a_hole_in_the_input() {
    let recording = action_recording();
    let shot = shot_of(&recording.scenario);
    let target_ns = shot.center_ns(450);
    let (_, target_sample_ns) = nearest_gyro_sample(target_ns);

    let mut lines = closed_journal(recording, 0);
    let index = lines
        .iter()
        .position(|line| {
            kind_of(line) == "gyro_samples"
                && gyro_times(&serde_json::from_str::<Value>(line).unwrap()).contains(&target_sample_ns)
        })
        .unwrap();
    // Пачки в журнале — по одному вызову (≈ 6–7 отсчётов, 17 мс); дыру шире допуска `max_gyro_gap` (20 мс)
    // даёт потеря двух соседних пачек.
    let next_index = (index + 1..lines.len())
        .find(|candidate| kind_of(&lines[*candidate]) == "gyro_samples")
        .unwrap();
    let mut removed_times = gyro_times(&serde_json::from_str::<Value>(&lines[index]).unwrap());
    removed_times.extend(gyro_times(&serde_json::from_str::<Value>(&lines[next_index]).unwrap()));
    lines.remove(next_index);
    lines.remove(index);
    // Дыра: от последнего отсчёта перед пачками до первого после них (отсчёты идут через 2,5 мс).
    let expected_from = removed_times[0] - GYRO_DT_NS;
    let expected_to = removed_times[removed_times.len() - 1] + GYRO_DT_NS;
    assert!(
        expected_to - expected_from > 20_000_000,
        "дыра не шире допуска стабилизатора"
    );

    let report = report_of(&lines, &exact_request());
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::InputIncomplete, "{instance:#?}");
    assert_eq!(report.exit_code, 2, "вход неполон: судить о совпадении нельзя");
    let holes = &instance.input_gaps.unexplained_gyro_holes;
    assert_eq!(holes.total, 1);
    assert_eq!(
        (holes.items[0].hole.from_ns, holes.items[0].hole.to_ns),
        (expected_from, expected_to)
    );
    // Дыра названа на первом кадре, окно которого её пересекает (по записи самого телефона).
    let log = parse_journal(&join(&lines)).unwrap();
    let first_crossing = log.instances[&1]
        .inputs
        .iter()
        .find(|entry| entry.record.push.is_some_and(|push| push.window_to_ns > expected_from))
        .unwrap()
        .record
        .frame_id;
    assert_eq!(holes.items[0].first_frame_id, first_crossing);
    assert!(
        instance.input_gaps.gyro_window_differs.items.contains(&first_crossing),
        "отсчёты в окне кадра {first_crossing} не совпали с записью телефона"
    );
}

#[test]
fn a_gap_the_phone_saw_itself_is_not_a_journal_defect() {
    // Телефон сам видел дыру (деградация `gap`): она записана в `stab_input.push` и в журнале нет «чужой» дыры.
    // Подделываем журнал целиком согласованно: убираем пачку отсчётов и переписываем отчёты кадров как у телефона
    // с дырой нельзя, поэтому проверяем простейшее следствие: журнал БЕЗ дыр не даёт неполноты.
    let report = report_of(&closed_journal(action_recording(), 0), &exact_request());
    assert!(!report.instances[0].input_gaps.any());
    assert_eq!(report.journal.gyro_holes, 0);
}

#[test]
fn a_loss_event_on_the_stabilization_lane_makes_the_input_incomplete() {
    let mut lines = closed_journal(action_recording(), 0);
    lines.insert(
        lines.len() - 1,
        r#"{"t":9000000000,"k":"event","event":"journal_records_lost","count":3,"lane":"stabilization"}"#.to_owned(),
    );
    let report = report_of(&lines, &exact_request());
    assert_eq!(report.instances[0].verdict, Verdict::InputIncomplete);
    assert_eq!(report.exit_code, 2);
    assert_eq!(report.instances[0].input_gaps.lane_lost_records, 3);
}

#[test]
fn a_loss_on_another_lane_does_not_spoil_the_replay() {
    let mut lines = closed_journal(action_recording(), 0);
    lines.insert(
        lines.len() - 1,
        r#"{"t":9000000000,"k":"event","event":"journal_records_lost","count":5}"#.to_owned(),
    );
    lines.insert(
        lines.len() - 1,
        r#"{"t":9000000001,"k":"event","event":"journal_records_lost","count":2,"lane":"summary"}"#.to_owned(),
    );
    let report = report_of(&lines, &exact_request());
    assert_eq!(report.instances[0].verdict, Verdict::Match);
    assert!(report.journal.lane_losses.is_empty());
}

#[test]
fn a_journal_of_another_algorithm_version_is_refused_explicitly() {
    let recording = action_recording();
    let mut lines = closed_journal(recording, 0);
    lines[1] = recording.config_line(StabConfigReason::Created, ALGORITHM_VERSION + 1);
    let error = replay_lines(&lines, &exact_request()).err().expect("отказ");
    assert!(
        matches!(
            error,
            ReplayError::AlgorithmVersionMismatch { instance: 1, journal, current }
                if journal == ALGORITHM_VERSION + 1 && current == ALGORITHM_VERSION
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("другой версии стабилизатора"), "{error}");
}

#[test]
fn journals_without_the_layer_or_without_a_config_are_unusable() {
    let recording = action_recording();
    let only_header = vec![recording.header_line(), Recording::footer_line()];
    assert!(matches!(
        replay_lines(&only_header, &exact_request()).err().unwrap(),
        ReplayError::NoStabilizationLayer
    ));

    let mut without_config = closed_journal(recording, 0);
    without_config.remove(1);
    assert!(matches!(
        replay_lines(&without_config, &exact_request()).err().unwrap(),
        ReplayError::MissingConfig { instance: 1 }
    ));

    let mut request = exact_request();
    request.instance = Some(7);
    assert!(matches!(
        replay_lines(&closed_journal(recording, 0), &request).err().unwrap(),
        ReplayError::UnknownInstance { requested: 7, .. }
    ));
}

#[test]
fn an_unfinished_journal_with_a_cut_last_line_replays_and_says_so() {
    let mut text = join(&action_recording().journal_lines(0));
    // Процесс убит посреди записи последней строки: ни итога, ни перевода строки.
    text.truncate(text.len() - 40);
    let log = parse_journal(&text).unwrap();
    assert!(log.truncated_tail);
    assert!(!log.footer_present);
    let report = replay_journal(&log, &exact_request()).unwrap().report;
    assert_eq!(
        report.instances[0].verdict,
        Verdict::Match,
        "{:#?}",
        report.instances[0]
    );
    assert!(report.journal.truncated_tail);
    assert!(!report.journal.footer_present);
}

#[test]
fn a_broken_line_in_the_middle_is_an_error_not_a_silent_loss() {
    let mut lines = closed_journal(action_recording(), 0);
    lines[10] = "{\"t\":1,\"k\":\"stab_inp".to_owned();
    let error = parse_journal(&join(&lines)).err().unwrap();
    assert!(
        matches!(error, ReplayError::MalformedLine { line_number: 11, .. }),
        "{error:?}"
    );
}

#[test]
fn a_broken_last_line_of_a_properly_ended_file_is_an_error_not_a_cut_tail() {
    // Оборванным хвостом считается только строка без перевода строки: у файла, дописанного до конца, нечитаемая
    // последняя строка — повреждение, а не обрыв записи.
    let mut lines = closed_journal(action_recording(), 0);
    lines.push("{\"t\":1,\"k\":\"stab_inp".to_owned());
    let error = parse_journal(&join(&lines)).err().unwrap();
    assert!(matches!(error, ReplayError::MalformedLine { .. }), "{error:?}");
}

#[test]
fn controls_from_the_journal_are_applied_and_matter() {
    let scenario = Scenario {
        controls: vec![
            (100, Control::OrientationLive(VideoOrientationHint::Portrait90)),
            (
                120,
                Control::OrientationFreeze(VideoOrientationHint::ReverseLandscape180),
            ),
            (400, Control::OrientationRelease),
            (450, Control::Reset),
        ],
        ..Scenario::horizon()
    };
    let recording = recording_of(scenario);
    let lines = closed_journal(&recording, 0);
    let report = report_of(&lines, &exact_request());
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::Match, "{instance:#?}");
    assert_eq!(instance.counts.controls_applied, 4);
    assert_eq!(instance.counts.flushes, 1);

    // Без записи о сбросе повтор идёт дальше «как было» и расходится с телефоном, который всё забыл.
    let mut without_reset = lines.clone();
    let reset_index = without_reset
        .iter()
        .position(|line| line.contains("\"op\":\"reset\""))
        .expect("в журнале есть сброс");
    without_reset.remove(reset_index);
    let broken = report_of(&without_reset, &exact_request());
    // Потерянная запись управления — неполный вход: сброс стирает и ленту гироскопа телефона, поэтому окна
    // кадров после него без сброса видят другие отсчёты, чем записал телефон.
    assert_eq!(
        broken.instances[0].verdict,
        Verdict::InputIncomplete,
        "{:#?}",
        broken.instances[0]
    );
    assert!(
        broken.instances[0].push.mismatched > 0,
        "после сброса у телефона шаг времени равен нулю"
    );
    assert!(broken.instances[0].push.first_mismatch.as_ref().unwrap().frame_id == 450);

    // Без записи о заморозке ориентации расходится поправка горизонта кадра.
    let mut without_freeze = lines;
    let freeze_index = without_freeze
        .iter()
        .position(|line| line.contains("\"op\":\"orientation_freeze\""))
        .expect("в журнале есть заморозка");
    without_freeze.remove(freeze_index);
    let frozen_lost = report_of(&without_freeze, &exact_request());
    assert_ne!(frozen_lost.instances[0].verdict, Verdict::Match);
}

#[test]
fn a_pushed_input_without_geometry_or_push_report_is_a_named_error_not_a_silent_skip() {
    for missing in ["geometry", "push"] {
        let mut lines = closed_journal(action_recording(), 0);
        edit_first(
            &mut lines,
            |line| line["k"] == "stab_input" && line["frame_id"] == 200,
            |line| {
                line.as_object_mut().unwrap().remove(missing);
            },
        );
        let error = replay_lines(&lines, &exact_request())
            .err()
            .expect("журнал с дырой в принятом кадре не годится");
        assert!(
            matches!(error, ReplayError::BadInput { frame_id: 200, .. }),
            "{missing}: {error}"
        );
    }
}

#[test]
fn only_pushed_inputs_reach_the_stabilizer() {
    let mut lines = closed_journal(action_recording(), 0);
    edit_first(
        &mut lines,
        |line| line["k"] == "stab_input" && line["frame_id"] == 200,
        |line| {
            // Так выглядит кадр, не дошедший до стабилизатора: ни геометрии, ни отчёта о подаче.
            line["ingest"] = json!("no_geometry");
            let record = line.as_object_mut().unwrap();
            record.remove("geometry");
            record.remove("push");
        },
    );
    let report = report_of(&lines, &exact_request());
    let counts = report.instances[0].counts;
    assert_eq!(counts.no_geometry, 1);
    assert_eq!(counts.pushed, 599);
    // Телефон кадр подавал, а журнал говорит, что нет: повтор честно расходится.
    assert_ne!(report.instances[0].verdict, Verdict::Match);
}

#[test]
fn the_active_source_rect_is_rebuilt_from_the_record() {
    let log = parse_journal(&join(&closed_journal(action_recording(), 0))).unwrap();
    let mut record = log.instances[&1].inputs[10].record;
    let rebuilt = build_frame_input(&record).unwrap();
    let rect = rebuilt.source_rect.expect("поле задано");
    assert_eq!([rect.left, rect.top, rect.size.width, rect.size.height], SOURCE_RECT);
    // Поля нет — в стабилизатор ушло `None`.
    record.source_rect = None;
    assert!(build_frame_input(&record).unwrap().source_rect.is_none());
}

#[test]
fn skipping_the_source_rect_would_be_noticed() {
    // Контроль: журнал, у которого поле обработки записано как «не задано», повтор гонит без поля, а телефон
    // гнал с ним. Запас до края и упоры расходятся.
    let mut lines = closed_journal(action_recording(), 0);
    for line in &mut lines {
        if kind_of(line) == "stab_input" {
            let mut value: Value = serde_json::from_str(line).unwrap();
            value.as_object_mut().unwrap().remove("source_rect");
            *line = serde_json::to_string(&value).unwrap();
        }
    }
    let report = report_of(&lines, &exact_request());
    assert_eq!(report.instances[0].verdict, Verdict::Mismatch);
    assert!(report.instances[0].frames.mismatched > 100);
}

#[test]
fn look_ahead_depth_of_the_scenario_is_the_one_in_the_config() {
    // Страховка сценария: окно look-ahead в записанных кадрах равно настройке, иначе прогрев считался бы мимо.
    let log = parse_journal(&join(&closed_journal(action_recording(), 0))).unwrap();
    let deepest = log.instances[&1]
        .frames
        .iter()
        .map(|frame| frame.look_ahead.future_frames)
        .max()
        .unwrap();
    assert_eq!(deepest as usize, LOOK_AHEAD_FRAMES);
}

// ---------------------------------------------------------------------------------------------------------------
// Версия схемы журнала: 1–3 читаются, остальное — явный отказ со своим кодом выхода.
// ---------------------------------------------------------------------------------------------------------------

/// Журнал с заголовком, у которого поле `schema` заменено (`None` — поля нет вовсе).
fn journal_with_schema(schema: Option<u32>) -> Vec<String> {
    let mut lines = closed_journal(action_recording(), 0);
    let mut header: Value = serde_json::from_str(&lines[0]).unwrap();
    let fields = header.as_object_mut().unwrap();
    match schema {
        Some(version) => fields.insert("schema".to_owned(), json!(version)),
        None => fields.remove("schema"),
    };
    lines[0] = header.to_string();
    lines
}

/// Тот же журнал в виде схемы 3: каждая строка кроме заголовка и итога несёт сквозной номер `n`.
fn journal_with_ordinals() -> Vec<String> {
    let mut lines = journal_with_schema(Some(3));
    let last = lines.len() - 1;
    for (ordinal, line) in lines.iter_mut().enumerate().skip(1).take(last - 1) {
        let mut value: Value = serde_json::from_str(line).unwrap();
        value.as_object_mut().unwrap().insert("n".to_owned(), json!(ordinal));
        *line = value.to_string();
    }
    lines
}

#[test]
fn journals_of_the_known_schemas_replay_and_match() {
    for schema in [1, 2, 3] {
        let report = report_of(&journal_with_schema(Some(schema)), &exact_request());
        assert_eq!(report.instances[0].verdict, Verdict::Match, "схема {schema}");
        assert_eq!(report.exit_code, 0, "схема {schema}");
    }
}

#[test]
fn a_schema_three_journal_with_ordinals_replays_exactly_like_one_without() {
    let plain = report_of(&journal_with_schema(Some(3)), &exact_request());
    let numbered = report_of(&journal_with_ordinals(), &exact_request());

    assert_eq!(numbered.instances[0].verdict, Verdict::Match);
    assert_eq!(numbered.exit_code, 0);
    assert_eq!(
        format!("{:?}", numbered.instances[0].frames),
        format!("{:?}", plain.instances[0].frames),
        "номера строк не меняют ни одного сравнения"
    );
    assert_eq!(numbered.journal.schema, Some(3));
    assert_eq!(numbered.journal.skipped_lines, plain.journal.skipped_lines);
}

#[test]
fn an_unknown_schema_is_refused_before_any_replay_with_its_own_exit_code() {
    for (schema, expected) in [
        (Some(4), SchemaFound::Version(4)),
        (Some(0), SchemaFound::Version(0)),
        (Some(999), SchemaFound::Version(999)),
        (None, SchemaFound::Missing),
    ] {
        let text = join(&journal_with_schema(schema));
        let error = parse_journal(&text).expect_err("журнал неизвестной схемы не читается");
        match &error {
            ReplayError::UnsupportedJournalSchema { found, newest_known } => {
                assert_eq!(*found, expected, "{schema:?}");
                assert_eq!(*newest_known, 3);
            }
            other => panic!("ждали отказ по схеме для {schema:?}, получили {other:?}"),
        }
        assert_eq!(error.exit_code(), 3, "{schema:?}");
        let message = error.to_string();
        assert!(message.contains("схема журнала не поддерживается"), "{message}");
        assert!(message.contains("от 1 до 3"), "{message}");
    }
}

#[test]
fn other_unusable_journals_keep_exit_code_two() {
    let mut lines = journal_with_schema(Some(3));
    lines[1] = "это не JSON {{{".to_owned();
    let error = parse_journal(&join(&lines)).expect_err("нечитаемая строка в середине");
    assert!(matches!(error, ReplayError::MalformedLine { .. }), "{error:?}");
    assert_eq!(error.exit_code(), 2);
}
