//! Папки настольной сборки (E158): настройки, пресеты вида, снимки, журналы и папки прогонов
//! лежат в `~/.local/share/fasticamera-desktop/` — отдельно от данных телефона и от репозитория.
//! Папку можно задать флагом запуска ([`DataRoot::Explicit`]); тесты берут временную.
//!
//! Раскладка внутри папки приложения:
//! ```text
//! <app_dir>/            настройки и пресеты вида (их ведёт приложение)
//!   photos/             снимки (файловый склад `stubs::media_store`)
//!   journals/           журналы «чёрного ящика»
//!   runs/<метка UTC>/   папки прогонов (`platform-calls.jsonl` и прочее)
//! ```
//!
//! Чтение окружения (`XDG_DATA_HOME`, `HOME`) вынесено в [`XdgEnvironment`]: разбор пути —
//! чистая функция от неё, поэтому тесты не трогают переменные процесса (в edition 2024 это `unsafe`
//! и гоняется с параллельными тестами).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Имя папки приложения внутри каталога данных.
pub const APP_DIR_NAME: &str = "fasticamera-desktop";
/// Подкаталог снимков.
pub const PHOTOS_DIR_NAME: &str = "photos";
/// Подкаталог журналов «чёрного ящика».
pub const JOURNALS_DIR_NAME: &str = "journals";
/// Подкаталог папок прогонов.
pub const RUNS_DIR_NAME: &str = "runs";
/// Сколько раз пробуем суффикс `-2`, `-3`… при совпадении метки прогона, прежде чем сдаться.
const MAX_RUN_NAME_ATTEMPTS: u32 = 1000;

/// Где лежат данные настольной сборки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataRoot {
    /// Стандартное место: `$XDG_DATA_HOME/fasticamera-desktop` или `~/.local/share/fasticamera-desktop`.
    Xdg,
    /// Папка приложения задана явно (флаг запуска, тесты): это и есть `app_dir`.
    Explicit(PathBuf),
}

/// Переменные окружения, нужные для поиска папки данных.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XdgEnvironment {
    /// `XDG_DATA_HOME`.
    pub xdg_data_home: Option<OsString>,
    /// `HOME`.
    pub home: Option<OsString>,
}

impl XdgEnvironment {
    /// Читает переменные текущего процесса.
    pub fn from_process() -> Self {
        Self {
            xdg_data_home: std::env::var_os("XDG_DATA_HOME"),
            home: std::env::var_os("HOME"),
        }
    }
}

/// Ошибки папок настольной сборки.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("не найдена папка данных: нужен абсолютный XDG_DATA_HOME или HOME")]
    NoDataHome,
    #[error("не удалось создать папку {path}: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("часы системы показывают время до 1970 года: метку прогона не построить")]
    ClockBeforeEpoch,
    #[error("не удалось подобрать свободное имя папки прогона {stamp} за {attempts} попыток")]
    RunNamesExhausted { stamp: String, attempts: u32 },
}

/// Папки настольной сборки; все четыре существуют после [`DesktopDirectories::prepare`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopDirectories {
    /// Корень данных приложения (настройки, пресеты вида).
    pub app_dir: PathBuf,
    /// Снимки.
    pub photos_dir: PathBuf,
    /// Журналы «чёрного ящика».
    pub journals_dir: PathBuf,
    /// Родитель папок прогонов.
    pub runs_root: PathBuf,
}

impl DesktopDirectories {
    /// Находит папки по окружению процесса и создаёт недостающие.
    pub fn prepare(root: &DataRoot) -> Result<Self, StorageError> {
        Self::prepare_with_environment(root, &XdgEnvironment::from_process())
    }

    /// То же с заданным окружением (тесты).
    pub fn prepare_with_environment(root: &DataRoot, environment: &XdgEnvironment) -> Result<Self, StorageError> {
        let app_dir = resolve_app_dir(root, environment)?;
        let directories = Self {
            photos_dir: app_dir.join(PHOTOS_DIR_NAME),
            journals_dir: app_dir.join(JOURNALS_DIR_NAME),
            runs_root: app_dir.join(RUNS_DIR_NAME),
            app_dir,
        };
        for directory in [
            &directories.app_dir,
            &directories.photos_dir,
            &directories.journals_dir,
            &directories.runs_root,
        ] {
            create_dir_all(directory)?;
        }
        Ok(directories)
    }

    /// Создаёт новую папку прогона `runs/<YYYYMMDDTHHMMSSZ>` по текущему времени.
    pub fn create_run_dir(&self) -> Result<PathBuf, StorageError> {
        self.create_run_dir_at(SystemTime::now())
    }

    /// Создаёт папку прогона по заданному времени. Имя занято (два запуска в одну секунду) —
    /// добавляется суффикс `-2`, `-3`…; чужая папка никогда не переиспользуется.
    pub fn create_run_dir_at(&self, now: SystemTime) -> Result<PathBuf, StorageError> {
        let unix_seconds = now
            .duration_since(UNIX_EPOCH)
            .map_err(|_| StorageError::ClockBeforeEpoch)?
            .as_secs();
        let stamp = format_run_stamp(unix_seconds);
        for attempt in 1..=MAX_RUN_NAME_ATTEMPTS {
            let name = if attempt == 1 {
                stamp.clone()
            } else {
                format!("{stamp}-{attempt}")
            };
            let candidate = self.runs_root.join(name);
            // create_dir (не all): «уже есть» — сигнал занятого имени, а не успех.
            match std::fs::create_dir(&candidate) {
                Ok(()) => return Ok(candidate),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(StorageError::CreateDir {
                        path: candidate,
                        source,
                    });
                }
            }
        }
        Err(StorageError::RunNamesExhausted {
            stamp,
            attempts: MAX_RUN_NAME_ATTEMPTS,
        })
    }
}

/// Путь папки приложения по выбору корня и окружению.
fn resolve_app_dir(root: &DataRoot, environment: &XdgEnvironment) -> Result<PathBuf, StorageError> {
    match root {
        DataRoot::Explicit(path) => Ok(path.clone()),
        DataRoot::Xdg => {
            // Спецификация XDG: относительный или пустой XDG_DATA_HOME игнорируется.
            let xdg_data_home = environment
                .xdg_data_home
                .as_ref()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute());
            if let Some(data_home) = xdg_data_home {
                return Ok(data_home.join(APP_DIR_NAME));
            }
            let home = environment
                .home
                .as_ref()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .ok_or(StorageError::NoDataHome)?;
            Ok(home.join(".local").join("share").join(APP_DIR_NAME))
        }
    }
}

fn create_dir_all(path: &Path) -> Result<(), StorageError> {
    std::fs::create_dir_all(path).map_err(|source| StorageError::CreateDir {
        path: path.to_owned(),
        source,
    })
}

/// Метка UTC `YYYYMMDDTHHMMSSZ` по секундам Unix-времени (чистая функция).
///
/// Дата из числа дней — алгоритм «civil from days» Говарда Хиннанта: считает по циклам
/// григорианского календаря в 400 лет, поэтому високосные годы (в том числе 2000 и 2100) верны.
pub fn format_run_stamp(unix_seconds: u64) -> String {
    const SECONDS_PER_DAY: u64 = 86_400;
    let days_since_epoch = unix_seconds / SECONDS_PER_DAY;
    let seconds_of_day = unix_seconds % SECONDS_PER_DAY;
    let (year, month, day) = civil_from_days(days_since_epoch);
    let (hour, minute, second) = (seconds_of_day / 3600, seconds_of_day % 3600 / 60, seconds_of_day % 60);
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// Число дней от 1970-01-01 → (год, месяц 1..=12, день 1..=31).
fn civil_from_days(days_since_epoch: u64) -> (u64, u64, u64) {
    // Сдвиг начала отсчёта на 0000-03-01: високосный день оказывается в конце «года».
    let shifted_days = days_since_epoch + 719_468;
    let era = shifted_days / 146_097;
    let day_of_era = shifted_days % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
