//! Повтор по журналу, сквозные проверки результата: журнал строится честным прогоном настоящего
//! `VideoStabilizer` на синтетической «ручной» съёмке с упорами и записывается тестовой разметкой (она зеркальна
//! той, что будет делать render-loop), затем `stab-replay` повторяет его и сверяет.
//!
//! ПК ↔ ПК: допуск нулевой (`Tolerances::EXACT`), совпадение обязано быть бит в бит: одинаковый код, одинаковые
//! входы и память, числа проходят через JSON теми же битами (`float_roundtrip`).
//! Здесь: совпадение с начала и с середины съёмки, прогрев, допуски, режим настройки, полная сетка.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]

mod common;

use common::tamper::join;
use stab_replay::error::ReplayError;
use stab_replay::run::ReplayRequest;

use common::harness::*;
use common::motion::FRAME_DT_NS;
use common::recorder::Recording;
use common::recorder::Scenario;
use common::tamper::edit_first;
use serde_json::json;
use stab_replay::compare::{Quantity, value_diff};
use stab_replay::engine::StartKind;
use stab_replay::journal_reader::parse_journal;
use stab_replay::policy::{DEFAULT_WARM_UP_PAST_NS, MemoryRestore, ReplayPolicy};
use stab_replay::report::ReplayReport;
use stab_replay::run::replay_journal;
use stab_replay::tolerances::Tolerances;
use stab_replay::verdict::Verdict;
use video_stabilization::StabilizerLongMemory;

#[test]
fn journal_from_the_instance_start_replays_every_frame_bit_for_bit() {
    let recording = action_recording();
    let lines = closed_journal(recording, 0);
    let log = parse_journal(&join(&lines)).unwrap();
    let recorded_frames = &log.instances[&1].frames;
    // Сценарий обязан нести упоры в край, иначе совпадение ничего не доказывает.
    let clamped = recorded_frames.iter().filter(|frame| frame.clamped).count();
    assert!(clamped > 50, "в сценарии мало упоров: {clamped}");

    let report = replay_journal(&log, &exact_request()).unwrap().report;
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::Match, "{instance:#?}");
    assert_eq!(report.exit_code, 0);
    assert_eq!(instance.start, StartKind::InstanceStart);
    assert_eq!(instance.counts.memory_restores, 0, "с начала жизни память не нужна");
    assert_eq!(instance.frames.compared, 600);
    assert_eq!(instance.frames.matched, 600);
    assert_eq!(
        instance.first_comparable.unwrap().frame_id,
        0,
        "сравнивается с первого кадра"
    );
    assert_eq!(instance.push.compared, 600);
    assert_eq!(instance.push.mismatched, 0);
    assert!(report.journal.footer_present);
    assert!(
        instance.worst.iter().all(|worst| worst.max_diff == 0.0),
        "{:?}",
        instance.worst
    );
}

/// Съёмка, начатая с середины: общие проверки для трёх режимов.
fn assert_mid_run_replay_matches(recording: &Recording) -> ReplayReport {
    let lines = closed_journal(recording, MID_RUN_START);
    let report = report_of(&lines, &exact_request());
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::Match, "{instance:#?}");
    assert_eq!(report.exit_code, 0);
    assert_eq!(instance.start, StartKind::MidRun);
    assert_eq!(instance.first_pushed.frame_id, MID_RUN_START);

    // Первый сравнимый кадр: первый выход с входом не раньше «первый кадр + 0,8 с» (независимый расчёт).
    let first_comparable = MID_RUN_START + warm_up_frames();
    assert_eq!(instance.first_comparable.unwrap().frame_id, first_comparable);
    // Выходы 348..599 плюс хвост flush: все записаны телефоном, все сравнены.
    assert_eq!(instance.frames.compared as u64, 600 - first_comparable);
    assert_eq!(instance.frames.matched, instance.frames.compared);
    // Память возвращалась после каждого вызова от начала до конца прогрева (0,8 с + бюджет 133 мс).
    let restore_calls = (DEFAULT_WARM_UP_PAST_NS + 133_000_000) / FRAME_DT_NS + 1;
    assert_eq!(instance.counts.memory_restores as i64, restore_calls);
    report
}

#[test]
fn mid_run_journal_replays_exactly_in_action_mode_with_the_long_memory() {
    let recording = action_recording();
    let lines = closed_journal(recording, MID_RUN_START);
    let log = parse_journal(&join(&lines)).unwrap();
    let instance_log = &log.instances[&1];

    // Сценарий обязан нести настоящую долгую память: к старту журнала ограничитель держит смещение после
    // упора, а на сравнимых кадрах стабилизатор упирается в край.
    let first_memory = &instance_log.inputs[0].record.memory;
    let memory = StabilizerLongMemory::from_words(first_memory.v, first_memory.w.as_slice()).unwrap();
    let held = memory.limiter.swing_offset_rad;
    assert!(
        held[0].hypot(held[1]) > 0.01,
        "к старту журнала нет смещения ограничителя: {held:?}"
    );
    let first_comparable = MID_RUN_START + warm_up_frames();
    let clamped_compared = instance_log
        .frames
        .iter()
        .filter(|frame| frame.frame_id >= first_comparable && frame.clamped)
        .count();
    assert!(
        clamped_compared > 50,
        "на сравнимых кадрах мало упоров: {clamped_compared}"
    );

    assert_mid_run_replay_matches(recording);
}

#[test]
fn mid_run_journal_replays_exactly_in_standard_mode() {
    assert_mid_run_replay_matches(standard_recording());
}

#[test]
fn mid_run_journal_replays_exactly_in_horizon_mode_with_gravity() {
    let recording = horizon_recording();
    let lines = closed_journal(recording, MID_RUN_START);
    let log = parse_journal(&join(&lines)).unwrap();
    let first_memory = &log.instances[&1].inputs[0].record.memory;
    let memory = StabilizerLongMemory::from_words(first_memory.v, first_memory.w.as_slice()).unwrap();
    assert!(
        memory.horizon.world_up_in_device.is_some(),
        "к старту журнала вертикаль неизвестна"
    );
    let report = assert_mid_run_replay_matches(recording);
    // Горизонт реально участвовал: углы горизонта сравнивались и не нулевые на записанных кадрах.
    let tilted = log.instances[&1]
        .frames
        .iter()
        .filter(|frame| frame.horizon.applied_roll_rad.abs() > 0.01)
        .count();
    assert!(tilted > 100, "горизонт почти не работал: {tilted}");
    assert_eq!(report.instances[0].mode, frame_journal::record::StabMode::Horizon);
}

#[test]
fn mid_run_journal_with_the_whole_gyro_history_compares_even_the_first_push_report() {
    // Если журнал хранит гироскоп и до первого кадра, отчёт о подаче первого кадра повтора сравним со
    // всеми остальными, кроме него самого: у первого кадра с середины нет «прошлого кадра».
    let mut lines = action_recording().journal_lines_with_full_gyro(MID_RUN_START);
    lines.push(Recording::footer_line());
    let report = report_of(&lines, &exact_request());
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::Match, "{instance:#?}");
    assert_eq!(instance.push.skipped_without_gyro_history, 0);
    assert_eq!(instance.push.compared, 300 - 1, "все подачи, кроме первой, сравнены");
}

#[test]
fn mid_run_replay_without_restored_memory_visibly_diverges() {
    // Контроль к проверкам выше: тот же журнал без восстановления памяти не совпадает.
    let lines = closed_journal(action_recording(), MID_RUN_START);
    let request = ReplayRequest {
        policy: ReplayPolicy {
            memory: MemoryRestore::Disabled,
            ..ReplayPolicy::default()
        },
        ..exact_request()
    };
    let report = report_of(&lines, &request);
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::Mismatch);
    assert_eq!(report.exit_code, 1);
    assert!(instance.frames.mismatched > 50, "{:?}", instance.frames);
    let correction = instance
        .worst
        .iter()
        .find(|worst| worst.quantity == Quantity::Limiter)
        .unwrap();
    assert!(
        correction.max_diff > 0.01,
        "без памяти ограничитель должен расходиться заметно: {correction:?}"
    );
}

#[test]
fn a_warm_up_shorter_than_the_trajectory_filter_window_does_not_match() {
    // Прошлое окно фильтра — 0,6 с: при прогреве 0,2 с повтор сравнивает кадры, у которых короткая память
    // ещё не наполнилась. Поэтому прогрев по умолчанию (0,8 с) — не придумка, а нижняя граница с запасом.
    let lines = closed_journal(action_recording(), MID_RUN_START);
    let request = ReplayRequest {
        policy: ReplayPolicy {
            warm_up_past_ns: 200_000_000,
            ..ReplayPolicy::default()
        },
        ..exact_request()
    };
    let report = report_of(&lines, &request);
    assert_eq!(report.instances[0].verdict, Verdict::Mismatch);
    assert_eq!(
        report.instances[0].first_comparable.unwrap().frame_id,
        MID_RUN_START + 12
    );
}

#[test]
fn tolerances_separate_pc_noise_from_a_real_difference() {
    // 1e-9 рад — шум порядка разницы математических библиотек: при допуске «телефон ↔ ПК» совпало, при нулевом нет.
    let noise = with_shifted_correction(1e-9);
    assert_eq!(
        report_of(&noise, &Tolerances::PHONE_VS_PC.into_request()).instances[0].verdict,
        Verdict::Match
    );
    assert_eq!(
        report_of(&noise, &exact_request()).instances[0].verdict,
        Verdict::Mismatch
    );

    // 1e-6 рад (≈ 0,003 px на кадре) уже выходит за допуск «телефон ↔ ПК» и названо на своём кадре.
    let real = with_shifted_correction(1e-6);
    let report = report_of(&real, &Tolerances::PHONE_VS_PC.into_request());
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::Mismatch);
    let worst = instance
        .worst
        .iter()
        .find(|worst| worst.quantity == Quantity::Correction)
        .unwrap();
    assert_eq!(worst.frame_id, 400);
    assert!((worst.max_diff - 1e-6).abs() < 1e-9, "{}", worst.max_diff);
    assert_eq!(worst.exceeded_frames, 1);
}

#[test]
fn flags_that_tolerances_cannot_express_are_named() {
    // Упор в край и исход — не числа с допуском: расхождение любого называется само.
    let mut lines = closed_journal(action_recording(), 0);
    edit_first(
        &mut lines,
        |line| line["k"] == "stab_frame" && line["frame_id"] == 400,
        |line| line["clamped"] = json!(!line["clamped"].as_bool().unwrap()),
    );
    let report = report_of(&lines, &Tolerances::PHONE_VS_PC.into_request());
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::Mismatch);
    let worst = &instance.worst_frames[0];
    assert_eq!(worst.frame_id, 400);
    assert_eq!(worst.flags, vec![stab_replay::compare::FrameFlag::Clamped]);
}

#[test]
fn not_a_number_matches_only_not_a_number() {
    assert_eq!(value_diff(f64::NAN, f64::NAN), 0.0);
    assert_eq!(value_diff(1.5, 1.5), 0.0);
    assert_eq!(value_diff(1.5, 1.25), 0.25);
    assert!(value_diff(f64::NAN, 1.0).is_infinite());
    assert!(value_diff(1.0, f64::NAN).is_infinite());
}

#[test]
fn tuning_runs_with_changed_settings_and_shows_both_rows() {
    let lines = closed_journal(action_recording(), 0);
    let mut request = exact_request();
    request.spec_override = Some(json!({ "crops": { "action": 1.30 } }));
    let outcome = replay_lines(&lines, &request).unwrap();
    let instance = &outcome.report.instances[0];
    assert_eq!(instance.verdict, Verdict::Tuned);
    assert_eq!(outcome.report.exit_code, 0);
    assert!(instance.config_overridden);
    // Оба ряда: журнал хранит кроп 1.18-ветки, повтор — кроп с новыми настройками.
    let row = outcome.rows.iter().find(|row| row.frame_id == 400).unwrap();
    let journal_crop = row.journal.unwrap().crop_scale;
    let replay_crop = row.replay.crop_scale;
    assert!(
        replay_crop > journal_crop + 0.05,
        "кроп журнала {journal_crop}, повтора {replay_crop}"
    );

    // Опечатка в названии настройки — явная ошибка, а не молчаливое игнорирование.
    request.spec_override = Some(json!({ "crops": { "actoin": 1.30 } }));
    assert!(matches!(
        replay_lines(&lines, &request).err().unwrap(),
        ReplayError::BadConfig { instance: 1, .. }
    ));
}

#[test]
fn full_grid_is_compared_node_by_node_in_source_pixels() {
    let recording = recording_of(Scenario {
        frames: 420,
        full_grid: true,
        ..Scenario::action()
    });
    let lines = closed_journal(&recording, 0);
    let report = report_of(&lines, &exact_request());
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::Match, "{instance:#?}");
    assert!(
        instance.worst.iter().any(|worst| worst.quantity == Quantity::GridNodes),
        "сетка не сравнивалась"
    );

    // Сдвиг одного узла на 0,001 u (≈ 4 px источника) на кадре 300 виден по узлам сетки и называет кадр.
    let mut tampered = lines;
    edit_first(
        &mut tampered,
        |line| line["k"] == "stab_grid" && line["frame_id"] == 300,
        |line| {
            let node = line["uv"][10].as_f64().unwrap();
            line["uv"][10] = json!(node + 0.001);
        },
    );
    let report = report_of(&tampered, &Tolerances::PHONE_VS_PC.into_request());
    let instance = &report.instances[0];
    assert_eq!(instance.verdict, Verdict::Mismatch, "{instance:#?}");
    let grid = instance
        .worst
        .iter()
        .find(|worst| worst.quantity == Quantity::GridNodes)
        .unwrap();
    assert_eq!(grid.frame_id, 300);
    assert_eq!(grid.exceeded_frames, 1);
    assert!(
        (grid.max_diff - 0.001 * 4096.0).abs() < 0.01,
        "разность узла: {} px",
        grid.max_diff
    );
}
