//! Настоящий журнал «чёрного ящика» для тестов потока рендера: `JournalService` пишет файл во временный каталог,
//! тест разбирает его построчно (`serde_json`). Помощник подключается и интеграционными тестами (`mod.rs`), и
//! модульными тестами crate-а (`#[path]`), поэтому зависит только от `frame-journal` и `serde_json`.

#![allow(dead_code, reason = "каждый тест берёт своё подмножество помощников")]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение сигнализирует о провале"
)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalService,
    JournalSink, LayerSet, RecordingJournalEnd, RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo,
};
use serde_json::Value;

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

/// Временный каталог, удаляемый при выходе из области видимости (`tempfile` в зависимости проекта не входит).
pub struct TempDirectory {
    path: PathBuf,
}

impl TempDirectory {
    pub fn new(label: &str) -> Self {
        let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("render-loop-journal-{}-{label}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).expect("временный каталог создаётся");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Идущая запись журнала: служба включена, файл открыт, приёмник отдан системам.
pub struct JournalProbe {
    service: JournalService,
    _directory: TempDirectory,
    path: PathBuf,
}

impl JournalProbe {
    /// Включает журнал и начинает запись видео `label` (до кадров: предыстория держит лишь последние секунды).
    pub fn recording(label: &str) -> Self {
        let directory = TempDirectory::new(label);
        let config = JournalConfig {
            drain_interval_ms: 5,
            flush_interval_ms: 20,
            ..JournalConfig::default()
        };
        let service =
            JournalService::new(config, JournalDirectory::new(directory.path())).expect("конфиг журнала верен");
        service.set_desired(JournalDesired::enabled(LayerSet::empty()));
        let start = RecordingJournalStart {
            app: AppInfo {
                version: "test".to_owned(),
                build_type: "debug".to_owned(),
            },
            device: DeviceInfo {
                model: "pc-stand".to_owned(),
            },
            mode: RecordingMode::Video,
            video: VideoInfo {
                file_name: format!("{label}.mp4"),
                container: "mp4".to_owned(),
                muxer_backend: "rust_mp4".to_owned(),
                width: 128,
                height: 72,
                fps: 60.0,
                codec: "hevc".to_owned(),
                dynamic_range: "sdr".to_owned(),
                stabilization: "off".to_owned(),
            },
            settings: SettingsSnapshot::new(),
            thermal_at_start: None,
        };
        let BeginOutcome::Started { path } = service.begin_recording(start) else {
            panic!("запись журнала не началась");
        };
        Self {
            service,
            _directory: directory,
            path,
        }
    }

    /// Журнал ВЫКЛЮЧЕН: служба есть, приёмник отдан системам, но записи нет и файла нет (`begin_recording` → `Off`).
    pub fn switched_off(label: &str) -> Self {
        let directory = TempDirectory::new(label);
        let service = JournalService::new(JournalConfig::default(), JournalDirectory::new(directory.path()))
            .expect("конфиг журнала верен");
        service.set_desired(JournalDesired::disabled());
        Self {
            service,
            _directory: directory,
            path: PathBuf::new(),
        }
    }

    /// Сколько файлов лежит в каталоге журналов (у выключенного журнала — ноль).
    pub fn files_in_directory(&self) -> usize {
        std::fs::read_dir(self._directory.path()).map_or(0, |entries| entries.count())
    }

    /// Приёмник для систем камеры.
    pub fn sink(&self) -> JournalSink {
        self.service.sink()
    }

    /// Каталог с файлом журнала сейчас (для проверки «файлов нет»).
    pub fn directory(&self) -> &Path {
        self.path.parent().expect("у файла журнала есть каталог")
    }

    /// Заканчивает запись и читает файл: каждая строка обязана быть валидным JSON.
    pub fn finish(self) -> JournalFile {
        let EndOutcome::Finished(summary) = self.service.end_recording(RecordingJournalEnd::now()) else {
            panic!("запись журнала не закрылась штатно");
        };
        let lines = std::fs::read_to_string(&summary.path)
            .expect("файл журнала читается")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
            .collect();
        JournalFile {
            lines,
            records_lost: summary.records_lost,
        }
    }
}

/// Прочитанный файл журнала.
pub struct JournalFile {
    pub lines: Vec<Value>,
    /// Сколько записей потеряно за запись (то же число стоит в `footer.records_lost`).
    pub records_lost: u64,
}

impl JournalFile {
    /// Записи вида `kind` (поле `k`) в порядке файла.
    pub fn of_kind(&self, kind: &str) -> Vec<&Value> {
        self.lines.iter().filter(|line| line["k"] == kind).collect()
    }

    /// События с именем `name`.
    pub fn events(&self, name: &str) -> Vec<&Value> {
        self.lines
            .iter()
            .filter(|line| line["k"] == "event" && line["event"] == name)
            .collect()
    }

    /// Действия с именем `name`.
    pub fn actions(&self, name: &str) -> Vec<&Value> {
        self.lines
            .iter()
            .filter(|line| line["k"] == "action" && line["action"] == name)
            .collect()
    }

    /// Подачи в кодер с исходом `outcome` (`queued` / `dropped`) в порядке файла.
    pub fn submits(&self, outcome: &str) -> Vec<&Value> {
        self.of_kind("encoder_submit")
            .into_iter()
            .filter(|record| record["outcome"] == outcome)
            .collect()
    }

    /// Целое поле записи: отсутствие или другой тип — провал теста с понятным сообщением.
    pub fn int(record: &Value, field: &str) -> i64 {
        record[field]
            .as_i64()
            .unwrap_or_else(|| panic!("поле `{field}` не целое в {record}"))
    }
}
