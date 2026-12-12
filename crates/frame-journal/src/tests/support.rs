//! Помощники: быстрый конфиг, описание записи, чтение журнала построчно.

use std::path::Path;

use serde_json::Value;

use crate::config::JournalConfig;
use crate::record::{ActionRecord, BaseRecord};
use crate::recording::{AppInfo, DeviceInfo, RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo};

/// Конфиг для тестов: частые такты, чтобы тесты шли быстро.
pub(super) fn fast_config() -> JournalConfig {
    JournalConfig {
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        prehistory_ms: 500,
        ..JournalConfig::default()
    }
}

pub(super) fn start_for(file_name: &str) -> RecordingJournalStart {
    RecordingJournalStart {
        app: AppInfo {
            version: "0.1.0".to_owned(),
            build_type: "debug".to_owned(),
        },
        device: DeviceInfo {
            model: "test-phone".to_owned(),
        },
        mode: RecordingMode::Video,
        video: VideoInfo {
            file_name: file_name.to_owned(),
            container: "mov".to_owned(),
            muxer_backend: "rust_mov".to_owned(),
            width: 1920,
            height: 1080,
            fps: 60.0,
            codec: "hevc".to_owned(),
            dynamic_range: "sdr".to_owned(),
            stabilization: "off".to_owned(),
        },
        settings: SettingsSnapshot::new().with_flag("flight_recorder", true),
        thermal_at_start: None,
        power_at_start: None,
        performance_hint: None,
    }
}

pub(super) fn base_record() -> BaseRecord {
    BaseRecord::Action(ActionRecord::PhotoInRecording)
}

/// Читает журнал построчно; каждая строка обязана быть валидным JSON.
pub(super) fn read_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}
