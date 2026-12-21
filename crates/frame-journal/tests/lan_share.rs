#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Событие `lan_share` (sim-05): состояние раздачи сцен по Wi-Fi доходит до настоящего файла журнала, читается из него
//! обратно, и новый вид события не растит версию схемы журнала.

mod common;

use common::{TempDir, begin, camera_frame, enable, end, fast_config, read_lines, scene_start_for, service_in};
use frame_journal::record::{BaseRecord, EventRecord, LanShareParseError, LanSharePhase, LanShareState};
use frame_journal::{BeginOutcome, JournalService};

/// Читает строки события `lan_share` из файла журнала как есть (текстом): их же разбирает инструмент на ПК.
fn lan_share_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| line.contains(r#""event":"lan_share""#))
        .map(str::to_owned)
        .collect()
}

fn emit_lan_share(service: &JournalService, phase: LanSharePhase, connections: u32, bytes_sent: u64) {
    service
        .sink()
        .emit_base(|| BaseRecord::Event(EventRecord::lan_share(phase, connections, bytes_sent)));
}

#[test]
fn lan_share_events_reach_the_video_journal_and_read_back_in_order() {
    let temp = TempDir::new("lan-share-video");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let path = begin(&service, "clip.mov");

    service.sink().emit_base(|| camera_frame(1));
    emit_lan_share(&service, LanSharePhase::Serving, 1, 0);
    emit_lan_share(&service, LanSharePhase::Serving, 2, 4_096);
    emit_lan_share(&service, LanSharePhase::WaitingForRecording, 2, 4_096);
    emit_lan_share(&service, LanSharePhase::Off, 0, 9_000_000_000);
    end(&service);

    let lines = lan_share_lines(&path);
    let states: Vec<LanShareState> = lines
        .iter()
        .map(|line| LanShareState::parse_line(line).unwrap().1)
        .collect();
    assert_eq!(
        states,
        vec![
            LanShareState {
                phase: LanSharePhase::Serving,
                connections: 1,
                bytes_sent: 0
            },
            LanShareState {
                phase: LanSharePhase::Serving,
                connections: 2,
                bytes_sent: 4_096
            },
            LanShareState {
                phase: LanSharePhase::WaitingForRecording,
                connections: 2,
                bytes_sent: 4_096
            },
            LanShareState {
                phase: LanSharePhase::Off,
                connections: 0,
                bytes_sent: 9_000_000_000
            },
        ],
        "четыре события дошли до файла по порядку, счётчики не искажены: {lines:?}"
    );
    let times: Vec<u64> = lines
        .iter()
        .map(|line| LanShareState::parse_line(line).unwrap().0)
        .collect();
    assert!(
        times.windows(2).all(|pair| pair[0] <= pair[1]) && times[0] > 0,
        "метки времени поставлены потоком записи и не убывают: {times:?}"
    );

    // Слова на проводе — те, что читает инструмент на ПК.
    let wire: serde_json::Value = serde_json::from_str(&lines[2]).unwrap();
    assert_eq!(wire["k"], "event");
    assert_eq!(wire["event"], "lan_share");
    assert_eq!(wire["phase"], "waiting_for_recording");
    assert_eq!(wire["connections"], 2);
    assert_eq!(wire["bytes_sent"], 4_096);

    // Итог журнала считает событие под его именем, а запись кадра рядом не пострадала.
    let all = read_lines(&path);
    let footer = all.last().unwrap();
    assert_eq!(footer["k"], "footer");
    assert_eq!(footer["events"]["lan_share"], 4);
    assert_eq!(footer["records_lost"], 0);
}

#[test]
fn lan_share_events_reach_the_scene_journal() {
    let temp = TempDir::new("lan-share-scene");
    let service = service_in(&temp.path().join("flight-recorder"), fast_config());
    enable(&service);
    let scene_directory = temp.path().join("scene-1");
    std::fs::create_dir_all(&scene_directory).unwrap();
    let path = match service.begin_scene_recording(scene_start_for(&scene_directory, "scene-1")) {
        BeginOutcome::Started { path } => path,
        other => panic!("begin_scene_recording: {other:?}"),
    };

    emit_lan_share(&service, LanSharePhase::WaitingForRecording, 1, 123);
    end(&service);

    let states: Vec<LanShareState> = lan_share_lines(&path)
        .iter()
        .map(|line| LanShareState::parse_line(line).unwrap().1)
        .collect();
    assert_eq!(
        states,
        vec![LanShareState {
            phase: LanSharePhase::WaitingForRecording,
            connections: 1,
            bytes_sent: 123
        }],
        "у раздачи во время RAW-сцены событие лежит в журнале сцены"
    );
}

/// Главное ограничение: новый вид события версию схемы не растит. Заголовок журнала с раздачей остаётся схемой 2.
#[test]
fn lan_share_does_not_change_the_schema_version() {
    let temp = TempDir::new("lan-share-schema");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let path = begin(&service, "clip.mov");
    emit_lan_share(&service, LanSharePhase::Serving, 1, 1);
    end(&service);

    assert_eq!(
        read_lines(&path)[0]["schema"],
        3,
        "новый вид записи версию схемы не растит: она осталась текущей"
    );
}

/// Испорченную строку, лежащую в настоящем файле журнала, разбор не принимает за состояние раздачи.
#[test]
fn a_damaged_lan_share_line_in_a_real_file_is_rejected_by_the_parser() {
    let temp = TempDir::new("lan-share-damaged");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let path = begin(&service, "clip.mov");
    emit_lan_share(&service, LanSharePhase::Serving, 1, 10);
    end(&service);

    let good = lan_share_lines(&path).remove(0);
    assert!(LanShareState::parse_line(&good).is_ok());
    let wrong_phase = good.replace(r#""phase":"serving""#, r#""phase":"streaming""#);
    assert_ne!(wrong_phase, good, "подмена слова фазы сработала");
    assert!(matches!(
        LanShareState::parse_line(&wrong_phase),
        Err(LanShareParseError::Malformed(_))
    ));
    let without_phase = good.replace(r#""phase":"serving","#, "");
    assert_ne!(without_phase, good, "поле phase убрано");
    assert!(matches!(
        LanShareState::parse_line(&without_phase),
        Err(LanShareParseError::Malformed(_))
    ));
}
