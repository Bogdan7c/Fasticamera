//! Подложенные сбои камеры: инструмент сам называет кадр, номер запроса и числа «запрошено/применено».

use super::stand::{self, ChainSetup, PipelineDelay};
use super::tool_checks::{assert_every_compared_counter_is_ok, counter_entry, reconciliation_of};
use super::{tool, tool_available, warmed_up};

/// Прогон с подложенным сбоем: взвод после прогрева, ступенька света (AE меняет запрос — сбой ляжет на новый запрос).
fn run_with_fault(fault: stand::CameraFault, label: &'static str) -> Option<(ChainStandOutcome, stand::ChainRun)> {
    let mut stand = warmed_up(ChainSetup::new(label, PipelineDelay::frames(4)))?;
    let before = stand.counters_snapshot();
    stand.arm_fault(fault);
    stand.rig.light *= 4.0;
    stand.run(60);
    let at_stop = stand.counters_snapshot();
    let faulted = stand.faulted_frames().to_vec();
    let run = stand.finish();
    assert_eq!(run.file.records_lost, 0);
    Some((
        ChainStandOutcome {
            faulted,
            before,
            at_stop,
        },
        run,
    ))
}

/// Что стенд знает о прогоне после его конца.
struct ChainStandOutcome {
    faulted: Vec<stand::FaultedFrame>,
    before: stand::CountersSnapshot,
    at_stop: stand::CountersSnapshot,
}

#[test]
fn a_camera_that_applies_half_the_requested_iso_is_named_by_the_tool_with_frame_ticket_and_both_numbers() {
    if !tool_available() {
        return;
    }
    let Some((outcome, run)) = run_with_fault(stand::CameraFault::IsoClippedByHalf, "chain-iso-clip") else {
        return;
    };
    assert!(!outcome.faulted.is_empty(), "стенд подложил сбой");
    let ticket = outcome.faulted[0].ticket;
    assert!(
        outcome.faulted.iter().all(|frame| frame.ticket == ticket),
        "сбой лёг на один запрос"
    );
    let anomalies = tool::AnomalyReport::from_run(&tool::anomalies(run.path()));
    eprintln!("аномалии: {}", anomalies.kinds_summary());
    let mismatches = anomalies.of_kind("exposure_applied_mismatch");
    assert_eq!(mismatches.len(), 1, "один сбой — одна находка: {mismatches:?}");
    let named = mismatches[0];
    eprintln!("инструмент: {}", named["text"]);
    let first = outcome.faulted[0];
    // Инструмент назвал первый кадр с расхождением: тот, на котором стенд подложил сбой (ключ — метка сенсора и seq).
    assert_eq!(named["sensor_ns"].as_i64(), Some(first.sensor_ns));
    let seq = named["seq"].as_u64().expect("seq");
    let camera_frame = run
        .file
        .of_kind("camera_frame")
        .into_iter()
        .find(|r| r["seq"].as_u64() == Some(seq))
        .expect("camera_frame названного кадра");
    assert_eq!(
        camera_frame["sensor_ns"].as_i64(),
        Some(first.sensor_ns),
        "названный кадр — тот самый"
    );
    let text = named["text"].as_str().expect("текст");
    assert!(
        text.contains(&format!("запрос #{}", ticket.get())),
        "номер запроса в тексте: {text}"
    );
    assert!(text.contains(&format!("seq={seq}")), "кадр в тексте: {text}");

    // Те же числа в разборе: запрошено и применено — ровно то, что подложил стенд.
    let report = tool::exposure(run.path()).json();
    let mismatches = report["chains"]["mismatches"].as_array().expect("расхождения");
    assert_eq!(mismatches.len(), 1);
    let mismatch = &mismatches[0];
    assert_eq!(mismatch["ticket"].as_u64(), Some(ticket.get()));
    assert_eq!(mismatch["requested_iso"].as_u64(), Some(u64::from(first.requested_iso)));
    assert_eq!(mismatch["applied_iso"].as_u64(), Some(u64::from(first.applied_iso)));
    assert_eq!(
        mismatch["frames_mismatching"].as_u64(),
        u64::try_from(outcome.faulted.len()).ok(),
        "все подложенные кадры"
    );
    assert_eq!(
        mismatch["applied_exposure_ns"], mismatch["requested_exposure_ns"],
        "выдержка не тронута"
    );
    assert!(anomalies.of_kind("exposure_stamp_lost_run").is_empty(), "метки целы");
}

#[test]
fn a_camera_that_loses_the_stamp_is_named_by_the_tool_as_a_lost_run_with_the_frames() {
    if !tool_available() {
        return;
    }
    let Some((outcome, run)) = run_with_fault(stand::CameraFault::StampLost, "chain-stamp-lost") else {
        return;
    };
    assert_eq!(
        outcome.faulted.len(),
        stand::LOST_STAMP_FRAMES,
        "стенд оставил без метки заданное число кадров"
    );
    let anomalies = tool::AnomalyReport::from_run(&tool::anomalies(run.path()));
    eprintln!("аномалии: {}", anomalies.kinds_summary());
    let lost_runs = anomalies.of_kind("exposure_stamp_lost_run");
    assert_eq!(lost_runs.len(), 1, "одна потеря подряд — одна находка: {lost_runs:?}");
    // Кадры, оставленные без метки стендом, по ключу «метка сенсора» → seq журнала.
    let seq_of_sensor_ns = |sensor_ns: i64| -> u64 {
        run.file
            .of_kind("camera_frame")
            .into_iter()
            .find(|record| record["sensor_ns"].as_i64() == Some(sensor_ns))
            .and_then(|record| record["seq"].as_u64())
            .expect("camera_frame кадра")
    };
    let lost_seqs: Vec<u64> = outcome
        .faulted
        .iter()
        .map(|frame| seq_of_sensor_ns(frame.sensor_ns))
        .collect();
    let (first_seq, last_seq) = (lost_seqs[0], lost_seqs[lost_seqs.len() - 1]);
    let text = lost_runs[0]["text"].as_str().expect("текст");
    eprintln!("инструмент: {text}");
    assert_eq!(
        lost_runs[0]["seq"].as_u64(),
        Some(first_seq),
        "инструмент назвал первый кадр серии"
    );
    assert!(
        text.contains(&format!(
            "на {} кадрах подряд (seq {first_seq}..{last_seq}",
            stand::LOST_STAMP_FRAMES
        )),
        "{text}"
    );
    // Журнал: событие основы и запись кадра на каждый потерянный кадр, и ничего лишнего.
    let events: Vec<u64> = run
        .file
        .events("exposure_stamp_lost")
        .iter()
        .map(|e| e["seq"].as_u64().expect("seq"))
        .collect();
    assert_eq!(events, lost_seqs, "события основы называют те же кадры");
    let report = tool::exposure(run.path()).json();
    assert_eq!(
        report["stamps"]["lost_frames"],
        serde_json::json!(lost_seqs),
        "разбор называет те же кадры"
    );
    assert!(
        anomalies.of_kind("exposure_applied_mismatch").is_empty(),
        "числа кадров не тронуты"
    );

    // Сверка: роль бэкенда играет стенд, он сам считает потерянные метки; журнал называет те же кадры событиями основы.
    let reconciliation = reconciliation_of(&run, &outcome.before, &outcome.at_stop);
    assert_every_compared_counter_is_ok(&reconciliation);
    let lost = counter_entry(&reconciliation, "lost_exposure_stamps");
    eprintln!("lost_exposure_stamps: {lost}");
    assert_eq!(lost["report"].as_u64(), Some(stand::LOST_STAMP_FRAMES as u64));
    assert_eq!(lost["verdict"], "ok");
    // Кадры без метки автоматика не меряет: счётчик AE и журнал замеров называют те же кадры.
    let skipped = counter_entry(&reconciliation, "skipped_no_exposure_stamp");
    eprintln!("skipped_no_exposure_stamp: {skipped}");
    assert_eq!(skipped["report"].as_u64(), Some(stand::LOST_STAMP_FRAMES as u64));
}
