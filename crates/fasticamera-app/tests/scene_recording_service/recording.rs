//! Нормальная сцена: что оказывается на накопителе и что видят экран и платформа.

use camera_android::FullResultCopyMode;
use camera_contract::frame_passport::FrameSequence;
use camera_screen::{RawSceneEndReason, RawScenePhase};
use fasticamera::scene_recording::{RawSceneSection, RecorderClosing, SummaryOutcome};
use raw_series::FrameIndex;
use raw_series::scene::{
    AudioGapCause, AudioLine, ConfigPart, JournalAtClosing, KeptReason, SceneCompletion, SceneEnding, SceneMemory,
    SceneReader, SceneStream, SceneWarmUp, WarmUpEnd, verify_scene,
};
use video_contract::RecordingState;

use super::common::{TestDir, event_names, events_named};
use super::scene_fakes::SETTINGS_JSON;
use super::scene_parts::{Harness, JournalMode};

fn open(directory: &std::path::Path) -> SceneReader {
    SceneReader::open(directory).expect("сцена читается")
}

#[test]
fn scene_is_recorded_from_the_boundary_bit_for_bit_with_journal_memory_reset_and_white() {
    let mut harness = Harness::new("happy");
    harness.start_ok();
    assert!(harness.service.is_active());
    assert_eq!(harness.service.state(), RecordingState::Recording);
    assert_eq!(
        harness.copy.history(),
        [FullResultCopyMode::On],
        "копия полного ответа камеры включена на время сцены"
    );
    let (request, boundary) = harness.render.last_boundary();
    // Сразу после старта экран видит разгон: «ещё не готово».
    let facts = harness.service.facts().expect("факты идущей сцены");
    assert!(matches!(facts.phase, RawScenePhase::WarmingUp { .. }), "{facts:?}");

    harness.record_until_useful();
    harness.render.fire_memory_reset(&harness.camera, boundary);
    let _ = harness.service.poll();
    let end = harness.stop_by_user();

    assert_eq!(end.reason, RawSceneEndReason::Stopped);
    assert!(
        end.closure.summary.is_ok(),
        "итог сцены записан: {:?}",
        end.closure.summary
    );
    assert!(!harness.service.is_active());
    assert_eq!(harness.service.state(), RecordingState::Idle);
    assert_eq!(
        harness.copy.history(),
        [FullResultCopyMode::On, FullResultCopyMode::Off],
        "после сцены копия ответа выключена"
    );
    assert!(
        harness.streams.has_consumer(),
        "после сцены к потоку подключён свежий потребитель"
    );
    assert_eq!(
        harness
            .streams
            .fresh_consumers_attached
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        *harness.render.finished.lock().unwrap(),
        vec![request],
        "рендер уведомлён о конце сцены"
    );

    let directories = harness.scene_directories();
    assert_eq!(directories.len(), 1, "одна сцена — один каталог: {directories:?}");
    let directory = &directories[0];
    let mut reader = open(directory);
    assert_eq!(
        reader.completion(),
        &SceneCompletion::Ended {
            ending: SceneEnding::Stopped
        }
    );

    // Кадры: те самые байты, что отдала камера, начиная с границы.
    let frame_count = reader.frame_count(SceneStream::Main).expect("число кадров");
    assert!(frame_count >= 2, "записано кадров: {frame_count}");
    for index in 0..frame_count {
        let sequence = reader
            .frame(SceneStream::Main, FrameIndex(index))
            .expect("кадр читается")
            .passport
            .sequence;
        assert!(sequence.0 >= boundary, "кадр {} раньше границы {boundary}", sequence.0);
        let recorded = super::common::recorded_bytes(&mut reader, SceneStream::Main, index);
        assert_eq!(
            recorded,
            harness.camera.bytes_of(sequence.0),
            "байты кадра {} в сцене отличаются",
            sequence.0
        );
    }

    // Разгон кончился на кадре сцены (а не «не достигнут»).
    assert!(
        matches!(reader.warm_up(), SceneWarmUp::Recorded(record) if matches!(record.ends, WarmUpEnd::Reached { .. })),
        "{:?}",
        reader.warm_up()
    );

    // Опись памяти: все владельцы сброшены на кадре события рендера, белое сохранено как вход.
    let SceneMemory::Recorded { reset, kept } = reader.memory().clone() else {
        panic!("опись памяти не записана: {:?}", reader.memory());
    };
    assert_eq!(reset.len(), 6, "шесть владельцев памяти рендера: {reset:?}");
    assert!(reset.iter().all(|entry| entry.frame.stream == SceneStream::Main
        && entry.frame.sequence == FrameSequence(boundary)
        && entry.frame.sensor_timestamp == harness.camera.timestamp_of(boundary)));
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].owner.as_str(), "white");
    assert_eq!(kept[0].reason, KeptReason::Input);

    // Конфигурация и белое лежат в сцене.
    let settings = reader
        .config(&ConfigPart::AppSettings)
        .expect("читается")
        .expect("настройки в сцене");
    assert_eq!(String::from_utf8(settings).expect("UTF-8"), SETTINGS_JSON);
    let white = reader
        .config(&ConfigPart::White)
        .expect("читается")
        .expect("белое в сцене");
    let white: serde_json::Value = serde_json::from_slice(&white).expect("белое — JSON");
    assert!(white.get("held").is_some(), "белое названо: {white}");

    // Журнал включил тумблер сцены и он лежит в каталоге сцены; рекордер записал события сцены.
    let journal_path = reader
        .journal_path()
        .expect("читается")
        .expect("журнал привязан к сцене");
    assert_eq!(journal_path.parent(), Some(directory.as_path()));
    assert_eq!(
        reader
            .facts()
            .journal
            .as_ref()
            .map(|link| matches!(link, raw_series::scene::JournalLink::Linked { .. })),
        Some(true)
    );
    let lines = super::common::journal::read_lines(&journal_path);
    let names = event_names(&lines);
    assert!(names.contains(&"scene_started".to_owned()), "{names:?}");
    assert_eq!(events_named(&lines, "scene_ended").len(), 1, "{names:?}");

    // Микрофон не дали: в сцене пометка «захват не удался», а не тишина без пояснения.
    let audio = reader.audio().expect("дорожка звука заведена");
    let gaps = audio
        .lines()
        .filter_map(Result::ok)
        .filter(|line| matches!(line, AudioLine::Gap(gap) if matches!(gap.cause, AudioGapCause::CaptureFailed { .. })))
        .count();
    assert_eq!(gaps, 1);

    let report = verify_scene(directory).expect("сцена проверяется");
    assert!(report.is_usable(), "проверка формата нашла: {:?}", report.problems);
    harness.stop_camera();
}

#[test]
fn microphone_is_released_when_the_scene_is_closed() {
    let mut harness = Harness::new("mic");
    harness.audio.available.store(true, std::sync::atomic::Ordering::SeqCst);
    harness.start_ok();
    assert_eq!(harness.audio.started.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        !harness.audio.released.load(std::sync::atomic::Ordering::SeqCst),
        "микрофон идёт, пока сцена идёт"
    );
    harness.record_until_useful();
    let end = harness.stop_by_user();
    assert_eq!(end.reason, RawSceneEndReason::Stopped);
    assert!(
        harness.audio.released.load(std::sync::atomic::Ordering::SeqCst),
        "после сцены микрофон отпущен"
    );
    harness.stop_camera();
}

#[test]
fn second_scene_with_the_same_clock_second_gets_a_suffix_and_both_are_whole() {
    let mut harness = Harness::new("suffix");
    for _ in 0..2 {
        harness.start_ok();
        harness.record_until_useful();
        harness.stop_by_user();
    }
    let directories = harness.scene_directories();
    assert_eq!(directories.len(), 2, "{directories:?}");
    let names: Vec<String> = directories
        .iter()
        .map(|path| path.file_name().expect("имя").to_string_lossy().into_owned())
        .collect();
    assert!(
        names[1].starts_with(&names[0]) || names[0].starts_with(&names[1]),
        "{names:?}"
    );
    assert!(names.iter().any(|name| name.ends_with("-2")), "{names:?}");
    for directory in &directories {
        assert!(verify_scene(directory).expect("проверяется").is_usable());
    }
    harness.stop_camera();
}

#[test]
fn background_stop_reports_app_paused_and_records_the_reason_in_the_scene() {
    let mut harness = Harness::new("background");
    harness.start_ok();
    harness.record_until_useful();
    let end = harness
        .service
        .stop(raw_series_recorder::StopReason::AppBackgrounded)
        .expect("сцена шла");
    assert_eq!(end.reason, RawSceneEndReason::AppPaused);
    let reader = open(&harness.scene_directories()[0]);
    assert_eq!(
        reader.completion(),
        &SceneCompletion::Ended {
            ending: SceneEnding::AppBackgrounded
        }
    );
    harness.stop_camera();
}

#[test]
fn scene_without_journal_still_records_and_says_why_the_journal_is_missing() {
    let mut harness = Harness::with("nojournal", JournalMode::Off, |_| {});
    harness.start_ok();
    harness.record_until_useful();
    let end = harness.stop_by_user();
    assert!(end.closure.summary.is_ok());
    let reader = open(&harness.scene_directories()[0]);
    assert!(
        matches!(
            reader.facts().journal,
            Some(raw_series::scene::JournalLink::Missing { .. })
        ),
        "{:?}",
        reader.facts().journal
    );
    assert!(reader.frame_count(SceneStream::Main).expect("кадры") >= 1);
    harness.stop_camera();
}

#[test]
fn closing_a_scene_leaves_a_report_keyed_by_the_scene_with_the_recorder_cost_and_the_written_counts() {
    let mut harness = Harness::new("closing-report");
    harness.start_ok();
    harness.record_until_useful();
    let end = harness.stop_by_user();

    let directories = harness.scene_directories();
    let scene_name = directories[0]
        .file_name()
        .and_then(|name| name.to_str())
        .expect("имя")
        .to_owned();
    let report = harness
        .closings
        .report_for(&scene_name)
        .expect("итог лежит в ящике под именем сцены");
    assert_eq!(
        report, end.closure.report,
        "в ящик ушёл тот же итог, что вернула служба"
    );
    assert_eq!(report.end_reason, RawSceneEndReason::Stopped);
    assert_eq!(report.ending, Some(SceneEnding::Stopped));
    let RecorderClosing::Stopped { snapshot, run } = &report.recorder else {
        panic!("рекордер остановлен штатно: {:?}", report.recorder);
    };
    let SummaryOutcome::Written(counters) = report.summary else {
        panic!("итог записан: {:?}", report.summary);
    };
    assert!(counters.written > 0);
    assert_eq!(
        snapshot.main.frames_written, counters.written,
        "снимок рекордера и итог сцены считают одно"
    );
    assert_eq!(
        run.costs.writer.frame_call.map(|summary| summary.count as u64),
        Some(counters.written),
        "цена записи кадра измерена на каждый записанный кадр"
    );
    assert!(run.costs.main.write_blob.is_some(), "капля ответа камеры измерена");
    assert!(report.stop_duration > std::time::Duration::ZERO);
    assert!(report.finish_duration > std::time::Duration::ZERO);
    assert_eq!(
        harness.closings.report_for("другая-сцена"),
        None,
        "чужое имя итога не получает"
    );
}

/// Сброс памяти второй камеры приходит отдельным событием и ложится в опись сцены строкой второго потока на её кадре;
/// описи основной камеры он не мешает (шесть владельцев основной остаются на её кадре).
#[test]
fn the_secondary_camera_memory_reset_lands_in_the_manifest_as_a_secondary_stream_row() {
    let mut harness = Harness::new("secondary-reset");
    harness.start_ok();
    let (_, boundary) = harness.render.last_boundary();
    harness.record_until_useful();
    harness.render.fire_memory_reset(&harness.camera, boundary);
    // Кадр второй камеры: номера у потоков свои, метка не раньше метки первого кадра сцены основной.
    let boundary_ns = harness.camera.timestamp_of(boundary).as_nanos();
    let secondary_frame = render_loop::viewfinder::SceneFrameStamp {
        sequence: 3,
        sensor_timestamp_ns: boundary_ns + 26_000_000,
    };
    harness.render.fire_secondary_memory_reset(secondary_frame, boundary_ns);
    let _ = harness.service.poll();
    let end = harness.stop_by_user();
    assert!(end.closure.summary.is_ok(), "{:?}", end.closure.summary);

    let directories = harness.scene_directories();
    let reader = open(&directories[0]);
    let SceneMemory::Recorded { reset, .. } = reader.memory().clone() else {
        panic!("опись памяти не записана: {:?}", reader.memory());
    };
    let (secondary, main): (Vec<_>, Vec<_>) = reset
        .iter()
        .partition(|entry| entry.frame.stream == SceneStream::Secondary);
    assert_eq!(main.len(), 6, "основная камера — как прежде: {main:?}");
    assert_eq!(secondary.len(), 1, "вторая камера — одна строка: {secondary:?}");
    assert_eq!(secondary[0].owner.as_str(), "secondary_white_stabilizer");
    assert_eq!(secondary[0].frame.sequence, FrameSequence(3));
    assert_eq!(
        secondary[0].frame.sensor_timestamp.as_nanos(),
        secondary_frame.sensor_timestamp_ns,
        "метка кадра второй камеры, а не основной"
    );
}
