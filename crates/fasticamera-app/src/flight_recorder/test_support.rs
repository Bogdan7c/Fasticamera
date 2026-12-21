//! Общие помощники тестов журнала приложения: временный каталог, запущенный журнал, чтение файла журнала.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use frame_journal::{AppInfo, DeviceInfo, RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo};
use serde_json::Value;

use super::launch::FlightRecorderSection;
use super::service_wiring::{FlightRecorder, RecorderIdentity};

/// Сколько тест ждёт управляющий поток: с запасом, обычно это микросекунды.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// Временный каталог на тест (удаляется в конце).
pub(crate) struct TempDirectory(PathBuf);

impl TempDirectory {
    pub(crate) fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "fasticamera-flight-recorder-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("каталог создан");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("временный каталог не удалён: {error}");
        }
    }
}

/// Кто записывает в тестах.
pub(crate) fn test_identity() -> RecorderIdentity {
    RecorderIdentity {
        app: AppInfo {
            version: "test".to_owned(),
            build_type: "debug".to_owned(),
        },
        device: DeviceInfo {
            model: "test-phone".to_owned(),
        },
        build_revision: None,
        simulator: None,
    }
}

/// Журнал над каталогом `directory`; `launch_override` — `on`/`off`/нет.
pub(crate) fn start_recorder(directory: &Path, launch_override: Option<&str>) -> FlightRecorder {
    let section = FlightRecorderSection {
        directory: Some(directory.to_string_lossy().into_owned()),
        launch_override: launch_override.map(str::to_owned),
        ..FlightRecorderSection::default()
    };
    let launch = section.validate().expect("секция верна");
    FlightRecorder::start(&launch, test_identity())
}

/// Заголовок записи для тестов, где важно только имя файла.
pub(crate) fn sample_start(file_name: &str) -> RecordingJournalStart {
    RecordingJournalStart {
        app: test_identity().app,
        device: test_identity().device,
        mode: RecordingMode::Video,
        video: VideoInfo {
            file_name: file_name.to_owned(),
            container: "mp4".to_owned(),
            muxer_backend: "system_mp4".to_owned(),
            width: 3840,
            height: 2160,
            fps: 30.0,
            codec: "hevc".to_owned(),
            dynamic_range: "sdr8_rec709".to_owned(),
            stabilization: "off".to_owned(),
        },
        settings: SettingsSnapshot::new(),
        thermal_at_start: None,
        power_at_start: None,
        performance_hint: None,
    }
}

/// Все строки файла журнала как JSON.
pub(crate) fn read_journal(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("файл журнала читается")
        .lines()
        .map(|line| serde_json::from_str(line).expect("строка журнала — JSON"))
        .collect()
}

/// Журнал закрыт штатно: последняя строка — итог.
pub(crate) fn is_closed(path: &Path) -> bool {
    read_journal(path).last().is_some_and(|line| line["k"] == "footer")
}

/// Имена файлов журналов в каталоге, по возрастанию.
pub(crate) fn journal_files(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = match std::fs::read_dir(directory) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".journal.jsonl"))
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}
