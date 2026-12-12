//! Журнал пакетов файла: что именно записано про пакет, сдвиг метки и отброшенный пакет.

use frame_journal::BeginOutcome;
use frame_journal::record::{MuxerBackend, MuxerTrack, StaticLabel};
use settings_contract::{DebugSettings, FlightRecorderSwitch};

use super::{PacketArrival, WrittenPacket, forced_step_us};
use crate::flight_recorder::launch::FlightRecorderSection;
use crate::flight_recorder::service_wiring::FlightRecorder;
use crate::flight_recorder::test_support::{
    IDLE_TIMEOUT, TempDirectory, read_journal, sample_start, start_recorder, test_identity,
};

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

    packets.written(
        WrittenPacket {
            track: MuxerTrack::Video,
            raw_pts_us: 1_000_000,
            file_pts_us: 0,
            forced_step_us: None,
            size_bytes: 900,
            key_frame: true,
        },
        packets.start_write_timer(),
        PacketArrival::Live,
    );
    packets.written(
        WrittenPacket {
            track: MuxerTrack::Video,
            raw_pts_us: 1_033_333,
            file_pts_us: 33_334,
            forced_step_us: forced_step_us(33_333, 33_334),
            size_bytes: 300,
            key_frame: false,
        },
        packets.start_write_timer(),
        PacketArrival::Live,
    );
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
    packets.written(
        WrittenPacket {
            track: MuxerTrack::Video,
            raw_pts_us: 1,
            file_pts_us: 0,
            forced_step_us: None,
            size_bytes: 1,
            key_frame: true,
        },
        packets.start_write_timer(),
        PacketArrival::Live,
    );
    assert!(!link.sink().is_base_active());
    assert!(std::fs::read_dir(directory.path()).expect("каталог").next().is_none());
}

/// Журнал над `directory`, включённый запуском с набором слоёв `layers_json` (значение поля `layers`).
/// Ждёт, пока управляющий поток применит желаемое состояние (запуск `on` включает журнал не мгновенно).
fn settle_recorder(recorder: &FlightRecorder) {
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
}

fn recorder_with_layers(directory: &TempDirectory, layers_json: &str) -> FlightRecorder {
    let section: FlightRecorderSection = serde_json::from_str(&format!(
        r#"{{"directory": {:?}, "launch_override": "on", "layers": {layers_json}}}"#,
        directory.path().to_string_lossy()
    ))
    .expect("секция разбирается");
    let recorder = FlightRecorder::start(&section.validate().expect("секция верна"), test_identity());
    settle_recorder(&recorder);
    recorder
}

fn video_packet(raw_pts_us: i64) -> WrittenPacket {
    WrittenPacket {
        track: MuxerTrack::Video,
        raw_pts_us,
        file_pts_us: raw_pts_us - 1_000_000,
        forced_step_us: None,
        size_bytes: 500,
        key_frame: false,
    }
}

#[test]
fn with_the_speed_layer_a_timed_write_gives_the_unchanged_packet_and_a_muxer_write_with_the_same_key() {
    let directory = TempDirectory::new("mux-write-on");
    let recorder = recorder_with_layers(&directory, r#"["speed_encoder"]"#);
    let recording = recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mov")) else {
        panic!("запись открылась");
    };
    let packets = recording.packet_journal(MuxerBackend::RustMp4);
    assert!(packets.timing_enabled());

    let video_timer = packets.start_write_timer();
    std::thread::sleep(std::time::Duration::from_millis(3));
    packets.written(video_packet(1_040_000), video_timer, PacketArrival::Live);
    let audio_timer = packets.start_write_timer();
    packets.written(
        WrittenPacket {
            track: MuxerTrack::Audio,
            ..video_packet(1_050_000)
        },
        audio_timer,
        PacketArrival::BufferedBeforeStart,
    );
    recording.end().expect("закрыт");

    let lines = read_journal(&path);
    let packet_lines: Vec<_> = lines.iter().filter(|line| line["k"] == "muxer_packet").collect();
    let write_lines: Vec<_> = lines.iter().filter(|line| line["k"] == "muxer_write").collect();
    assert_eq!(packet_lines.len(), 2, "основа осталась как без слоя");
    assert_eq!(write_lines.len(), 2);
    let video = write_lines[0];
    assert_eq!(video["backend"], "rust_mp4");
    assert_eq!(video["track"], "video");
    assert_eq!(video["raw_pts_us"], 1_040_000);
    assert!(video.get("lock_wait_ns").is_none(), "замка муксера у Rust-пути нет");
    assert!(
        video["write_ns"].as_u64().expect("длительность") >= 3_000_000,
        "писали не меньше 3 мс: {video}"
    );
    assert_eq!(video["buffered_before_start"], false);
    // Момент начала записи лежит до момента отдачи записи в очередь (`t` ставит отправитель после записи).
    assert!(video["write_start_ns"].as_u64().expect("начало") <= video["t"].as_u64().expect("t"));
    let audio = write_lines[1];
    assert_eq!(audio["track"], "audio");
    assert_eq!(audio["buffered_before_start"], true);
}

#[test]
fn without_the_speed_layer_the_timer_reads_no_clock_and_no_muxer_write_appears() {
    let directory = TempDirectory::new("mux-write-off");
    let recorder = recorder_with_layers(&directory, r#"["processing_zoom"]"#);
    let recording = recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_2.mov")) else {
        panic!("запись открылась");
    };
    let packets = recording.packet_journal(MuxerBackend::RustMov);
    assert!(!packets.timing_enabled());

    let timer = packets.start_write_timer();
    assert!(
        timer.started_at_boottime_ns.is_none(),
        "слой выключен: часы не читаются"
    );
    packets.written(video_packet(2_000_000), timer, PacketArrival::Live);
    recording.end().expect("закрыт");

    let lines = read_journal(&path);
    assert_eq!(lines.iter().filter(|line| line["k"] == "muxer_packet").count(), 1);
    assert_eq!(lines.iter().filter(|line| line["k"] == "muxer_write").count(), 0);
}
