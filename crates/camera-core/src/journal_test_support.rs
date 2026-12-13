//! Общий стенд тестов отдачи в журнал («чёрный ящик»): настоящий `JournalService` во временном каталоге.
//! Проверяются записи, которые реально легли в файл, а не факт вызова приёмника.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalLayer,
    JournalService, JournalSink, LayerSet, RecordingJournalEnd, RecordingJournalStart, RecordingMode, SettingsSnapshot,
    VideoInfo,
};
use serde_json::Value;

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

/// Временный каталог журнала с уборкой (`tempfile` в зависимостях crate-а нет).
pub(crate) struct TempDirectory(PathBuf);

impl TempDirectory {
    pub(crate) fn new() -> Self {
        let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("camera-core-journal-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).expect("временный каталог создаётся");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn recording_start() -> RecordingJournalStart {
    RecordingJournalStart {
        app: AppInfo {
            version: "test".to_owned(),
            build_type: "debug".to_owned(),
        },
        device: DeviceInfo {
            model: "test-phone".to_owned(),
        },
        mode: RecordingMode::Video,
        video: VideoInfo {
            file_name: "VID_1.mp4".to_owned(),
            container: "mp4".to_owned(),
            muxer_backend: "rust_mp4".to_owned(),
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

/// Настоящий журнал: сначала приёмник отдаётся движку, потом `record` открывает запись, а `finish` её закрывает.
pub(crate) struct JournalProbe {
    pub(crate) directory: TempDirectory,
    service: JournalService,
}

impl JournalProbe {
    pub(crate) fn new(desired: JournalDesired) -> Self {
        let directory = TempDirectory::new();
        let config = JournalConfig {
            drain_interval_ms: 5,
            flush_interval_ms: 20,
            ..JournalConfig::default()
        };
        let service =
            JournalService::new(config, JournalDirectory::new(directory.path())).expect("конфиг журнала верен");
        service.set_desired(desired);
        Self { directory, service }
    }

    pub(crate) fn enabled() -> Self {
        Self::new(JournalDesired::enabled(LayerSet::empty()))
    }

    /// Журнал включён, включены только перечисленные слои.
    pub(crate) fn with_layers(layers: &[JournalLayer]) -> Self {
        Self::new(Self::desired_with(layers))
    }

    /// Желаемое состояние журнала: включён, слои — ровно перечисленные.
    pub(crate) fn desired_with(layers: &[JournalLayer]) -> JournalDesired {
        let set = layers.iter().fold(LayerSet::empty(), |set, layer| set.with(*layer));
        JournalDesired::enabled(set)
    }

    /// Сменить набор слоёв на ходу (включить или выключить слой посреди работы).
    pub(crate) fn set_desired(&self, desired: JournalDesired) {
        self.service.set_desired(desired);
    }

    pub(crate) fn sink(&self) -> JournalSink {
        self.service.sink()
    }

    /// Открывает запись: записи основы, отданные после этого, попадают в файл.
    pub(crate) fn start_recording(&self) -> BeginOutcome {
        self.service.begin_recording(recording_start())
    }

    /// Закрывает запись и возвращает все строки файла.
    pub(crate) fn finish(&self, path: &Path) -> Vec<Value> {
        let EndOutcome::Finished(_) = self.service.end_recording(RecordingJournalEnd::now()) else {
            panic!("запись должна закрыться штатно");
        };
        std::fs::read_to_string(path)
            .expect("файл журнала читается")
            .lines()
            .map(|line| serde_json::from_str(line).expect("строка журнала — JSON"))
            .collect()
    }
}

pub(crate) fn started_path(outcome: BeginOutcome) -> PathBuf {
    match outcome {
        BeginOutcome::Started { path } => path,
        other => panic!("запись журнала не началась: {other:?}"),
    }
}

pub(crate) fn records_with(lines: &[Value], kind: &str, name_key: &str, name: &str) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| line["k"] == kind && line[name_key] == name)
        .cloned()
        .collect()
}
