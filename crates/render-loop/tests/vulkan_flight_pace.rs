//! «Время железа» (sim-11) на настоящем `VulkanDisplayBackend` (RADV, headless): журнал называет, на каком кадре ответы
//! видеокарты дошли до решений, что с ними стало и какие кадры пропущены намеренно.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod ae_rig;
mod awb_support;
mod flight_journal_rig;
mod recording_stand_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;
mod white_engine;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ae_rig::{DARK_START_PRODUCT, RigSetup, RigStream, SCENE_SCALE, SceneLayout, TILE_COUNT, rig_journaled};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::flash::FlashShotId;
use camera_contract::frame_passport::FrameCaptureDetails;
use camera_contract::three_a::{BurstId, RequestOrigin, ThreeAResultState};
use flight_journal_rig::{JournalFile, JournalProbe};
use recording_stand_rig::{RecordingStand, step_keys, unsigned};
use render_loop::config::AutoExposureConfig;
use serde_json::Value;
use viewfinder_rig::{capture_hints, flush_encoder_presents, frame_timestamp, offer_frame_only};

/// Ключ `(seq, sensor_ns)` вложенного объекта записи (`source`, `taken_on`).
fn key_in(record: &Value, field: &str) -> (u64, i64) {
    let key = &record[field];
    (unsigned(key, "seq"), JournalFile::int(key, "sensor_ns"))
}

/// Ключи шагов видео файла.
fn steps_of(file: &JournalFile) -> BTreeSet<(u64, i64)> {
    step_keys(file, "video_step")
        .into_iter()
        .map(|(seq, sensor_ns, _slot)| (seq, sensor_ns))
        .collect()
}

#[test]
fn with_the_gpu_idle_between_frames_every_answer_is_taken_exactly_one_frame_later() {
    const FRAMES: usize = 20;
    let probe = JournalProbe::recording("pace-steps");
    let Some(mut stand) = RecordingStand::start(probe.sink(), FRAMES) else {
        return;
    };
    for index in 0..FRAMES {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
        // Шаг закончен на GPU и собран до прихода следующего кадра — как в пошаговом прогоне.
        flush_encoder_presents(&mut stand.bench.backend, frame_timestamp(index));
    }
    let _run = stand.finish();
    let file = probe.finish();
    assert_eq!(file.records_lost, 0);

    let steps = steps_of(&file);
    assert_eq!(steps.len(), FRAMES, "шаг на каждый кадр");
    let taken: Vec<((u64, i64), (u64, i64))> = file
        .of_kind("answers_taken")
        .iter()
        .map(|record| (key_in(record, "source"), key_in(record, "taken_on")))
        .collect();
    // Ответы каждого кадра, кроме последнего (после него кадров нет), получил ровно следующий кадр.
    let ordered: Vec<(u64, i64)> = steps.iter().copied().collect();
    let expected: Vec<((u64, i64), (u64, i64))> = ordered.windows(2).map(|pair| (pair[0], pair[1])).collect();
    assert_eq!(taken, expected);

    // Судьба ответов названа по разу на каждый отправленный шаг, и время GPU каждого дошло.
    let fates = file.of_kind("answer_fate");
    let answered: BTreeSet<(u64, i64)> = fates.iter().map(|record| key_in(record, "source")).collect();
    assert_eq!((fates.len(), &answered), (FRAMES, &steps));
    for fate in &fates {
        assert_eq!(fate["gpu_time"], "accepted", "{fate}");
        // AE на стенде не подключён: замер статистику не берёт ни на одном кадре.
        assert!(
            fate["metering"] == "absent" || fate["metering"] == "not_requested",
            "{fate}"
        );
        assert_eq!(fate["alignment"], "absent", "шумодав стенда выключен: {fate}");
    }
}

#[test]
fn the_photo_viewfinder_names_taken_answers_and_the_fate_of_its_statistics() {
    const FRAMES: usize = 30;
    let probe = JournalProbe::recording("pace-photo");
    let Some((mut rig, journal)) = rig_journaled(
        RigSetup {
            auto_exposure: Some(AutoExposureConfig::default()),
            white_balance: None,
            scene: "checker_bb2800",
            start_product: DARK_START_PRODUCT,
            scene_scale: SCENE_SCALE,
            allow_clipping: false,
            layout: SceneLayout::PerTile(vec![0.5; TILE_COUNT]),
            stream: RigStream::Reference,
        },
        probe.sink(),
    ) else {
        return;
    };
    rig.run(FRAMES);
    rig.finish(&journal);
    let file = probe.finish();

    // Получатель всегда позже источника, и каждый источник назван не больше одного раза.
    let taken = file.of_kind("answers_taken");
    let sources: BTreeSet<(u64, i64)> = taken.iter().map(|record| key_in(record, "source")).collect();
    assert_eq!(sources.len(), taken.len(), "ответ получен один раз: {taken:?}");
    assert!(taken.len() > FRAMES / 2, "ответы кадров дошли: {}", taken.len());
    for record in &taken {
        assert!(key_in(record, "taken_on").0 > key_in(record, "source").0, "{record}");
    }
    let fates = file.of_kind("answer_fate");
    assert!(
        fates
            .iter()
            .any(|fate| fate["metering"] == "submitted" && fate["shadows"] == "accepted"),
        "статистика кадра принята замером AE и оценкой теней: {fates:?}"
    );
}

/// Кадр с заданным происхождением запроса: кадр серии или разовый кадр со вспышкой.
fn deliver_with_origin(stand: &RecordingStand, index: usize, origin: RequestOrigin) {
    let sensor_ts = frame_timestamp(index);
    let now = Instant::now();
    offer_frame_only(
        &stand.bench.stream,
        stand.bench.epoch,
        sensor_ts,
        &Arc::clone(&stand.bench.returned),
        now,
    );
    stand.bench.stream.producer().offer_capture_result(
        stand.bench.epoch,
        FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(i64::try_from(index).expect("индекс") + 1),
                sensor_timestamp: Some(SensorTimestamp::from_nanos(sensor_ts)),
                exposure_time: Some(Duration::from_millis(10)),
                sensitivity_iso: Some(100),
                reported_frame_duration: None,
                rolling_shutter_skew: None,
                three_a: ThreeAResultState::unreported(origin),
            },
            color: capture_hints(),
        },
        now,
    );
}

#[test]
fn burst_and_flash_frames_of_the_video_path_are_named_skipped() {
    const FRAMES: usize = 6;
    let probe = JournalProbe::recording("pace-skips");
    let Some(mut stand) = RecordingStand::start(probe.sink(), FRAMES) else {
        return;
    };
    for index in 0..FRAMES {
        match index {
            2 => deliver_with_origin(
                &stand,
                index,
                RequestOrigin::Burst {
                    burst: BurstId(1),
                    index: 0,
                },
            ),
            3 => deliver_with_origin(&stand, index, RequestOrigin::FlashStill { shot: FlashShotId(1) }),
            _ => stand.camera_delivers(index),
        }
        stand.wake_and_catch_up();
    }
    let _run = stand.finish();
    let file = probe.finish();

    let skipped: Vec<(i64, String)> = file
        .events("frame_skipped")
        .iter()
        .map(|record| {
            (
                JournalFile::int(record, "sensor_ns"),
                record["reason"].as_str().expect("причина").to_owned(),
            )
        })
        .collect();
    assert_eq!(
        skipped,
        [
            (frame_timestamp(2), "bracket".to_owned()),
            (frame_timestamp(3), "flash_still".to_owned())
        ]
    );
    let stepped: BTreeSet<i64> = steps_of(&file).into_iter().map(|key| key.1).collect();
    assert_eq!(stepped.len(), FRAMES - 2);
    assert!(
        !stepped.contains(&frame_timestamp(2)) && !stepped.contains(&frame_timestamp(3)),
        "пропущенный кадр шага не получил: {stepped:?}"
    );
}
