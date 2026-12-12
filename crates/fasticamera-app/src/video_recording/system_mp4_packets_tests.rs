//! Тесты приёма пакетов системного MP4: перевод кодов и настоящий журнал в файле.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalLayer,
    JournalService, LayerSet, RecordingJournalEnd, RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo,
};
use serde_json::Value;

use super::*;
use crate::video_recording::journal_wire::ABSENT_NS;

fn wire(track_code: i32, outcome_code: i32) -> SystemMp4PacketWire {
    SystemMp4PacketWire {
        track_code,
        raw_pts_us: 1_000_123,
        file_pts_us: 33_457,
        size_bytes: 4096,
        key_frame: true,
        outcome_code,
        forced_step_us: 0,
        lock_wait_ns: ABSENT_NS,
        write_start_ns: ABSENT_NS,
        write_ns: ABSENT_NS,
        buffered_before_start: false,
    }
}

/// Вызов с измеренными временами записи (слой «Speed & Encoder»).
fn timed_wire(track_code: i32, outcome_code: i32) -> SystemMp4PacketWire {
    SystemMp4PacketWire {
        lock_wait_ns: 120_000,
        write_start_ns: 9_000_000_000,
        write_ns: 450_000,
        ..wire(track_code, outcome_code)
    }
}

#[test]
fn every_track_and_outcome_code_becomes_its_journal_value() {
    let video = wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
        .into_record()
        .expect("видео записано");
    assert_eq!(video.track, MuxerTrack::Video);
    assert_eq!(video.outcome, MuxerPacketOutcome::Written);
    assert_eq!(video.backend, MuxerBackend::SystemMp4);
    assert_eq!(video.raw_pts_us, 1_000_123);
    assert_eq!(video.file_pts_us, Some(33_457));
    assert_eq!(video.size_bytes, 4096);
    assert!(video.key_frame);
    assert_eq!(video.forced_step_us, None);

    let audio = wire(TRACK_CODE_AUDIO, OUTCOME_CODE_WRITTEN)
        .into_record()
        .expect("звук записан");
    assert_eq!(audio.track, MuxerTrack::Audio);

    let dropped = wire(TRACK_CODE_VIDEO, OUTCOME_CODE_DROPPED_NEGATIVE_PTS)
        .into_record()
        .expect("отброшенный");
    assert_eq!(dropped.outcome, MuxerPacketOutcome::DroppedNegativePts);
    // У отброшенного пакета метки в файле нет, даже если Kotlin прислал число.
    assert_eq!(dropped.file_pts_us, None);
}

#[test]
fn forced_step_is_kept_only_for_a_written_packet_and_only_when_positive() {
    let forced = SystemMp4PacketWire {
        forced_step_us: 7,
        ..wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
    };
    assert_eq!(forced.into_record().expect("записан").forced_step_us, Some(7));

    let dropped_with_step = SystemMp4PacketWire {
        forced_step_us: 7,
        ..wire(TRACK_CODE_VIDEO, OUTCOME_CODE_DROPPED_NEGATIVE_PTS)
    };
    assert_eq!(dropped_with_step.into_record().expect("отброшен").forced_step_us, None);
}

#[test]
fn unknown_codes_and_negative_numbers_are_errors_not_records() {
    assert_eq!(
        wire(2, OUTCOME_CODE_WRITTEN).into_record(),
        Err(PacketWireError::UnknownTrackCode(2))
    );
    assert_eq!(
        wire(-1, OUTCOME_CODE_WRITTEN).into_record(),
        Err(PacketWireError::UnknownTrackCode(-1))
    );
    assert_eq!(
        wire(TRACK_CODE_AUDIO, 9).into_record(),
        Err(PacketWireError::UnknownOutcomeCode(9))
    );
    let negative_size = SystemMp4PacketWire {
        size_bytes: -5,
        ..wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
    };
    assert_eq!(negative_size.into_record(), Err(PacketWireError::NegativeSize(-5)));
    let negative_step = SystemMp4PacketWire {
        forced_step_us: -1,
        ..wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
    };
    assert_eq!(
        negative_step.into_record(),
        Err(PacketWireError::NegativeForcedStep(-1))
    );
}

/// Временный каталог с уборкой (`tempfile` в зависимости приложения не входит).
struct TempDirectory(PathBuf);

impl TempDirectory {
    fn new(label: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("fasticamera-sys-mp4-{}-{label}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).expect("временный каталог");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn service_in(directory: &Path) -> JournalService {
    service_with_layers(directory, LayerSet::empty())
}

fn service_with_layers(directory: &Path, layers: LayerSet) -> JournalService {
    let config = JournalConfig {
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        ..JournalConfig::default()
    };
    let service = JournalService::new(config, JournalDirectory::new(directory)).expect("конфиг верен");
    service.set_desired(JournalDesired::enabled(layers));
    service
}

fn recording_start() -> RecordingJournalStart {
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

/// Строки журнала записи вида `kind`.
fn lines_of_kind(journal_path: &Path, kind: &str) -> Vec<Value> {
    std::fs::read_to_string(journal_path)
        .expect("файл журнала читается")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("строка — JSON"))
        .filter(|record| record["k"] == kind)
        .collect()
}

/// Строки журнала записи вида `muxer_packet`.
fn muxer_packet_lines(journal_path: &Path) -> Vec<Value> {
    lines_of_kind(journal_path, "muxer_packet")
}

#[test]
fn packets_reach_the_journal_file_as_system_mp4_records_with_every_field() {
    let directory = TempDirectory::new("file");
    let service = service_in(directory.path());
    let BeginOutcome::Started { path } = service.begin_recording(recording_start()) else {
        panic!("журнал должен открыться");
    };
    let intake = SystemMp4PacketIntake::new();
    let sink = service.sink();

    intake.deliver(&sink, wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN));
    intake.deliver(
        &sink,
        SystemMp4PacketWire {
            raw_pts_us: 2_000_000,
            file_pts_us: 66_000,
            size_bytes: 300,
            key_frame: false,
            forced_step_us: 4,
            ..wire(TRACK_CODE_AUDIO, OUTCOME_CODE_WRITTEN)
        },
    );
    intake.deliver(
        &sink,
        SystemMp4PacketWire {
            raw_pts_us: 5,
            size_bytes: 100,
            ..wire(TRACK_CODE_VIDEO, OUTCOME_CODE_DROPPED_NEGATIVE_PTS)
        },
    );
    // Неизвестный код: в файле записи нет, счётчик вырос.
    intake.deliver(&sink, wire(7, OUTCOME_CODE_WRITTEN));

    let EndOutcome::Finished(summary) = service.end_recording(RecordingJournalEnd::now()) else {
        panic!("запись журнала должна закрыться");
    };
    assert_eq!(summary.records_lost, 0);
    let lines = muxer_packet_lines(&path);
    assert_eq!(lines.len(), 3, "три валидных пакета, неизвестный код записи не создал");

    let video = &lines[0];
    assert_eq!(video["backend"], "system_mp4");
    assert_eq!(video["track"], "video");
    assert_eq!(video["raw_pts_us"], 1_000_123);
    assert_eq!(video["file_pts_us"], 33_457);
    assert_eq!(video["size_bytes"], 4096);
    assert_eq!(video["key_frame"], true);
    assert_eq!(video["outcome"], "written");
    assert!(video.get("forced_step_us").is_none(), "сдвига не было: поля нет");
    assert!(video["t"].is_u64(), "у записи есть метка времени");

    let audio = &lines[1];
    assert_eq!(audio["track"], "audio");
    assert_eq!(audio["raw_pts_us"], 2_000_000);
    assert_eq!(audio["file_pts_us"], 66_000);
    assert_eq!(audio["key_frame"], false);
    assert_eq!(audio["forced_step_us"], 4);

    let dropped = &lines[2];
    assert_eq!(dropped["outcome"], "dropped_negative_pts");
    assert_eq!(dropped["raw_pts_us"], 5);
    assert!(dropped.get("file_pts_us").is_none(), "у отброшенного метки в файле нет");

    assert_eq!(intake.rejected_count(), 1);
}

#[test]
fn a_switched_off_journal_creates_nothing_and_counts_nothing() {
    let directory = TempDirectory::new("off");
    let service = service_in(directory.path());
    service.set_desired(JournalDesired::disabled());
    let intake = SystemMp4PacketIntake::new();

    // Даже мусорный код при выключенном журнале не считается: поведение от журнала не зависит.
    intake.deliver(&service.sink(), wire(9, 9));
    intake.deliver(&service.sink(), wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN));

    assert_eq!(intake.rejected_count(), 0);
    assert_eq!(
        service.begin_recording(recording_start()),
        BeginOutcome::Off,
        "выключенный журнал не открывает файл"
    );
    let entries = std::fs::read_dir(directory.path())
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(entries, 0, "ни файла, ни записей");
}

#[test]
fn rejected_calls_are_counted_every_time_even_though_the_warning_is_logged_once() {
    let directory = TempDirectory::new("count");
    let service = service_in(directory.path());
    let BeginOutcome::Started { path } = service.begin_recording(recording_start()) else {
        panic!("журнал должен открыться");
    };
    let intake = SystemMp4PacketIntake::new();
    let sink = service.sink();
    for _ in 0..5 {
        intake.deliver(&sink, wire(3, OUTCOME_CODE_WRITTEN));
    }
    assert_eq!(intake.rejected_count(), 5);
    let _ = service.end_recording(RecordingJournalEnd::now());
    assert!(muxer_packet_lines(&path).is_empty());
}

#[test]
fn a_timed_call_gives_the_unchanged_muxer_packet_and_a_muxer_write_with_the_same_key() {
    let directory = TempDirectory::new("timed");
    let service = service_with_layers(directory.path(), LayerSet::empty().with(JournalLayer::SpeedEncoder));
    let BeginOutcome::Started { path } = service.begin_recording(recording_start()) else {
        panic!("журнал должен открыться");
    };
    let intake = SystemMp4PacketIntake::new();
    intake.deliver(&service.sink(), timed_wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN));
    // Звук ждал старта муксера в буфере: замок взят раньше, поэтому ожидания замка у записи нет.
    intake.deliver(
        &service.sink(),
        SystemMp4PacketWire {
            lock_wait_ns: ABSENT_NS,
            buffered_before_start: true,
            raw_pts_us: 7,
            ..timed_wire(TRACK_CODE_AUDIO, OUTCOME_CODE_WRITTEN)
        },
    );
    let _ = service.end_recording(RecordingJournalEnd::now());

    let packets = muxer_packet_lines(&path);
    assert_eq!(packets.len(), 2, "основа — по записи на пакет, как без слоя");
    let writes = lines_of_kind(&path, "muxer_write");
    assert_eq!(writes.len(), 2);
    let video = &writes[0];
    assert_eq!(video["backend"], "system_mp4");
    assert_eq!(video["track"], "video");
    assert_eq!(
        video["raw_pts_us"], packets[0]["raw_pts_us"],
        "ключ связи с muxer_packet"
    );
    assert_eq!(video["lock_wait_ns"], 120_000);
    assert_eq!(video["write_start_ns"], 9_000_000_000_i64);
    assert_eq!(video["write_ns"], 450_000);
    assert_eq!(video["buffered_before_start"], false);
    let audio = &writes[1];
    assert_eq!(audio["track"], "audio");
    assert_eq!(audio["raw_pts_us"], 7);
    assert!(
        audio.get("lock_wait_ns").is_none(),
        "страж «нет» стал отсутствующим полем"
    );
    assert_eq!(audio["buffered_before_start"], true);
    assert_eq!(intake.rejected_count(), 0);
}

#[test]
fn with_the_layer_off_the_base_record_is_the_same_and_no_muxer_write_appears() {
    let directory = TempDirectory::new("layer-off");
    let service = service_in(directory.path());
    let BeginOutcome::Started { path } = service.begin_recording(recording_start()) else {
        panic!("журнал должен открыться");
    };
    let intake = SystemMp4PacketIntake::new();
    intake.deliver(&service.sink(), timed_wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN));
    // Мусор во временах при выключенном слое не разбирается и не считается: слой не влияет на основу.
    intake.deliver(
        &service.sink(),
        SystemMp4PacketWire {
            write_ns: -7,
            ..timed_wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
        },
    );
    let _ = service.end_recording(RecordingJournalEnd::now());

    let packets = muxer_packet_lines(&path);
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[0]["file_pts_us"], 33_457);
    assert!(lines_of_kind(&path, "muxer_write").is_empty());
    assert_eq!(intake.rejected_count(), 0);
}

#[test]
fn an_unmeasured_call_with_the_layer_on_gives_only_the_base_record() {
    // Уровень `Packets` (Kotlin времён не мерил), слой при этом включён: только основа.
    let directory = TempDirectory::new("unmeasured");
    let service = service_with_layers(directory.path(), LayerSet::empty().with(JournalLayer::SpeedEncoder));
    let BeginOutcome::Started { path } = service.begin_recording(recording_start()) else {
        panic!("журнал должен открыться");
    };
    let intake = SystemMp4PacketIntake::new();
    intake.deliver(&service.sink(), wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN));
    let _ = service.end_recording(RecordingJournalEnd::now());

    assert_eq!(muxer_packet_lines(&path).len(), 1);
    assert!(lines_of_kind(&path, "muxer_write").is_empty());
    assert_eq!(intake.rejected_count(), 0);
}

#[test]
fn timing_values_are_validated_and_inconsistent_groups_are_errors() {
    assert_eq!(
        timed_wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
            .into_write_record()
            .expect("верно")
            .expect("измерено")
            .write_ns,
        450_000
    );
    assert_eq!(
        wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN).into_write_record(),
        Ok(None)
    );
    // Ноль — настоящее значение, а не «нет».
    let zero_wait = SystemMp4PacketWire {
        lock_wait_ns: 0,
        ..timed_wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
    };
    assert_eq!(
        zero_wait
            .into_write_record()
            .expect("верно")
            .expect("измерено")
            .lock_wait_ns,
        Some(0)
    );
    let half_measured = SystemMp4PacketWire {
        write_ns: ABSENT_NS,
        ..timed_wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
    };
    assert_eq!(
        half_measured.into_write_record(),
        Err(PacketWireError::TimingGroupIncomplete)
    );
    let negative = SystemMp4PacketWire {
        lock_wait_ns: -5,
        ..timed_wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
    };
    assert_eq!(
        negative.into_write_record(),
        Err(PacketWireError::NegativeValue {
            field: "lock_wait_ns",
            value: -5
        })
    );
    assert_eq!(
        timed_wire(TRACK_CODE_VIDEO, OUTCOME_CODE_DROPPED_NEGATIVE_PTS).into_write_record(),
        Err(PacketWireError::TimingOnUnwrittenPacket)
    );
}

#[test]
fn a_broken_timing_group_is_counted_but_does_not_take_the_base_record_away() {
    let directory = TempDirectory::new("broken-timing");
    let service = service_with_layers(directory.path(), LayerSet::empty().with(JournalLayer::SpeedEncoder));
    let BeginOutcome::Started { path } = service.begin_recording(recording_start()) else {
        panic!("журнал должен открыться");
    };
    let intake = SystemMp4PacketIntake::new();
    intake.deliver(
        &service.sink(),
        SystemMp4PacketWire {
            write_ns: ABSENT_NS,
            ..timed_wire(TRACK_CODE_VIDEO, OUTCOME_CODE_WRITTEN)
        },
    );
    let _ = service.end_recording(RecordingJournalEnd::now());

    assert_eq!(muxer_packet_lines(&path).len(), 1);
    assert!(lines_of_kind(&path, "muxer_write").is_empty());
    assert_eq!(intake.rejected_count(), 1);
}
