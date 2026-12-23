//! Записи слоёв `exposure` / `white` / `focus` и событие потерянной метки экспозиции: настоящий `JournalService`,
//! файл разбирается `serde_json`. Проверяется то, что оказалось в файле для кадра, прошедшего через поток.

use std::cell::RefCell;
use std::rc::Rc;

use camera_contract::capabilities::Rational;
use camera_contract::control::ExposureBias;
use camera_contract::exposure_stamp::{ExposureStamp, FrameExposureStamp};
use camera_contract::flash::FlashShotId;
use camera_contract::frame_passport::{ColorCorrectionGains, FrameCaptureDetails};
use camera_contract::request_ticket::RequestTicket;
use camera_contract::three_a::{
    AeState, AfState, BurstId, LensState, PointRequestId, RequestOrigin, SceneFlicker, ThreeAResultState,
};
use frame_journal::{JournalLayer, LayerSet};
use serde_json::Value;

use super::journal::{FIRST, RecordingJournal, STEP, TempDirectory, events_beyond_skips, lines_of_kind};
use super::support::{Rig, latest_wins_config, result_for, result_with_origin};
use crate::stream::journal::tests_probe;

const EXPOSURE: JournalLayer = JournalLayer::Exposure;
const WHITE: JournalLayer = JournalLayer::White;
const FOCUS: JournalLayer = JournalLayer::Focus;

fn layers(enabled: &[JournalLayer]) -> LayerSet {
    enabled.iter().fold(LayerSet::empty(), |set, layer| set.with(*layer))
}

/// Результат с заданным состоянием автоматики; всё остальное — как у обычного результата кадра.
fn details_with(timestamp: i64, three_a: ThreeAResultState) -> FrameCaptureDetails {
    let mut details = result_for(timestamp);
    details.result.three_a = three_a;
    details
}

/// Состояние автоматики повторяющегося запроса: номер, метка «от цели» с компенсацией +0,5 EV, AE сошёлся, 50 Гц.
fn repeating_state() -> ThreeAResultState {
    let mut state = ThreeAResultState::unreported(RequestOrigin::Repeating)
        .with_request_ticket(RequestTicket::from_raw(42))
        .with_exposure_stamp(ExposureStamp::FromTarget {
            compensation: ExposureBias::from_ev(0.5).expect("конечная компенсация"),
        });
    state.ae_state = Some(AeState::Converged);
    state.scene_flicker = Some(SceneFlicker::Mains50Hz);
    state
}

/// Отдаёт кадр с заданным результатом: результат раньше кадра, пара замыкается на приёме кадра.
fn publish_details(rig: &Rig, timestamp: i64, details: FrameCaptureDetails) {
    rig.producer.offer_capture_result(rig.epoch, details, rig.at(0));
    rig.producer.offer_frame(rig.epoch, rig.frame(timestamp), rig.at(0));
}

/// Журнал с перечисленными слоями и стенд потока, подключённый к нему.
fn rig_with_journal(directory: &TempDirectory, enabled: &[JournalLayer]) -> (RecordingJournal, Rig) {
    let journal = RecordingJournal::start_with_layers(directory, layers(enabled));
    let rig = Rig::new(latest_wins_config());
    rig.stream.attach_journal(journal.sink());
    (journal, rig)
}

/// Единственная запись заданного вида (`k`) в файле.
fn only_record<'a>(lines: &'a [Value], kind: &str) -> &'a Value {
    let records = lines_of_kind(lines, kind);
    assert_eq!(records.len(), 1, "ровно одна запись `{kind}`: {records:?}");
    records[0]
}

fn assert_absent(record: &Value, keys: &[&str]) {
    for key in keys {
        assert!(record.get(*key).is_none(), "ключ `{key}` не пишется: {record}");
    }
}

#[test]
fn a_repeating_result_is_journaled_with_ticket_echoed_stamp_and_hal_readings() {
    let directory = TempDirectory::new();
    let (journal, rig) = rig_with_journal(&directory, &[EXPOSURE]);

    publish_details(&rig, FIRST, details_with(FIRST, repeating_state()));
    let lines = journal.finish();

    let record = only_record(&lines, "exposure_frame");
    assert_eq!(record["seq"], 0);
    assert_eq!(record["sensor_ns"], FIRST);
    assert_eq!(record["origin"], "repeating");
    assert_eq!(record["ticket"], 42);
    assert_eq!(record["stamp"]["state"], "echoed_from_target");
    assert_eq!(record["stamp"]["compensation_ev"], 0.5);
    assert_eq!(record["ae_state"], "converged");
    assert_eq!(record["scene_flicker"], "50hz");
    assert!(
        lines_of_kind(&lines, "event").is_empty(),
        "метка вернулась: событий нет"
    );
}

#[test]
fn exposure_frame_keys_match_the_camera_frame_of_the_same_frame() {
    let directory = TempDirectory::new();
    let (journal, rig) = rig_with_journal(&directory, &[EXPOSURE, WHITE, FOCUS]);

    for index in 0..4_i64 {
        let timestamp = FIRST + index * STEP;
        publish_details(&rig, timestamp, details_with(timestamp, repeating_state()));
    }
    let lines = journal.finish();

    let keys_of = |kind: &str| -> Vec<(Value, Value)> {
        lines_of_kind(&lines, kind)
            .iter()
            .map(|record| (record["seq"].clone(), record["sensor_ns"].clone()))
            .collect()
    };
    let camera_frames = keys_of("camera_frame");
    assert_eq!(camera_frames.len(), 4);
    for kind in ["exposure_frame", "white_hint", "focus_frame"] {
        assert_eq!(
            keys_of(kind),
            camera_frames,
            "ключи `{kind}` совпадают с `camera_frame`"
        );
    }
}

#[test]
fn an_explicit_stamp_is_echoed_as_explicit_and_unreported_readings_stay_absent() {
    let directory = TempDirectory::new();
    let (journal, rig) = rig_with_journal(&directory, &[EXPOSURE]);

    let state = ThreeAResultState::unreported(RequestOrigin::Repeating).with_exposure_stamp(ExposureStamp::Explicit);
    publish_details(&rig, FIRST, details_with(FIRST, state));
    let lines = journal.finish();

    let record = only_record(&lines, "exposure_frame");
    assert_eq!(record["stamp"]["state"], "echoed_explicit");
    assert_absent(record, &["ticket", "ae_state", "scene_flicker"]);
    assert!(
        lines_of_kind(&lines, "event").is_empty(),
        "явная метка — это вернувшаяся метка"
    );
}

#[test]
fn one_shot_origins_are_journaled_without_a_ticket_and_with_their_origin() {
    let directory = TempDirectory::new();
    let (journal, rig) = rig_with_journal(&directory, &[EXPOSURE, FOCUS]);

    let origins = [
        (
            RequestOrigin::FocusTrigger {
                request: PointRequestId(9),
            },
            "focus_trigger",
        ),
        (
            RequestOrigin::Burst {
                burst: BurstId(1),
                index: 2,
            },
            "burst",
        ),
        (RequestOrigin::FlashStill { shot: FlashShotId(3) }, "flash_still"),
    ];
    for (index, (origin, _)) in (0_i64..).zip(origins) {
        let timestamp = FIRST + index * STEP;
        let state = ThreeAResultState::unreported(origin).with_exposure_stamp(ExposureStamp::Explicit);
        publish_details(&rig, timestamp, details_with(timestamp, state));
    }
    let lines = journal.finish();

    let exposure = lines_of_kind(&lines, "exposure_frame");
    assert_eq!(exposure.len(), origins.len());
    for (record, (_, label)) in exposure.iter().zip(origins) {
        assert_eq!(record["origin"], label);
        assert_absent(record, &["ticket"]);
    }
    // Номер тапа триггера живёт в `focus_frame`; у кадров серии и вспышки его нет.
    let focus = lines_of_kind(&lines, "focus_frame");
    assert_eq!(focus[0]["trigger_request"], 9);
    assert_absent(focus[1], &["trigger_request"]);
    assert_absent(focus[2], &["trigger_request"]);
}

#[test]
fn a_lost_stamp_raises_a_base_event_with_the_origin_that_tells_why() {
    let directory = TempDirectory::new();
    // Слои выключены: событие — часть основы и видно при любом наборе слоёв.
    let (journal, rig) = rig_with_journal(&directory, &[]);

    // Запись вытеснена из таблицы: происхождение известно (`repeating`), метка потеряна.
    publish_details(
        &rig,
        FIRST,
        details_with(FIRST, ThreeAResultState::unreported(RequestOrigin::Repeating)),
    );
    // Нет контекста запроса: `unknown`.
    let unknown_at = FIRST + STEP;
    publish_details(&rig, unknown_at, result_with_origin(unknown_at, RequestOrigin::Unknown));
    let lines = journal.finish();

    let events = events_beyond_skips(&lines);
    assert_eq!(
        events.len(),
        2,
        "по событию на каждый кадр с потерянной меткой: {events:?}"
    );
    for event in &events {
        assert_eq!(event["event"], "exposure_stamp_lost");
    }
    assert_eq!(
        (events[0]["seq"].clone(), events[0]["sensor_ns"].clone()),
        (0.into(), FIRST.into())
    );
    assert_eq!(events[0]["origin"], "repeating");
    assert_eq!(
        (events[1]["seq"].clone(), events[1]["sensor_ns"].clone()),
        (1.into(), unknown_at.into())
    );
    assert_eq!(events[1]["origin"], "unknown");
    assert!(
        lines_of_kind(&lines, "exposure_frame").is_empty(),
        "слой выключен: записей слоя нет"
    );
}

#[test]
fn a_lost_stamp_is_also_visible_in_the_exposure_frame_record() {
    let directory = TempDirectory::new();
    let (journal, rig) = rig_with_journal(&directory, &[EXPOSURE]);

    let mut state = ThreeAResultState::unreported(RequestOrigin::Repeating);
    state.exposure_stamp = FrameExposureStamp::Lost;
    publish_details(&rig, FIRST, details_with(FIRST, state));
    let lines = journal.finish();

    let record = only_record(&lines, "exposure_frame");
    assert_eq!(record["stamp"]["state"], "lost");
    assert_absent(record, &["ticket"]);
    assert_eq!(only_record(&lines, "event")["event"], "exposure_stamp_lost");
}

#[test]
fn white_hint_carries_the_hal_estimate_and_drops_a_broken_neutral_point() {
    let directory = TempDirectory::new();
    let (journal, rig) = rig_with_journal(&directory, &[WHITE]);

    let rational = |numerator, denominator| Rational { numerator, denominator };
    let mut with_hint = result_for(FIRST);
    with_hint.color.color_gains = Some(ColorCorrectionGains([2.0, 1.0, 1.0, 1.5]));
    with_hint.color.neutral_color_point = Some([rational(1, 2), rational(1, 1), rational(3, 4)]);
    let broken_at = FIRST + STEP;
    let mut broken = result_for(broken_at);
    broken.color.color_gains = Some(ColorCorrectionGains([1.0; 4]));
    broken.color.neutral_color_point = Some([rational(1, 2), rational(1, 0), rational(3, 4)]);
    let silent_at = FIRST + 2 * STEP;
    publish_details(&rig, FIRST, with_hint);
    publish_details(&rig, broken_at, broken);
    publish_details(&rig, silent_at, result_for(silent_at));
    let lines = journal.finish();

    let hints = lines_of_kind(&lines, "white_hint");
    assert_eq!(hints.len(), 3, "по записи на кадр с результатом");
    assert_eq!(hints[0]["color_gains"], serde_json::json!([2.0, 1.0, 1.0, 1.5]));
    assert_eq!(hints[0]["neutral_point"], serde_json::json!([0.5, 1.0, 0.75]));
    assert_eq!(hints[1]["color_gains"], serde_json::json!([1.0, 1.0, 1.0, 1.0]));
    assert_absent(hints[1], &["neutral_point"]);
    assert_absent(hints[2], &["color_gains", "neutral_point"]);
    assert!(
        lines_of_kind(&lines, "exposure_frame").is_empty(),
        "включён только слой white"
    );
}

#[test]
fn focus_frame_carries_af_lens_distance_and_the_trigger_request() {
    let directory = TempDirectory::new();
    let (journal, rig) = rig_with_journal(&directory, &[FOCUS]);

    let mut state = ThreeAResultState::unreported(RequestOrigin::FocusTrigger {
        request: PointRequestId(17),
    });
    state.af_state = Some(AfState::ActiveScan);
    state.lens_state = Some(LensState::Moving);
    state.focus_distance_diopters = Some(2.5);
    publish_details(&rig, FIRST, details_with(FIRST, state));
    let silent_at = FIRST + STEP;
    publish_details(&rig, silent_at, result_for(silent_at));
    let lines = journal.finish();

    let frames = lines_of_kind(&lines, "focus_frame");
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["af_state"], "active_scan");
    assert_eq!(frames[0]["lens_state"], "moving");
    assert_eq!(frames[0]["focus_distance_diopters"], 2.5);
    assert_eq!(frames[0]["trigger_request"], 17);
    assert_absent(
        frames[1],
        &["af_state", "lens_state", "focus_distance_diopters", "trigger_request"],
    );
}

#[test]
fn a_frame_without_a_result_gets_no_layer_records() {
    let directory = TempDirectory::new();
    let (journal, rig) = rig_with_journal(&directory, &[EXPOSURE, WHITE, FOCUS]);

    // Кадр без результата ждёт пару; следующий приём после таймаута публикует его без метаданных.
    rig.producer.offer_frame(rig.epoch, rig.frame(FIRST), rig.at(0));
    let timeout_ms = u64::from(latest_wins_config().pairing_timeout_ms);
    rig.producer
        .offer_frame(rig.epoch, rig.frame(FIRST + STEP), rig.at(timeout_ms + 1));
    let lines = journal.finish();

    assert_eq!(only_record(&lines, "camera_frame")["meta"], "missing");
    for kind in ["exposure_frame", "white_hint", "focus_frame"] {
        assert!(
            lines_of_kind(&lines, kind).is_empty(),
            "у кадра без результата нет `{kind}`"
        );
    }
    assert!(
        lines_of_kind(&lines, "event").is_empty(),
        "метки нет не потому, что она потеряна"
    );
}

#[test]
fn only_enabled_layers_write_and_a_disabled_layer_never_builds_its_record() {
    let directory = TempDirectory::new();
    let (journal, rig) = rig_with_journal(&directory, &[FOCUS]);
    let built = Rc::new(RefCell::new(0_u32));
    let counted = Rc::clone(&built);
    tests_probe::install(move || *counted.borrow_mut() += 1);

    for index in 0..3_i64 {
        let timestamp = FIRST + index * STEP;
        publish_details(&rig, timestamp, details_with(timestamp, repeating_state()));
    }
    let lines = journal.finish();

    assert_eq!(lines_of_kind(&lines, "focus_frame").len(), 3);
    assert!(lines_of_kind(&lines, "exposure_frame").is_empty());
    assert!(lines_of_kind(&lines, "white_hint").is_empty());
    // Крючок срабатывает в момент сборки записи: три кадра основы, два замещения (кадры никто не забирает) и три
    // записи единственного слоя.
    assert_eq!(*built.borrow(), 3 + 2 + 3, "выключенные слои записей не собирали");
}

#[test]
fn layers_leave_camera_frame_and_stream_counters_untouched() {
    let directory = TempDirectory::new();
    let (journal, with_layers) = rig_with_journal(&directory, &[EXPOSURE, WHITE, FOCUS]);
    let plain = Rig::new(latest_wins_config());

    for rig in [&with_layers, &plain] {
        for index in 0..6_i64 {
            let timestamp = FIRST + index * STEP;
            publish_details(rig, timestamp, details_with(timestamp, repeating_state()));
        }
    }
    let lines = journal.finish();

    assert_eq!(with_layers.stream.counters(), plain.stream.counters());
    assert_eq!(with_layers.stream.camera_losses(), plain.stream.camera_losses());
    let frames = lines_of_kind(&lines, "camera_frame");
    assert_eq!(frames.len(), 6, "основа пишется как без слоёв");
    for frame in frames {
        assert_eq!(frame["meta"], "paired");
        assert_absent(frame, &["ticket", "stamp", "origin"]);
    }
}
