//! Файлы наборов настроек: список, сохранение, загрузка. Ввод-вывод отдельно от окна и состояния.
//!
//! Файл — это `SettingsSet::to_json()`. Имя файла вводит человек: оно очищается от путей, чтобы запись не
//! вышла из каталога наборов.

use std::fs;
use std::path::{Path, PathBuf};

use lab_stages::{SettingsError, SettingsSet, StageRegistry};

/// Расширение файла набора.
const SETTINGS_EXTENSION: &str = "json";

/// Ошибка работы с файлом набора.
#[derive(Debug, thiserror::Error)]
pub(super) enum SettingsFileError {
    /// Имя файла не годится.
    #[error("имя файла набора: {reason}")]
    BadName {
        /// Что не так.
        reason: &'static str,
    },
    /// Ошибка чтения или записи.
    #[error("файл {path}: {source}")]
    Io {
        /// Путь.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// Содержимое не годится как набор (в тексте названа стадия или ручка).
    #[error("файл {path}: {source}")]
    Settings {
        /// Путь.
        path: PathBuf,
        /// Причина.
        source: SettingsError,
    },
}

/// Имя файла из введённого текста: без пробелов по краям, без путей, с расширением `.json`.
pub(super) fn normalize_file_name(typed: &str) -> Result<String, SettingsFileError> {
    let name = typed.trim();
    if name.is_empty() {
        return Err(SettingsFileError::BadName {
            reason: "имя пустое"
        });
    }
    if name.contains(['/', '\\']) || name == "." || name == ".." || name.starts_with("..") {
        return Err(SettingsFileError::BadName {
            reason: "имя не должно содержать путь (/, \\, ..)",
        });
    }
    let suffix = format!(".{SETTINGS_EXTENSION}");
    Ok(if name.ends_with(&suffix) {
        name.to_owned()
    } else {
        format!("{name}{suffix}")
    })
}

/// Файлы наборов в каталоге, по алфавиту. Каталога ещё нет — список пуст (его создаст первое сохранение).
pub(super) fn list_settings_files(directory: &Path) -> Result<Vec<String>, SettingsFileError> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(SettingsFileError::Io {
                path: directory.to_owned(),
                source,
            });
        }
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| SettingsFileError::Io {
            path: directory.to_owned(),
            source,
        })?;
        let path = entry.path();
        let is_settings = path.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == SETTINGS_EXTENSION);
        if let (true, Some(name)) = (is_settings, path.file_name().and_then(|name| name.to_str())) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// Сохраняет набор в файл каталога (каталог создаётся, если его нет). Возвращает полный путь.
pub(super) fn save_settings(
    directory: &Path,
    typed_name: &str,
    settings: &SettingsSet,
) -> Result<PathBuf, SettingsFileError> {
    let path = directory.join(normalize_file_name(typed_name)?);
    let json = settings.to_json().map_err(|source| SettingsFileError::Settings {
        path: path.clone(),
        source,
    })?;
    fs::create_dir_all(directory).map_err(|source| SettingsFileError::Io {
        path: directory.to_owned(),
        source,
    })?;
    fs::write(&path, json).map_err(|source| SettingsFileError::Io {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// Читает набор из файла каталога и проверяет по реестру.
pub(super) fn load_settings(
    directory: &Path,
    typed_name: &str,
    registry: &StageRegistry,
) -> Result<SettingsSet, SettingsFileError> {
    let path = directory.join(normalize_file_name(typed_name)?);
    let text = fs::read_to_string(&path).map_err(|source| SettingsFileError::Io {
        path: path.clone(),
        source,
    })?;
    SettingsSet::from_json(&text, registry).map_err(|source| SettingsFileError::Settings { path, source })
}

#[cfg(test)]
mod tests {
    use lab_stages::{KnobId, StageActivity, StageId};

    use super::*;

    /// Уникальный каталог под временным; удаляется при выходе из области видимости.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!("isp-lab-ui-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn edited_set() -> SettingsSet {
        let registry = StageRegistry::builtin();
        let mut settings = SettingsSet::defaults(&registry);
        settings
            .set_activity(StageId("teaching_echo"), StageActivity::Enabled)
            .expect("стадия есть");
        settings
            .set_knob(StageId("teaching_echo"), KnobId("history_weight"), 0.75)
            .expect("значение верно");
        settings
    }

    #[test]
    fn names_are_normalized_and_paths_refused() {
        assert_eq!(normalize_file_name("  mine ").expect("имя верно"), "mine.json");
        assert_eq!(normalize_file_name("mine.json").expect("имя верно"), "mine.json");
        for bad in ["", "   ", "../x", "a/b", "a\\b", ".."] {
            assert!(
                matches!(normalize_file_name(bad), Err(SettingsFileError::BadName { .. })),
                "«{bad}» должно отказать"
            );
        }
    }

    #[test]
    fn saved_set_loads_back_equal_and_shows_in_the_listing() {
        let directory = TempDir::new("roundtrip");
        // Каталога ещё нет: список пуст, а не ошибка.
        assert_eq!(
            list_settings_files(&directory.0).expect("пустой список"),
            Vec::<String>::new()
        );
        let settings = edited_set();
        let path = save_settings(&directory.0, "echo test", &settings).expect("запись");
        assert_eq!(path, directory.0.join("echo test.json"));
        fs::write(directory.0.join("notes.txt"), "не набор").expect("запись постороннего файла");
        save_settings(&directory.0, "a", &settings).expect("запись");
        assert_eq!(
            list_settings_files(&directory.0).expect("список"),
            ["a.json", "echo test.json"]
        );
        let loaded = load_settings(&directory.0, "echo test", &StageRegistry::builtin()).expect("чтение");
        assert_eq!(loaded, settings);
    }

    #[test]
    fn broken_files_report_the_path_and_the_bad_stage() {
        let directory = TempDir::new("broken");
        fs::create_dir_all(&directory.0).expect("каталог");
        let registry = StageRegistry::builtin();
        let missing = load_settings(&directory.0, "absent", &registry).expect_err("файла нет");
        assert!(matches!(missing, SettingsFileError::Io { .. }));
        let json = edited_set()
            .to_json()
            .expect("json")
            .replace("teaching_echo", "mystery_stage");
        fs::write(directory.0.join("bad.json"), json).expect("запись");
        let bad = load_settings(&directory.0, "bad", &registry).expect_err("стадия неизвестна");
        let message = bad.to_string();
        assert!(
            message.contains("bad.json") && message.contains("mystery_stage"),
            "{message}"
        );
    }
}
