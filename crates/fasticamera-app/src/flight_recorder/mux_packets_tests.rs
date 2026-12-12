//! Журнал пакетов файла: что именно записано про пакет, сдвиг метки и отброшенный пакет.

use frame_journal::BeginOutcome;
use frame_journal::record::{MuxerBackend, MuxerTrack, StaticLabel};
use settings_contract::{DebugSettings, FlightRecorderSwitch};

use super::{WrittenPacket, forced_step_us};
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, read_journal, sample_start, start_recorder};

#[test]
fn forced_step_is_the_distance_from_the_natural_stamp_or_nothing() {
    assert_eq!(forced_step_us(16_667, 16_667), None, "метка выросла сама");
    assert_eq!(
        forced_step_us(16_667, 16_668),
        Some(1),
        "сдвиг на шаг, который сделал клок"
    );
    assert_eq!(forced_step_us(0, 3), Some(3));
    assert_eq!(
        forced_step_us(20, 5),
        None,
        "файл не бывает раньше естественной метки: сдвига нет"
    );
}

#[test]
fn every_written_and_dropped_packet_becomes_one_muxer_packet_line_with_both_clocks() {
    let directory = TempDirectory::new("mux-packets");
    let recorder = start_recorder(directory.path(), Some("on"));
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let recording = link.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mov")) else {
        panic!("запись открылась");
    };
    let packets = recording.packet_journal(MuxerBackend::RustMov);

    packets.written(WrittenPacket {
        track: MuxerTrack::Video,
        raw_pts_us: 1_000_000,
        file_pts_us: 0,
        forced_step_us: None,
        size_bytes: 900,
        key_frame: true,
    });
    packets.written(WrittenPacket {
        track: MuxerTrack::Video,
        raw_pts_us: 1_033_333,
        file_pts_us: 33_334,
        forced_step_us: forced_step_us(33_333, 33_334),
        size_bytes: 300,
        key_frame: false,
    });
    packets.dropped_negative_pts(MuxerTrack::Audio, -7, 64);
    packets.muxer_failure(StaticLabel::new("muxer_error"));
    recording.end().expect("закрыт");

    let lines = read_journal(&path);
    let packet_lines: Vec<_> = lines.iter().filter(|line| line["k"] == "muxer_packet").collect();
    assert_eq!(packet_lines.len(), 3);
    let first = packet_lines[0];
    assert_eq!(
        (
            first["backend"].as_str(),
            first["track"].as_str(),
            first["raw_pts_us"].as_i64(),
            first["file_pts_us"].as_i64()
        ),
        (Some("rust_mov"), Some("video"), Some(1_000_000), Some(0))
    );
    assert_eq!(
        (
            first["size_bytes"].as_u64(),
            first["key_frame"].as_bool(),
            first["outcome"].as_str()
        ),
        (Some(900), Some(true), Some("written"))
    );
    assert!(first.get("forced_step_us").is_none(), "сдвига не было — ключа нет");
    assert_eq!(packet_lines[1]["forced_step_us"], 1, "сдвиг записан числом мкс");
    let dropped = packet_lines[2];
    assert_eq!(
        (dropped["outcome"].as_str(), dropped["track"].as_str()),
        (Some("dropped_negative_pts"), Some("audio"))
    );
    assert!(
        dropped.get("file_pts_us").is_none(),
        "в файл пакет не лёг: метки файла нет"
    );
    let failure = lines
        .iter()
        .find(|line| line["event"] == "muxer_failure")
        .expect("отказ муксера записан");
    assert_eq!(failure["reason"], "muxer_error");
}

#[test]
fn a_packet_journal_of_a_recording_without_a_journal_writes_nothing_anywhere() {
    let directory = TempDirectory::new("mux-packets-off");
    let recorder = start_recorder(directory.path(), Some("off"));
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::On));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let recording = link.recording_journal();
    // Журнал записи не открыт (выключен переопределением запуска): журнал пакетов — пустышка.
    let packets = recording.packet_journal(MuxerBackend::RustMp4);
    packets.written(WrittenPacket {
        track: MuxerTrack::Video,
        raw_pts_us: 1,
        file_pts_us: 0,
        forced_step_us: None,
        size_bytes: 1,
        key_frame: true,
    });
    assert!(!link.sink().is_base_active());
    assert!(std::fs::read_dir(directory.path()).expect("каталог").next().is_none());
}
