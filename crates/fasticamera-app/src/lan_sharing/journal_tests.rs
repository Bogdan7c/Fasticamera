//! Состояние раздачи в настоящем файле журнала: настоящая служба журнала, настоящий владелец раздачи и настоящий
//! сервер на петле. Проверяем то, что лежит в файле: какие строки `lan_share`, с какими числами и в каком порядке.

use std::io::Read;
use std::path::{Path, PathBuf};

use camera_screen::SceneSharingSwitch;
use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalService,
    JournalSink, LayerSet, RecordingJournalEnd, RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo,
};
use serde_json::Value;

use super::*;
use crate::lan_sharing::test_support::{SharingRig, open_request, wait_until};
use crate::scene_directory_fixtures::{ScratchRoot, add_closed_scene};

fn journal_service(directory: &Path) -> JournalService {
    let config = JournalConfig {
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        ..JournalConfig::default()
    };
    let service = JournalService::new(config, JournalDirectory::new(directory)).expect("конфиг верен");
    service.set_desired(JournalDesired::enabled(LayerSet::empty()));
    service
}

fn video_recording_start() -> RecordingJournalStart {
    RecordingJournalStart {
        app: AppInfo {
            version: "test".to_owned(),
            build_type: "debug".to_owned(),
        },
        device: DeviceInfo { model: "pc".to_owned() },
        mode: RecordingMode::Video,
        video: VideoInfo {
            file_name: "VID_1.mp4".to_owned(),
            container: "mp4".to_owned(),
            muxer_backend: "system_mp4".to_owned(),
            width: 1920,
            height: 1080,
            fps: 60.0,
            codec: "hevc".to_owned(),
            dynamic_range: "sdr".to_owned(),
            stabilization: "off".to_owned(),
        },
        settings: SettingsSnapshot::new(),
        thermal_at_start: None,
        power_at_start: None,
        performance_hint: None,
    }
}

/// Открывает запись журнала и возвращает путь файла.
fn begin(service: &JournalService) -> PathBuf {
    let BeginOutcome::Started { path } = service.begin_recording(video_recording_start()) else {
        panic!("журнал должен открыться");
    };
    path
}

fn finish(service: &JournalService) {
    let EndOutcome::Finished(summary) = service.end_recording(RecordingJournalEnd::now()) else {
        panic!("запись журнала должна закрыться");
    };
    assert_eq!(summary.records_lost, 0, "журнал ничего не потерял");
}

/// Строки `lan_share` файла: (фаза, соединения, байты) по порядку.
fn lan_share_lines(journal_path: &Path) -> Vec<(String, u64, u64)> {
    std::fs::read_to_string(journal_path)
        .expect("файл журнала читается")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("строка — JSON"))
        .filter(|record| record["k"] == "event" && record["event"] == "lan_share")
        .map(|record| {
            (
                record["phase"].as_str().expect("фаза").to_owned(),
                record["connections"].as_u64().expect("соединения"),
                record["bytes_sent"].as_u64().expect("байты"),
            )
        })
        .collect()
}

/// Ждёт сколько-то кадров (опросов) подряд: писатель зовётся раз за кадр.
fn poll_frames(feed: &mut SharingJournalFeed, handle: &SceneSharingHandle, frames: usize) -> usize {
    (0..frames).filter(|_| feed.poll(handle)).count()
}

#[test]
fn the_state_is_written_when_a_recording_starts_on_each_change_and_repeated_in_every_new_file() {
    let journal_root = ScratchRoot::new("journal-feed");
    let service = journal_service(journal_root.path());
    let rig = SharingRig::new("journal-feed");
    add_closed_scene(&rig.root, "scene_one");
    let mut feed = SharingJournalFeed::new(service.sink());

    // Запись началась, раздача выключена: первое же состояние — «выключена», один раз.
    let first_file = begin(&service);
    assert_eq!(
        poll_frames(&mut feed, &rig.handle, 5),
        1,
        "то же состояние на следующих кадрах не пишется"
    );

    // Включили раздачу: «отдаёт» без соединений.
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    wait_until("фаза сменилась на отдачу", || {
        feed.poll(&rig.handle);
        lan_share_lines(&first_file).len() >= 2 || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            false
        }
    });

    // Открыли соединение и держим его: число соединений сменилось на 1.
    let held = open_request(address, "GET", "/v1/scenes", None).expect("запрос");
    let mut reader = held.reader;
    let mut seen = Vec::new();
    wait_until("журнал увидел соединение", || {
        feed.poll(&rig.handle);
        seen = lan_share_lines(&first_file);
        seen.iter().any(|(_, connections, _)| *connections >= 1) || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            false
        }
    });
    let mut sink = Vec::new();
    let _ = reader.read_to_end(&mut sink);
    drop(reader);
    // Журнал дописан до конечного состояния «отдаёт, соединений нет»: дальше повтор в новом файле возможен ТОЛЬКО из-за
    // нового файла, а не из-за смены состояния.
    wait_until(
        "журнал увидел закрытие соединения",
        || {
            feed.poll(&rig.handle);
            lan_share_lines(&first_file)
                .last()
                .is_some_and(|line| line.0 == "serving" && line.1 == 0)
                || {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    false
                }
        },
    );
    finish(&service);

    let lines = lan_share_lines(&first_file);
    assert_eq!(
        lines.first().map(|line| line.0.as_str()),
        Some("off"),
        "запись началась с выключенной раздачи"
    );
    assert!(
        lines.iter().any(|line| line.0 == "serving" && line.1 == 0),
        "включили: отдаёт без соединений: {lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.0 == "serving" && line.1 >= 1),
        "соединение попало в журнал: {lines:?}"
    );
    assert!(
        lines
            .windows(2)
            .all(|pair| (pair[0].0.as_str(), pair[0].1) != (pair[1].0.as_str(), pair[1].1)),
        "две одинаковые строки подряд не пишутся: {lines:?}"
    );

    // Новая запись: состояние повторяется на первом кадре файла, хотя ничего не менялось.
    let second_file = begin(&service);
    assert_eq!(
        poll_frames(&mut feed, &rig.handle, 3),
        1,
        "в новый файл состояние повторено один раз"
    );
    finish(&service);
    let repeated = lan_share_lines(&second_file);
    assert_eq!(repeated.len(), 1);
    assert_eq!(repeated[0].0, "serving", "повтор несёт текущую фазу, а не прошлую");
}

#[test]
fn growing_bytes_alone_do_not_write_and_a_disabled_journal_writes_nothing() {
    let journal_root = ScratchRoot::new("journal-bytes");
    let service = journal_service(journal_root.path());
    let rig = SharingRig::new("journal-bytes");
    add_closed_scene(&rig.root, "scene_one");
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    let mut feed = SharingJournalFeed::new(service.sink());
    let mut disabled = SharingJournalFeed::new(JournalSink::disabled());
    let path = begin(&service);
    assert_eq!(poll_frames(&mut feed, &rig.handle, 2), 1);

    // Целая передача: байты выросли, а соединение закрылось ещё до опроса — смены фазы и числа соединений нет.
    let transfer =
        crate::lan_sharing::test_support::request_to_end(address, "GET", "/v1/scenes", None).expect("запрос");
    assert_eq!(transfer.0.status, 200);
    wait_until("соединение закрыто", || {
        rig.handle.telemetry().connections == 0
    });
    assert!(rig.handle.telemetry().bytes_sent > 0, "байты ушли");
    let written_for_bytes = poll_frames(&mut feed, &rig.handle, 3);
    finish(&service);

    assert_eq!(
        written_for_bytes, 0,
        "рост байтов без смены фазы и соединений записи не даёт"
    );
    assert_eq!(lan_share_lines(&path).len(), 1);
    assert_eq!(
        poll_frames(&mut disabled, &rig.handle, 5),
        0,
        "у выключенного журнала записей нет"
    );
}
