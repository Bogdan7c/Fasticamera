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
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalClock, JournalConfig, JournalDesired, JournalDirectory,
    JournalService, JournalSink, JournalSummaryGrid, LayerSet, RecordingJournalEnd, RecordingJournalStart,
    RecordingMode, SettingsSnapshot, SummaryGridSide, VideoInfo,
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
    label: String,
}

impl JournalProbe {
    /// Включает журнал и начинает запись видео `label` (до кадров: предыстория держит лишь последние секунды).
    pub fn recording(label: &str) -> Self {
        Self::recording_with(label, JournalDesired::enabled(LayerSet::empty()), Self::quick_config())
    }

    /// Журнал с включёнными слоями `layers` и сеткой зон сводок `grid_side` x `grid_side` (слои и сетка фиксируются на
    /// старте записи, как в продукте).
    pub fn recording_with_layers(label: &str, layers: LayerSet, grid_side: u32) -> Self {
        let side = SummaryGridSide::new(grid_side).expect("сторона сетки в пределах журнала");
        let desired = JournalDesired::enabled(layers).with_summary_grid(JournalSummaryGrid::square(side));
        Self::recording_with(label, desired, Self::quick_config())
    }

    /// Конфиг службы с частым сбросом: тесты не ждут по четверти секунды.
    pub fn quick_config() -> JournalConfig {
        JournalConfig {
            drain_interval_ms: 5,
            flush_interval_ms: 20,
            ..JournalConfig::default()
        }
    }

    /// Запись с произвольным желаемым состоянием и конфигом службы.
    pub fn recording_with(label: &str, desired: JournalDesired, config: JournalConfig) -> Self {
        let mut probe = Self::idle_with(label, desired, config);
        probe.begin_recording();
        probe
    }

    /// Служба включена по `desired`, приёмник отдан системам, но запись видео ещё НЕ началась: журнал копит
    /// предысторию, а слои и сетку можно сменить [`Self::set_desired`] (как в продукте вне записи).
    pub fn idle_with(label: &str, desired: JournalDesired, config: JournalConfig) -> Self {
        let directory = TempDirectory::new(label);
        let service =
            JournalService::new(config, JournalDirectory::new(directory.path())).expect("конфиг журнала верен");
        service.set_desired(desired);
        Self {
            service,
            _directory: directory,
            path: PathBuf::new(),
            label: label.to_owned(),
        }
    }

    /// Запись на часах водителя шагов (`sim-10`): метки `t` берутся из `clock`, а полная полоса задерживает
    /// отправителя вместо потери — журнал двух прогонов можно сравнивать построчно.
    pub fn recording_on_clock(label: &str, desired: JournalDesired, clock: Arc<dyn JournalClock>) -> Self {
        let directory = TempDirectory::new(label);
        let service = JournalService::new(Self::quick_config(), JournalDirectory::new(directory.path()))
            .expect("конфиг журнала верен")
            .with_clock(clock)
            .with_producers_waiting_for_room();
        service.set_desired(desired);
        let mut probe = Self {
            service,
            _directory: directory,
            path: PathBuf::new(),
            label: label.to_owned(),
        };
        probe.begin_recording();
        probe
    }

    /// Меняет желаемое состояние службы (вне записи применяется сразу, во время записи откладывается до её конца).
    pub fn set_desired(&self, desired: JournalDesired) {
        self.service.set_desired(desired);
    }

    /// Начинает запись видео: слои и сетка замораживаются.
    pub fn begin_recording(&mut self) {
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
                file_name: format!("{}.mp4", self.label),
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
            power_at_start: None,
            performance_hint: None,
        };
        let BeginOutcome::Started { path } = self.service.begin_recording(start) else {
            panic!("запись журнала не началась");
        };
        self.path = path;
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
            label: label.to_owned(),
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
        self.finish_with_text().0
    }

    /// То же, что [`Self::finish`], плюс ТЕКСТ файла как есть (повтор на ПК и инструмент читают его, а не разобранные
    /// значения: числа обязаны вернуться теми же битами).
    pub fn finish_with_text(mut self) -> (JournalFile, String) {
        self.finish_current_file_with_text()
    }

    /// Заканчивает ТЕКУЩУЮ запись и читает её файл, оставляя службу живой: после этого можно начать следующую
    /// ([`Self::begin_recording`]) — стенд нескольких файлов за один поток камеры.
    pub fn finish_current_file(&mut self) -> JournalFile {
        self.finish_current_file_with_text().0
    }

    fn finish_current_file_with_text(&mut self) -> (JournalFile, String) {
        let EndOutcome::Finished(summary) = self.service.end_recording(RecordingJournalEnd::now()) else {
            panic!("запись журнала не закрылась штатно");
        };
        let text = std::fs::read_to_string(&summary.path).expect("файл журнала читается");
        let lines = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
            .collect();
        (
            JournalFile {
                lines,
                records_lost: summary.records_lost,
            },
            text,
        )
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
