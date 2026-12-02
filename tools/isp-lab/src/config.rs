//! Настройки запуска стенда: где лежат серии и наборы, сколько кадров разбега, validation, таймаут GPU.
//!
//! Источник — аргументы командной строки; умолчания — переменные окружения и домашний каталог. В коде путей
//! владельца нет: умолчание `~/fasticamera-captures/...` — то же место, куда серии кладёт `raw_series_pull.py`.

use std::env;
use std::path::PathBuf;
use std::time::Duration;

use crate::view::PixelExtent;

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

/// Профиль движения устройства относительно корня репозитория: фокус, ось и стабилизация камер телефона.
const DEFAULT_MOTION_PROFILE: &str = "device-profiles/oneplus-cph2447/camera-motion.json";
/// Таблица шума устройства относительно корня репозитория (модель шума стадий временного слоя, сессия 05).
const DEFAULT_NOISE_TABLE: &str = "device-profiles/oneplus-cph2447/noise-profile.json";
/// Корень репозитория относительно каталога стенда (`tools/isp-lab`).
const REPOSITORY_ROOT_FROM_LAB: &str = "../..";

/// Где лежит профиль движения по умолчанию: в репозитории рядом со стендом (путь вычислен при сборке из места
/// пакета, поэтому работает из любого текущего каталога). `--motion-profile` перекрывает.
pub fn default_motion_profile_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(REPOSITORY_ROOT_FROM_LAB)
        .join(DEFAULT_MOTION_PROFILE)
}

/// Где лежит таблица шума по умолчанию: в репозитории рядом со стендом. `--noise-table` перекрывает.
pub fn default_noise_table_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(REPOSITORY_ROOT_FROM_LAB)
        .join(DEFAULT_NOISE_TABLE)
}

/// Наибольшая сторона снимка без окна: картинку собирает GPU в одну storage-картинку, а 16384 — обычный предел
/// `maxImageDimension2D` настольных GPU (больше устройство откажет посреди кадра, а не на разборе аргументов).
pub const MAX_SNAPSHOT_SIDE: u32 = 16_384;

/// Размер картинки снимка без окна по умолчанию (`--snapshot-size`).
pub const DEFAULT_SNAPSHOT_SIZE: PixelExtent = PixelExtent {
    width: 1600,
    height: 1200,
};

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
    /// Два набора A / B шторкой (`--start-view a-vs-b`).
    SetAVsSetB,
    /// Что убрал набор A.
    RemovedBySetA,
    /// Что убрал набор B.
    RemovedBySetB,
    /// «Совмещение»: разность текущего и прошлого кадра с совмещением.
    Alignment,
    /// «Совмещение»: шторка «без совмещения / с совмещением».
    AlignmentShutter,
    /// «Совмещение»: наложение прошлого кадра на текущий.
    AlignmentOverlay,
    /// «Сложилось кадров»: карта накопления временной стадии набора A.
    CountMapSetA,
}

/// Путь ISP при запуске (`--start-path`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartPath {
    /// Качественный путь (цепочка V4).
    #[default]
    Quality,
    /// Видоискатель: продукт — слитый проход, наборы — видоискатель из плоскости со стадиями.
    Viewfinder,
}

/// Вкладка внизу при запуске (`--start-tab`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartTab {
    /// Приборы.
    #[default]
    Scopes,
    /// Меры шумодава.
    Measures,
    /// Числа вида «Совмещение».
    Alignment,
}

/// С чего начинается окно: нужно для воспроизводимых снимков окна и запуска «на конкретном виде».
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartPreset {
    /// Вид сравнения.
    pub view: StartView,
    /// Вкладка внизу.
    pub tab: StartTab,
    /// Путь ISP.
    pub path: StartPath,
    /// Сразу посчитать меры после открытия серии (`--run-measures`).
    pub run_measures: bool,
    /// Файл набора из каталога наборов, который загрузить в набор A при запуске (`--start-set-a <имя>`).
    pub set_a_file: Option<String>,
    /// Файл набора из каталога наборов, который загрузить в набор B при запуске (`--start-set-b <имя>`).
    pub set_b_file: Option<String>,
    /// Демозаик стороны A (`--demosaic-a menon|ha|hrc|bilinear`).
    pub demosaic_a: crate::engine::api::LabDemosaic,
    /// Демозаик стороны B (`--demosaic-b menon|ha|hrc|bilinear`).
    pub demosaic_b: crate::engine::api::LabDemosaic,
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
    /// Файл профиля движения устройства (вид «Совмещение», стадии временного слоя).
    pub motion_profile: PathBuf,
    /// Файл таблицы шума устройства (модель шума стадий временного слоя).
    pub noise_table: PathBuf,
    /// Снимок без окна (`--snapshot <out.png>`): куда писать картинку вида; `None` — обычное окно.
    pub snapshot: Option<PathBuf>,
    /// Размер картинки снимка (`--snapshot-size WxH`).
    pub snapshot_size: PixelExtent,
    /// Увеличение снимка в процентах (`--snapshot-zoom 100..=800`, `None` — «вписать кадр»).
    pub snapshot_zoom: Option<u32>,
    /// Центр снимка в пикселях кадра (`--snapshot-center X,Y`, `None` — центр кадра).
    pub snapshot_center: Option<[f64; 2]>,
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
        "неизвестный аргумент {0} (есть: --series-root, --settings-dir, --open, --warmup-frames, --validation, --start-view, --start-tab, --run-measures, --start-set-a, --start-frame, --start-path, --motion-profile, --noise-table, --snapshot, --snapshot-size, --snapshot-zoom, --snapshot-center)"
    )]
    Unknown(String),
    /// Размер не в виде `ШxВ`.
    #[error("{argument}: «{value}» — нужен размер вида 1600x1200, каждая сторона от 1 до {MAX_SNAPSHOT_SIDE}")]
    BadSize {
        /// Аргумент.
        argument: String,
        /// Значение.
        value: String,
    },
    /// Увеличение снимка вне допустимого диапазона `100..=800`.
    #[error("{argument}: «{value}» — нужно целое увеличение от 100 до 800 (%)")]
    BadZoom {
        /// Аргумент.
        argument: String,
        /// Значение.
        value: String,
    },
    /// Центр снимка не в виде `X,Y`.
    #[error("{argument}: «{value}» — нужны координаты кадра вида 2048,1536 (конечные числа ≥ 0)")]
    BadCenter {
        /// Аргумент.
        argument: String,
        /// Значение.
        value: String,
    },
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
        let mut motion_profile = default_motion_profile_path();
        let mut noise_table = default_noise_table_path();
        let mut snapshot = None;
        let mut snapshot_size = DEFAULT_SNAPSHOT_SIZE;
        let mut snapshot_zoom = None;
        let mut snapshot_center = None;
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
                "--motion-profile" => motion_profile = PathBuf::from(value()?),
                "--noise-table" => noise_table = PathBuf::from(value()?),
                "--snapshot" => snapshot = Some(PathBuf::from(value()?)),
                "--snapshot-size" => {
                    let text = value()?;
                    snapshot_size = parse_size(&text).ok_or_else(|| ConfigError::BadSize {
                        argument: argument.clone(),
                        value: text,
                    })?;
                }
                "--snapshot-zoom" => {
                    let text = value()?;
                    let parsed = text
                        .parse::<u32>()
                        .ok()
                        .filter(|z| (crate::view::ZOOM_PERCENT_MIN..=crate::view::ZOOM_PERCENT_MAX).contains(z));
                    snapshot_zoom = Some(parsed.ok_or_else(|| ConfigError::BadZoom {
                        argument: argument.clone(),
                        value: text,
                    })?);
                }
                "--snapshot-center" => {
                    let text = value()?;
                    snapshot_center = Some(parse_center(&text).ok_or_else(|| ConfigError::BadCenter {
                        argument: argument.clone(),
                        value: text,
                    })?);
                }
                "--start-view" => {
                    let text = value()?;
                    start.view = match text.as_str() {
                        "before-after" => StartView::BeforeAfter,
                        "a-vs-b" => StartView::SetAVsSetB,
                        "removed-a" => StartView::RemovedBySetA,
                        "removed-b" => StartView::RemovedBySetB,
                        "alignment" => StartView::Alignment,
                        "alignment-shutter" => StartView::AlignmentShutter,
                        "alignment-overlay" => StartView::AlignmentOverlay,
                        "count-map-a" => StartView::CountMapSetA,
                        _ => {
                            return Err(ConfigError::NotAChoice {
                                argument: argument.clone(),
                                value: text,
                                allowed: "before-after, a-vs-b, removed-a, removed-b, alignment, alignment-shutter, \
                                          alignment-overlay, count-map-a",
                            });
                        }
                    };
                }
                "--start-path" => {
                    let text = value()?;
                    start.path = match text.as_str() {
                        "quality" => StartPath::Quality,
                        "viewfinder" => StartPath::Viewfinder,
                        _ => {
                            return Err(ConfigError::NotAChoice {
                                argument: argument.clone(),
                                value: text,
                                allowed: "quality, viewfinder",
                            });
                        }
                    };
                }
                "--start-tab" => {
                    let text = value()?;
                    start.tab = match text.as_str() {
                        "scopes" => StartTab::Scopes,
                        "measures" => StartTab::Measures,
                        "alignment" => StartTab::Alignment,
                        _ => {
                            return Err(ConfigError::NotAChoice {
                                argument: argument.clone(),
                                value: text,
                                allowed: "scopes, measures, alignment",
                            });
                        }
                    };
                }
                "--run-measures" => start.run_measures = true,
                "--start-set-a" => start.set_a_file = Some(value()?),
                "--start-set-b" => start.set_b_file = Some(value()?),
                "--demosaic-a" => {
                    let text = value()?;
                    start.demosaic_a = crate::engine::api::LabDemosaic::from_cli_name(&text).ok_or_else(|| {
                        ConfigError::NotAChoice {
                            argument: argument.clone(),
                            value: text,
                            allowed: "menon, ha, hrc, bilinear",
                        }
                    })?;
                }
                "--demosaic-b" => {
                    let text = value()?;
                    start.demosaic_b = crate::engine::api::LabDemosaic::from_cli_name(&text).ok_or_else(|| {
                        ConfigError::NotAChoice {
                            argument: argument.clone(),
                            value: text,
                            allowed: "menon, ha, hrc, bilinear",
                        }
                    })?;
                }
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
            motion_profile,
            noise_table,
            snapshot,
            snapshot_size,
            snapshot_zoom,
            snapshot_center,
            open_series,
            start,
        })
    }
}

/// Координаты центра снимка `X,Y` (конечные неотрицательные числа в пикселях кадра).
fn parse_center(text: &str) -> Option<[f64; 2]> {
    let (x, y) = text.split_once(',')?;
    let x = x.trim().parse::<f64>().ok()?;
    let y = y.trim().parse::<f64>().ok()?;
    (x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0).then_some([x, y])
}

/// Размер `ШxВ` (оба числа от 1 до [`MAX_SNAPSHOT_SIDE`]).
fn parse_size(text: &str) -> Option<PixelExtent> {
    let (width, height) = text.split_once(['x', 'X'])?;
    let (width, height) = (width.parse::<u32>().ok()?, height.parse::<u32>().ok()?);
    let fits = |side: u32| (1..=MAX_SNAPSHOT_SIDE).contains(&side);
    (fits(width) && fits(height)).then_some(PixelExtent { width, height })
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
            "--motion-profile",
            "/data/motion.json",
            "--noise-table",
            "/data/noise.json",
            "--start-path",
            "viewfinder",
        ]))
        .expect("аргументы верны");
        assert_eq!(config.noise_table, PathBuf::from("/data/noise.json"));
        assert_eq!(config.series_root, PathBuf::from("/data/series"));
        assert_eq!(config.settings_dir, PathBuf::from("/data/sets"));
        assert_eq!(config.pause_warmup_frames, 3);
        assert_eq!(config.motion_profile, PathBuf::from("/data/motion.json"));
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
                set_b_file: None,
                demosaic_a: crate::engine::api::LabDemosaic::Menon,
                demosaic_b: crate::engine::api::LabDemosaic::Menon,
                frame: Some(5),
                path: StartPath::Viewfinder,
            }
        );
        assert!(matches!(
            LabConfig::from_args(args(&["--start-path", "sideways"])),
            Err(ConfigError::NotAChoice { .. })
        ));
        assert_eq!(
            LabConfig::from_args(args(&["--start-view", "count-map-a"])).map(|config| config.start.view),
            Ok(StartView::CountMapSetA)
        );
        assert!(matches!(
            LabConfig::from_args(args(&["--start-view", "sideways"])),
            Err(ConfigError::NotAChoice { .. })
        ));
        // Без аргумента профиль лежит в репозитории рядом со стендом и существует.
        let defaults = LabConfig::from_args(args(&[
            "--series-root",
            "/s",
            "--settings-dir",
            "/d",
            "--start-view",
            "alignment-overlay",
        ]))
        .expect("аргументы верны");
        assert!(
            defaults
                .motion_profile
                .ends_with("device-profiles/oneplus-cph2447/camera-motion.json")
        );
        assert!(
            defaults.motion_profile.is_file(),
            "{}",
            defaults.motion_profile.display()
        );
        assert_eq!(defaults.start.view, StartView::AlignmentOverlay);
        assert_eq!(defaults.snapshot, None);
        assert_eq!(defaults.snapshot_size, DEFAULT_SNAPSHOT_SIZE);
        let snap = LabConfig::from_args(args(&[
            "--series-root",
            "/s",
            "--settings-dir",
            "/d",
            "--snapshot",
            "/tmp/a.png",
            "--snapshot-size",
            "800x600",
        ]))
        .expect("аргументы верны");
        assert_eq!(snap.snapshot, Some(PathBuf::from("/tmp/a.png")));
        assert_eq!(
            snap.snapshot_size,
            PixelExtent {
                width: 800,
                height: 600
            }
        );
        for bad in ["800", "0x600", "axb", "800x", "16385x100", "100x99999"] {
            assert!(
                matches!(
                    LabConfig::from_args(args(&["--snapshot-size", bad])),
                    Err(ConfigError::BadSize { .. })
                ),
                "{bad}"
            );
        }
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
        let bad = LabConfig::from_args(args(&["--snapshot-zoom", "900"])).unwrap_err();
        assert!(matches!(bad, ConfigError::BadZoom { .. }), "{bad:?}");
        let bad_center = LabConfig::from_args(args(&["--snapshot-center", "nope"])).unwrap_err();
        assert!(matches!(bad_center, ConfigError::BadCenter { .. }), "{bad_center:?}");
        let zoomed = LabConfig::from_args(args(&[
            "--series-root",
            "/s",
            "--settings-dir",
            "/c",
            "--snapshot-zoom",
            "400",
            "--snapshot-center",
            "1536,2048",
        ]))
        .unwrap();
        assert_eq!(zoomed.snapshot_zoom, Some(400));
        assert_eq!(zoomed.snapshot_center, Some([1536.0, 2048.0]));
    }
}
