//! Настоящий журнал сцены на время теста: `JournalService` пишет файл в каталог сцены, тест читает строки.
//!
//! Подставного приёмника у журнала нет (он создаётся только службой), поэтому события рекордера проверяются
//! по настоящему файлу `<номер сцены>.journal.jsonl`.

use std::path::{Path, PathBuf};

use frame_journal::record::SceneJournalId;
use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalService,
    JournalSink, LayerSet, RecordingJournalEnd, SceneJournalStart, SettingsSnapshot,
};
use serde_json::Value;

use super::ports::TestDir;

pub struct TestJournal {
    service: JournalService,
    _journals_root: TestDir,
    path: PathBuf,
}

impl TestJournal {
    /// Начинает журнал сцены `scene_id` в каталоге сцены (он уже существует).
    pub fn start(scene_id: &str, scene_directory: &Path) -> Self {
        let journals_root = TestDir::new("journals");
        let config = JournalConfig {
            drain_interval_ms: 5,
            flush_interval_ms: 20,
            prehistory_ms: 500,
            ..JournalConfig::default()
        };
        let service = JournalService::new(
            config,
            JournalDirectory::new(journals_root.path().join("flight-recorder")),
        )
        .expect("журнал создаётся");
        service.set_desired(JournalDesired::enabled(LayerSet::empty()));
        let start = SceneJournalStart {
            app: AppInfo {
                version: "0.1.0".to_owned(),
                build_type: "test".to_owned(),
            },
            device: DeviceInfo {
                model: "fake-phone".to_owned(),
            },
            settings: SettingsSnapshot::new().with_flag("raw_scene", true),
            thermal_at_start: None,
            power_at_start: None,
            performance_hint: None,
            scene_id: SceneJournalId::new(scene_id).expect("номер сцены годится журналу"),
            scene_directory: scene_directory.to_path_buf(),
        };
        let path = match service.begin_scene_recording(start) {
            BeginOutcome::Started { path } => path,
            other => panic!("журнал сцены не начат: {other:?}"),
        };
        Self {
            service,
            _journals_root: journals_root,
            path,
        }
    }

    pub fn sink(&self) -> JournalSink {
        self.service.sink()
    }

    /// Файл журнала в каталоге сцены.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Закрывает журнал и читает все строки файла.
    pub fn finish(&self) -> Vec<Value> {
        match self.service.end_recording(RecordingJournalEnd::now()) {
            EndOutcome::Finished(_) => {}
            other => panic!("журнал не закрыт: {other:?}"),
        }
        read_lines(&self.path)
    }
}

/// Читает журнал построчно; каждая строка обязана быть валидным JSON.
pub fn read_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("журнал читается")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}

/// События журнала с таким именем, по порядку.
pub fn events_named<'lines>(lines: &'lines [Value], name: &str) -> Vec<&'lines Value> {
    lines.iter().filter(|line| line["event"] == name).collect()
}

/// Имена всех событий по порядку: так видно, что порядок событий сцены правильный.
pub fn event_names(lines: &[Value]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|line| line["event"].as_str().map(str::to_owned))
        .collect()
}
