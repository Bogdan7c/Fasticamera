//! Журнал («чёрный ящик») получает от движка запрос экспозиции, принятый камерой, и вердикты о предложениях.
//! Стенд — настоящий `JournalService` во временном каталоге и подставной бэкенд камеры: проверяется то, что
//! реально легло в файл, и что оно сходится с тем, что получил бэкенд и вернул в результатах кадров (FR40, E21, E24).

use std::sync::PoisonError;

use camera_contract::auto_exposure::ProposalConvergence;
use camera_contract::capture_result::CaptureResultMeta;
use camera_contract::control::{Control, ExposureTime, Iso, ManualControl};
use camera_contract::request_ticket::RequestTicket;
use camera_contract::three_a::{FlickerProtectionSetting, MainsFrequency};
use frame_journal::JournalLayer;
use serde_json::Value;

use super::three_a_own::{OwnRig, timestamp};
use super::*;
use crate::backend::{BackendFailure, RequestFailure};
use crate::journal_test_support::{JournalProbe, started_path};

/// Записи одного вида из файла журнала (слои 3A пишут вид в поле `k`).
pub(super) fn of_kind(lines: &[Value], kind: &str) -> Vec<Value> {
    lines.iter().filter(|line| line["k"] == kind).cloned().collect()
}

/// Номера запросов из записей `ae_request`, в порядке записи.
fn written_tickets(lines: &[Value]) -> Vec<u64> {
    of_kind(lines, "ae_request")
        .iter()
        .map(|line| line["ticket"].as_u64().expect("у ae_request есть номер"))
        .collect()
}

/// `count` результатов повторяющегося запроса от фейка, отданных движку. Возвращает то, что фейк вернул эхом:
/// номер запроса каждого результата (как настоящий бэкенд Android).
pub(super) fn feed_fake_frames(rig: &mut Rig, count: u32) -> Vec<Option<RequestTicket>> {
    rig.fake.complete_frames(count, Duration::from_millis(16));
    let delivered: Vec<BackendEvent> =
        std::mem::take(&mut *rig.collector.events.lock().unwrap_or_else(PoisonError::into_inner));
    let mut echoed = Vec::new();
    for event in delivered {
        if let BackendEvent::CaptureCompleted { result, .. } = &event {
            echoed.push(ticket_of(result));
        }
        rig.engine.handle_backend_event(event, rig.now);
    }
    rig.pump();
    echoed
}

fn ticket_of(result: &CaptureResultMeta) -> Option<RequestTicket> {
    result.three_a.request_ticket
}

/// Стенд с вендорским AE и журналом, где включён слой `exposure`, а запись уже идёт.
fn vendor_rig_recording(probe: &JournalProbe) -> (Rig, std::path::PathBuf) {
    let path = started_path(probe.start_recording());
    let mut rig = Rig::with_config_and_journal(CameraEngineConfig::default(), probe.sink());
    rig.start_streaming_on_wide();
    (rig, path)
}

fn exposure_probe() -> JournalProbe {
    JournalProbe::with_layers(&[JournalLayer::Exposure])
}

#[test]
fn the_request_the_backend_accepted_is_written_and_its_ticket_comes_back_in_the_frames() {
    let probe = exposure_probe();
    let (mut rig, path) = vendor_rig_recording(&probe);
    let first_ticket = rig.fake.repeating_ticket().expect("запрос принят");

    // Тот же план, но защита от мерцания меняет запрос (ANTIBANDING): уходит второй запрос и получает новый номер.
    let protect = FlickerProtectionSetting::Protect(MainsFrequency::Hz60);
    assert_eq!(
        rig.send(CameraCommand::SetFlickerProtection { setting: protect }),
        CommandOutcome::Accepted
    );
    let second_ticket = rig.fake.repeating_ticket().expect("второй запрос принят");
    assert_ne!(first_ticket, second_ticket);
    let echoed = feed_fake_frames(&mut rig, 2);
    let lines = probe.finish(&path);

    assert_eq!(
        written_tickets(&lines),
        vec![first_ticket.get(), second_ticket.get()],
        "в файле ровно принятые бэкендом запросы, по порядку"
    );
    assert_eq!(
        echoed,
        vec![Some(second_ticket); 2],
        "кадры вернули номер второго запроса — тот же, что в записи"
    );
    let records = of_kind(&lines, "ae_request");
    assert_eq!(records[0]["cause"], "submitted");
    assert_eq!(records[0]["line"], "primary", "запрос основной сессии");
    assert_eq!(records[0]["plan"], "vendor_auto");
    assert_eq!(records[0]["lock"], "unlocked");
    assert_eq!(records[0]["intent"], "preview");
    assert_eq!(records[0]["flicker"], "50hz", "защита по умолчанию — 50 Гц");
    assert_eq!(records[0]["stamp"]["kind"], "explicit");
    assert_eq!(records[0]["split"]["reach"]["kind"], "unbounded");
    assert!(
        records[0]["split"].get("anchor").is_none(),
        "у вендорского AE делёжа нет: {}",
        records[0]
    );
    assert!(
        records[0].get("last_result").is_none(),
        "до первого результата якоря нет: {}",
        records[0]
    );
    assert_eq!(
        records[1]["flicker"], "60hz",
        "вторая запись несёт защиту, из-за которой запрос ушёл"
    );
    assert!(
        records[0]["frame_duration_ns"].as_i64().is_some_and(|nanos| nanos > 0),
        "длительность кадра потока записана: {}",
        records[0]
    );
    assert_eq!(
        records[1]["last_result"]["frame_number"].as_i64(),
        None,
        "результатов ещё не было и у второго запроса"
    );
}

#[test]
fn the_second_request_carries_the_last_result_the_engine_had_seen_as_its_anchor() {
    let probe = exposure_probe();
    let (mut rig, path) = vendor_rig_recording(&probe);
    feed_fake_frames(&mut rig, 3);
    let seen = rig.engine.status().three_a.last_result.expect("кадры дошли до движка");

    let protect = FlickerProtectionSetting::Protect(MainsFrequency::Hz60);
    assert_eq!(
        rig.send(CameraCommand::SetFlickerProtection { setting: protect }),
        CommandOutcome::Accepted
    );
    let lines = probe.finish(&path);

    let records = of_kind(&lines, "ae_request");
    let anchor = &records[1]["last_result"];
    assert_eq!(anchor["frame_number"].as_i64(), Some(seen.frame_number.0));
    assert_eq!(
        anchor["sensor_ns"].as_i64(),
        seen.sensor_timestamp
            .map(camera_contract::capture_result::SensorTimestamp::as_nanos),
        "якорь — последний результат, который видел движок в момент отправки"
    );
}

#[test]
fn a_request_the_backend_refused_is_not_written_and_the_standing_one_stays() {
    let probe = exposure_probe();
    let (mut rig, path) = vendor_rig_recording(&probe);
    let standing = rig.fake.repeating_ticket().expect("запрос принят");

    rig.fake
        .push_request_result(Err(RequestFailure::Backend(BackendFailure {
            operation: "set_repeating_request",
            code: -1,
            detail: "тест: отказ".to_owned(),
        })));
    let protect = FlickerProtectionSetting::Protect(MainsFrequency::Hz60);
    rig.send(CameraCommand::SetFlickerProtection { setting: protect });
    let attempts = call_names(&rig.fake.take_calls())
        .iter()
        .filter(|name| **name == "set_repeating_request")
        .count();
    assert!(attempts >= 1, "движок пытался отправить запрос, а бэкенд отказал");
    let lines = probe.finish(&path);

    let refused = standing.next();
    assert!(
        !written_tickets(&lines).contains(&refused.get()),
        "номер отказанного запроса в журнал не попадает (E24): {:?}",
        written_tickets(&lines)
    );
    assert_eq!(
        written_tickets(&lines).first(),
        Some(&standing.get()),
        "запись принятого запроса на месте"
    );
}

#[test]
fn the_own_ae_request_names_the_proposal_it_was_built_from() {
    let probe = exposure_probe();
    let path = started_path(probe.start_recording());
    let mut own = OwnRig::with_journal(probe.sink());
    let first = own.feed_repeating(None);
    own.propose(first, 0.4, ProposalConvergence::Searching);
    let (_, plan_ticket) = (
        own.rig.fake.repeating_request().expect("запрос идёт"),
        own.rig.fake.repeating_ticket(),
    );
    let lines = probe.finish(&path);

    let records = of_kind(&lines, "ae_request");
    let last = records.last().expect("запросы записаны");
    assert_eq!(
        Some(last["ticket"].as_u64().expect("номер")),
        plan_ticket.map(RequestTicket::get)
    );
    assert_eq!(last["plan"], "sensor");
    let (exposure_time, iso) = own.sensor();
    assert_eq!(
        last["exposure_ns"].as_i64(),
        i64::try_from(exposure_time.as_nanos()).ok()
    );
    assert_eq!(last["iso"].as_u64(), Some(u64::from(iso)));
    assert_eq!(last["source"]["kind"], "auto");
    assert_eq!(
        last["source"]["measured_sensor_ns"].as_i64(),
        Some(timestamp(first)),
        "в запросе назван кадр замера, по которому принята цель"
    );
    let target = last["source"]["target_log2_s_iso"].as_f64().expect("цель названа");
    assert!(
        (target - 0.4_f64.log2()).abs() < 1e-9,
        "цель в шкале log2(с·ISO): {target}"
    );
    assert_eq!(last["split"]["anchor"], "free");
    assert_eq!(last["stamp"]["kind"], "from_target");
    assert_eq!(last["split"]["reach"]["kind"], "between");
}

#[test]
fn a_manual_exposure_request_is_written_as_manual_with_both_values_pinned() {
    let probe = exposure_probe();
    let path = started_path(probe.start_recording());
    let mut own = OwnRig::with_journal(probe.sink());
    own.feed_repeating(None);
    let manual = ManualControl {
        iso: Control::Manual(Iso::new(200).expect("ISO")),
        shutter: Control::Manual(ExposureTime::new(Duration::from_millis(4)).expect("выдержка")),
        ..ManualControl::AUTOMATIC
    };
    assert_eq!(
        own.rig.send(CameraCommand::ApplyControls { controls: manual }),
        CommandOutcome::Accepted
    );
    let lines = probe.finish(&path);

    let records = of_kind(&lines, "ae_request");
    let last = records.last().expect("запрос записан");
    assert_eq!(last["plan"], "sensor");
    assert_eq!(last["iso"].as_u64(), Some(200));
    assert_eq!(last["exposure_ns"].as_i64(), Some(4_000_000));
    assert_eq!(last["source"]["kind"], "manual");
    assert_eq!(last["split"]["anchor"], "both");
    assert_eq!(last["stamp"]["kind"], "explicit");
}

/// Исходы вердиктов о предложениях в порядке записи.
fn verdicts(lines: &[Value]) -> Vec<String> {
    of_kind(lines, "ae_proposal_review")
        .iter()
        .map(|line| line["verdict"].as_str().expect("у вердикта есть исход").to_owned())
        .collect()
}

#[test]
fn proposal_verdicts_follow_the_gate_and_match_the_old_counters() {
    let probe = exposure_probe();
    let path = started_path(probe.start_recording());
    let mut own = OwnRig::with_journal(probe.sink());

    // До первого результата метки потока нет: предложение придерживается, и это записывается ОДИН раз.
    own.propose(5, 0.4, ProposalConvergence::Searching);
    own.rig.engine.refresh_three_a(own.rig.now);
    own.rig.engine.refresh_three_a(own.rig.now);
    // Результат потока создаёт метку: придержанное предложение (кадр 5) новее метки и принимается с перестройкой.
    let stream_start = own.feed_repeating(None);
    assert_eq!(stream_start, 1);
    // Предложение по кадру до метки потока — прошлый поток: отброшено как устаревшее.
    own.propose(0, 0.4, ProposalConvergence::Searching);
    // Предложение, измеренное на чужой камере, отсеивается по камере.
    own.propose_measured_on(6, 0.4, ProposalConvergence::Searching, "3");
    // Маленький сдвиг цели: принято, но запрос не перестроен.
    own.propose(7, 0.4001, ProposalConvergence::Searching);
    // Пауза слежения: новое предложение игнорируется.
    assert_eq!(
        own.rig.send(CameraCommand::SetExposurePause {
            pause: camera_contract::auto_exposure::ExposureTrackingPause::Paused
        }),
        CommandOutcome::Accepted
    );
    own.propose(8, 2.0, ProposalConvergence::Searching);
    let lines = probe.finish(&path);

    assert_eq!(
        verdicts(&lines),
        vec![
            "waiting_for_stream_start",
            "accepted_replanned",
            "rejected_stale",
            "rejected_foreign_camera",
            "accepted_below_threshold",
            "ignored_paused",
        ]
    );
    let reviews = of_kind(&lines, "ae_proposal_review");
    assert_eq!(reviews[1]["measured_sensor_ns"].as_i64(), Some(timestamp(5)));
    assert!(
        reviews[1]["shift_ev"].as_f64().is_some(),
        "у принятого предложения назван сдвиг цели: {}",
        reviews[1]
    );
    // Те же исходы считают прежние счётчики (E21).
    let counters = own.rig.engine.status().three_a.counters;
    assert_eq!(counters.ae_foreign_camera_proposals_rejected, 1);
    assert_eq!(own.stale_count(), 1);
}
