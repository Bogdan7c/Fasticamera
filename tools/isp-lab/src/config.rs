//! Настройки запуска стенда: где лежат серии и наборы, сколько кадров разбега, validation, таймаут GPU.
//!
//! Источник — аргументы командной строки; умолчания — переменные окружения и домашний каталог. В коде путей
//! владельца нет: умолчание `~/fasticamera-captures/...` — то же место, куда серии кладёт `raw_series_pull.py`.

use std::env;
use std::path::PathBuf;
use std::time::Duration;

/// Переменная окружения с корнем серий (перекрывает умолчание, аргумент перекрывает её).
pub const SERIES_ROOT_ENV: &str = "FASTICAMERA_SERIES_ROOT";
/// Корень серий относительно домашнего каталога.
const DEFAULT_SERIES_ROOT: &str = "fasticamera-captures/raw-series";
/// Каталог наборов настроек относительно домашнего каталога.
const DEFAULT_SETTINGS_DIR: &str = "fasticamera-captures/isp-lab-settings";
/// Кадров разбега при пересчёте кадра на паузе (память временной стадии «как при игре»).
const DEFAULT_PAUSE_WARMUP_FRAMES: u64 = 8;
/// Сколько ждать GPU на кадр, прежде чем назвать это ошибкой.
const DEFAULT_GPU_WAIT: Duration = Duration::from_secs(5);

/// Слой validation Vulkan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationChoice {
    /// Без слоя (обычная работа: слой замедляет кадр в разы).
    Off,
    /// Полная validation (отладка стадии).
    Full,
}

/// Вид сравнения при запуске (`--start-view`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartView {
    /// «До / после» шторкой.
    #[default]
    BeforeAfter,
    /// Что убрал набор A.
    RemovedBySetA,
    /// Что убрал набор B.
    RemovedBySetB,
}

/// Вкладка внизу при запуске (`--start-tab`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartTab {
    /// Приборы.
    #[default]
    Scopes,
    /// Меры шумодава.
    Measures,
}

/// С чего начинается окно: нужно для воспроизводимых снимков окна и запуска «на конкретном виде».
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartPreset {
    /// Вид сравнения.
    pub view: StartView,
    /// Вкладка внизу.
    pub tab: StartTab,
    /// Сразу посчитать меры после открытия серии (`--run-measures`).
    pub run_measures: bool,
    /// Файл набора из каталога наборов, который загрузить в набор A при запуске (`--start-set-a <имя>`).
    pub set_a_file: Option<String>,
    /// Кадр, на который перемотать после открытия серии (`--start-frame <N>`).
    pub frame: Option<u64>,
}

/// Настройки запуска.
#[derive(Debug, Clone, PartialEq)]
pub struct LabConfig {
    /// Корень серий.
    pub series_root: PathBuf,
    /// Каталог наборов настроек.
    pub settings_dir: PathBuf,
    /// Кадров разбега на паузе.
    pub pause_warmup_frames: u64,
    /// Validation.
    pub validation: ValidationChoice,
    /// Таймаут GPU на кадр.
    pub gpu_wait: Duration,
    /// Серия, которую открыть сразу при запуске (`--open <каталог>`); `None` — выбрать в окне.
    pub open_series: Option<PathBuf>,
    /// С чего начинается окно.
    pub start: StartPreset,
}

/// Ошибка аргументов.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// Аргумент без значения.
    #[error("у аргумента {0} нет значения")]
    MissingValue(String),
    /// Неизвестный аргумент.
    #[error(
        "неизвестный аргумент {0} (есть: --series-root, --settings-dir, --open, --warmup-frames, --validation, --start-view, --start-tab, --run-measures, --start-set-a, --start-frame)"
    )]
    Unknown(String),
    /// Число не читается.
    #[error("{argument}: «{value}» — не целое число")]
    NotANumber {
        /// Аргумент.
        argument: String,
        /// Значение.
        value: String,
    },
    /// Значение аргумента не из списка.
    #[error("{argument}: «{value}» не подходит (есть: {allowed})")]
    NotAChoice {
        /// Аргумент.
        argument: String,
        /// Значение.
        value: String,
        /// Допустимые значения.
        allowed: &'static str,
    },
    /// Нет домашнего каталога, а путь не задан.
    #[error("нет HOME: задайте --series-root и --settings-dir")]
    NoHome,
}

impl LabConfig {
    /// Читает аргументы (без имени программы) поверх умолчаний.
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Self, ConfigError> {
        let home = env::var_os("HOME").map(PathBuf::from);
        let mut series_root = env::var_os(SERIES_ROOT_ENV)
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(DEFAULT_SERIES_ROOT)));
        let mut settings_dir = home.as_ref().map(|home| home.join(DEFAULT_SETTINGS_DIR));
        let mut pause_warmup_frames = DEFAULT_PAUSE_WARMUP_FRAMES;
        let mut validation = ValidationChoice::Off;
        let mut open_series = None;
        let mut start = StartPreset::default();
        let mut args = args.into_iter();
        while let Some(argument) = args.next() {
            let mut value = || args.next().ok_or_else(|| ConfigError::MissingValue(argument.clone()));
            match argument.as_str() {
                "--series-root" => series_root = Some(PathBuf::from(value()?)),
                "--settings-dir" => settings_dir = Some(PathBuf::from(value()?)),
                "--warmup-frames" => {
                    let text = value()?;
                    pause_warmup_frames = text.parse().map_err(|_| ConfigError::NotANumber {
                        argument: argument.clone(),
                        value: text,
                    })?;
                }
                "--validation" => validation = ValidationChoice::Full,
                "--open" => open_series = Some(PathBuf::from(value()?)),
                "--start-view" => {
                    let text = value()?;
                    start.view = match text.as_str() {
                        "before-after" => StartView::BeforeAfter,
                        "removed-a" => StartView::RemovedBySetA,
                        "removed-b" => StartView::RemovedBySetB,
                        _ => {
                            return Err(ConfigError::NotAChoice {
                                argument: argument.clone(),
                                value: text,
                                allowed: "before-after, removed-a, removed-b",
                            });
                        }
                    };
                }
                "--start-tab" => {
                    let text = value()?;
                    start.tab = match text.as_str() {
                        "scopes" => StartTab::Scopes,
                        "measures" => StartTab::Measures,
                        _ => {
                            return Err(ConfigError::NotAChoice {
                                argument: argument.clone(),
                                value: text,
                                allowed: "scopes, measures",
                            });
                        }
                    };
                }
                "--run-measures" => start.run_measures = true,
                "--start-set-a" => start.set_a_file = Some(value()?),
                "--start-frame" => {
                    let text = value()?;
                    start.frame = Some(text.parse().map_err(|_| ConfigError::NotANumber {
                        argument: argument.clone(),
                        value: text,
                    })?);
                }
                _ => return Err(ConfigError::Unknown(argument)),
            }
        }
        Ok(Self {
            series_root: series_root.ok_or(ConfigError::NoHome)?,
            settings_dir: settings_dir.ok_or(ConfigError::NoHome)?,
            pause_warmup_frames,
            validation,
            gpu_wait: DEFAULT_GPU_WAIT,
            open_series,
            start,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn arguments_override_defaults_and_errors_are_named() {
        let config = LabConfig::from_args(args(&[
            "--series-root",
            "/data/series",
            "--settings-dir",
            "/data/sets",
            "--warmup-frames",
            "3",
            "--validation",
            "--open",
            "/data/series/20261129-211749_cam2",
            "--start-view",
            "removed-a",
            "--start-tab",
            "measures",
            "--run-measures",
            "--start-set-a",
            "echo-weak",
            "--start-frame",
            "5",
        ]))
        .expect("аргументы верны");
        assert_eq!(config.series_root, PathBuf::from("/data/series"));
        assert_eq!(config.settings_dir, PathBuf::from("/data/sets"));
        assert_eq!(config.pause_warmup_frames, 3);
        assert_eq!(config.validation, ValidationChoice::Full);
        assert_eq!(
            config.open_series,
            Some(PathBuf::from("/data/series/20261129-211749_cam2"))
        );
        assert_eq!(
            config.start,
            StartPreset {
                view: StartView::RemovedBySetA,
                tab: StartTab::Measures,
                run_measures: true,
                set_a_file: Some("echo-weak".to_owned()),
                frame: Some(5)
            }
        );
        assert!(matches!(
            LabConfig::from_args(args(&["--start-view", "sideways"])),
            Err(ConfigError::NotAChoice { .. })
        ));
        assert_eq!(
            LabConfig::from_args(args(&["--warmup-frames", "x"])),
            Err(ConfigError::NotANumber {
                argument: "--warmup-frames".to_owned(),
                value: "x".to_owned()
            })
        );
        assert_eq!(
            LabConfig::from_args(args(&["--series-root"])),
            Err(ConfigError::MissingValue("--series-root".to_owned()))
        );
        assert!(matches!(
            LabConfig::from_args(args(&["--fast"])),
            Err(ConfigError::Unknown(_))
        ));
    }
}
