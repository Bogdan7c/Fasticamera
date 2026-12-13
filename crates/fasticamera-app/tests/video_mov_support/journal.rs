//! Настоящий журнал «чёрного ящика» стенда: `JournalService` пишет файл во временный каталог, как на телефоне.

use std::path::{Path, PathBuf};

use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalService,
    JournalSink, JournalSummaryGrid, LayerSet, RecordingJournalEnd, RecordingJournalStart, RecordingMode,
    SettingsSnapshot, SummaryGridSide, VideoInfo,
};

use super::hevc::ClipSize;

/// Как часто поток записи журнала забирает очередь и сбрасывает файл: стенд сокращает умолчания, чтобы тест не ждал.
const STAND_DRAIN_INTERVAL_MS: u64 = 5;
const STAND_FLUSH_INTERVAL_MS: u64 = 20;

/// Общий тумблер журнала в сценарии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalMode {
    /// Журнал включён: запись идёт в файл.
    Enabled,
    /// Журнал выключен: файла нет, приёмник пустой.
    SwitchedOff,
}

/// Итог закрытия журнала записи.
#[derive(Debug)]
pub struct ClosedJournal {
    pub path: PathBuf,
    pub records_lost: u64,
}

/// Служба журнала с одной записью видео.
pub struct StandJournal {
    service: JournalService,
    mode: JournalMode,
    directory: PathBuf,
}

impl StandJournal {
    /// Создаёт службу над `directory` (каталог создаёт `JournalService`, как на телефоне).
    pub fn new(directory: &Path, mode: JournalMode) -> Self {
        Self::with_layers(directory, mode, LayerSet::empty(), SummaryGridSide::DEFAULT)
    }

    /// То же с включёнными слоями и стороной сетки зон сводок (фиксируются на старте записи, как в продукте).
    pub fn with_layers(directory: &Path, mode: JournalMode, layers: LayerSet, grid_side: SummaryGridSide) -> Self {
        Self::with_config(directory, mode, layers, grid_side, Self::stand_config())
    }

    /// Конфиг журнала стенда: умолчания продукта с короткими интервалами слива и сброса (тест не ждёт).
    pub fn stand_config() -> JournalConfig {
        JournalConfig {
            drain_interval_ms: STAND_DRAIN_INTERVAL_MS,
            flush_interval_ms: STAND_FLUSH_INTERVAL_MS,
            ..JournalConfig::default()
        }
    }

    /// То же со своим конфигом журнала: сценарию, где кадры идут быстрее реального времени и полос записей много
    /// (шумодав: ~10 записей на кадр), нужны очереди крупнее продуктовых, чтобы потерь не было.
    pub fn with_config(
        directory: &Path,
        mode: JournalMode,
        layers: LayerSet,
        grid_side: SummaryGridSide,
        config: JournalConfig,
    ) -> Self {
        let service =
            JournalService::new(config, JournalDirectory::new(directory)).expect("конфиг журнала стенда верен");
        service.set_desired(match mode {
            JournalMode::Enabled => {
                JournalDesired::enabled(layers).with_summary_grid(JournalSummaryGrid::square(grid_side))
            }
            JournalMode::SwitchedOff => JournalDesired::disabled(),
        });
        Self {
            service,
            mode,
            directory: directory.to_path_buf(),
        }
    }

    /// Приёмник для систем камеры (у выключенного журнала он неактивен).
    pub fn sink(&self) -> JournalSink {
        self.service.sink()
    }

    /// Каталог журналов.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Начинает запись журнала видео `.mov` до первого кадра. Выключенный журнал обязан ответить `Off`.
    pub fn begin_mov_recording(&self, video_file_name: &str, fps: f32, size: ClipSize) {
        let start = RecordingJournalStart {
            app: AppInfo {
                version: "e2e".to_owned(),
                build_type: "debug".to_owned(),
            },
            device: DeviceInfo {
                model: "pc-stand".to_owned(),
            },
            mode: RecordingMode::Video,
            video: VideoInfo {
                file_name: video_file_name.to_owned(),
                container: "mov".to_owned(),
                muxer_backend: "rust_mov".to_owned(),
                width: size.width,
                height: size.height,
                fps,
                codec: "hevc".to_owned(),
                dynamic_range: "sdr".to_owned(),
                stabilization: "off".to_owned(),
            },
            settings: SettingsSnapshot::new(),
            // Показаний нагрева на стенде нет: поле в заголовок не пишется.
            thermal_at_start: None,
            power_at_start: None,
            performance_hint: None,
        };
        match (self.mode, self.service.begin_recording(start)) {
            (JournalMode::Enabled, BeginOutcome::Started { path }) => {
                assert!(
                    path.to_string_lossy().ends_with(".journal.jsonl"),
                    "файл журнала назван по видео: {path:?}"
                );
            }
            (JournalMode::SwitchedOff, BeginOutcome::Off) => {}
            (mode, outcome) => panic!("журнал в режиме {mode:?} ответил на начало записи {outcome:?}"),
        }
    }

    /// Заканчивает запись журнала. `None` — журнал был выключен и записи не было.
    pub fn end_recording(&self) -> Option<ClosedJournal> {
        match (self.mode, self.service.end_recording(RecordingJournalEnd::now())) {
            (JournalMode::Enabled, EndOutcome::Finished(summary)) => {
                assert!(!summary.write_failed, "запись журнала в файл не падала: {summary:?}");
                Some(ClosedJournal {
                    path: summary.path,
                    records_lost: summary.records_lost,
                })
            }
            (JournalMode::SwitchedOff, EndOutcome::NotRecording) => None,
            (mode, outcome) => panic!("журнал в режиме {mode:?} ответил на конец записи {outcome:?}"),
        }
    }
}
