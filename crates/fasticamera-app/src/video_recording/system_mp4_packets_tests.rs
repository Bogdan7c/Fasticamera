//! Тесты приёма пакетов системного MP4: перевод кодов и настоящий журнал в файле.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalService,
    LayerSet, RecordingJournalEnd, RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo,
};
use serde_json::Value;

use super::*;

fn wire(track_code: i32, outcome_code: i32) -> SystemMp4PacketWire {
    SystemMp4PacketWire {
        track_code,
        raw_pts_us: 1_000_123,
        file_pts_us: 33_457,
        size_bytes: 4096,
        key_frame: true,
        outcome_code,
        forced_step_us: 0,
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
    let config = JournalConfig {
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        ..JournalConfig::default()
    };
    let service = JournalService::new(config, JournalDirectory::new(directory)).expect("конфиг верен");
    service.set_desired(JournalDesired::enabled(LayerSet::empty()));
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
    }
}

/// Строки журнала записи вида `muxer_packet`.
fn muxer_packet_lines(journal_path: &Path) -> Vec<Value> {
    std::fs::read_to_string(journal_path)
        .expect("файл журнала читается")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("строка — JSON"))
        .filter(|record| record["k"] == "muxer_packet")
        .collect()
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
