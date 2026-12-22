//! Что лежит в папке прогона, как пары файлов сопоставляются и как читается строка каждого вида файла.

use std::path::{Path, PathBuf};

use frame_journal::measured::{MEASURED_PLACEHOLDER, mask_measured};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::sums::{SCREEN_SUMS_FILE_NAME, ScreenSumLine, VIDEO_SUMS_FILE_NAME, VideoSumLine};
use crate::host::REPLAY_JOURNAL_NAME;

/// Чем заменяется путь папки прогона в строках: у двух прогонов он разный по построению.
const RUN_FOLDER_PLACEHOLDER: &str = "<прогон>";

/// Вид файла прогона: от него зависит, что в строке не сравнивать и где в ней номер кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FileClass {
    Journal,
    PlatformCalls,
    Replay,
    VideoSums,
    ScreenSums,
}

impl FileClass {
    fn of(name: &str) -> Self {
        match name {
            desktop_platform::run_journal::JOURNAL_FILE_NAME => Self::PlatformCalls,
            REPLAY_JOURNAL_NAME => Self::Replay,
            VIDEO_SUMS_FILE_NAME => Self::VideoSums,
            SCREEN_SUMS_FILE_NAME => Self::ScreenSums,
            _ => Self::Journal,
        }
    }
}

/// Папка прогона: имена её `*.jsonl` и написания её пути, которые могли попасть в строки.
pub(super) struct RunFolder {
    path: PathBuf,
    names: Vec<String>,
    spellings: Vec<String>,
}

impl RunFolder {
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("папка прогона {} не читается: {error}", path.display());
        let mut names = Vec::new();
        for entry in std::fs::read_dir(path).map_err(failed)? {
            let name = entry.map_err(failed)?.file_name();
            if let Some(name) = name.to_str()
                && name.ends_with(".jsonl")
            {
                names.push(name.to_owned());
            }
        }
        names.sort();
        let mut spellings: Vec<String> = [path.canonicalize().map_err(failed)?, path.to_path_buf()]
            .iter()
            .filter_map(|spelling| spelling.to_str().map(str::to_owned))
            .collect();
        // Длинное написание первым: короткое могло бы быть его частью.
        spellings.sort_by_key(|spelling| std::cmp::Reverse(spelling.len()));
        Ok(Self {
            path: path.to_path_buf(),
            names,
            spellings,
        })
    }

    pub(super) fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn journals(&self) -> Vec<&str> {
        self.names
            .iter()
            .map(String::as_str)
            .filter(|name| FileClass::of(name) == FileClass::Journal)
            .collect()
    }

    /// Приводит строку файла к сравнимому виду. Ошибка — строка битая.
    pub(super) fn read_line(&self, class: FileClass, text: &[u8]) -> Result<Value, String> {
        let mut line: Value = serde_json::from_slice(text).map_err(|error| error.to_string())?;
        if !line.is_object() {
            return Err("строка не является объектом JSON".to_owned());
        }
        match class {
            FileClass::Journal => mask_measured(&mut line),
            FileClass::PlatformCalls => self.hide_run_folder(&mut line),
            FileClass::Replay => {
                // Отставание подачи кадра меряется по настоящим часам ПК (`replay_camera::journal`).
                if line["kind"] == "frame"
                    && let Some(lag) = line.get_mut("lag_ms")
                {
                    *lag = Value::from(MEASURED_PLACEHOLDER);
                }
                self.hide_run_folder(&mut line);
            }
            FileClass::VideoSums => check_shape::<VideoSumLine>(&line)?,
            FileClass::ScreenSums => check_shape::<ScreenSumLine>(&line)?,
        }
        Ok(line)
    }

    fn hide_run_folder(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                for spelling in &self.spellings {
                    if text.contains(spelling.as_str()) {
                        *text = text.replace(spelling.as_str(), RUN_FOLDER_PLACEHOLDER);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.hide_run_folder(item)),
            Value::Object(fields) => fields.values_mut().for_each(|field| self.hide_run_folder(field)),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
}

fn check_shape<Shape: DeserializeOwned>(line: &Value) -> Result<(), String> {
    Shape::deserialize(line).map(drop).map_err(|error| error.to_string())
}

/// Пара файлов для сравнения; `None` — у этой стороны файла нет.
pub(super) struct FilePair {
    pub(super) class: FileClass,
    pub(super) left: Option<String>,
    pub(super) right: Option<String>,
}

impl FilePair {
    /// Имя пары в отчёте: у журналов сцены и видео имена содержат время и у прогонов различаются.
    pub(super) fn label(&self) -> String {
        match (&self.left, &self.right) {
            (Some(left), Some(right)) if left != right => format!("{left} ~ {right}"),
            (Some(name), _) | (None, Some(name)) => name.clone(),
            (None, None) => String::new(),
        }
    }
}

/// Сопоставляет файлы двух прогонов. Журналы — по порядку имён (имена содержат время, оно растёт), остальные — по
/// имени.
pub(super) fn pair_files(left: &RunFolder, right: &RunFolder) -> Result<Vec<FilePair>, String> {
    let (left_journals, right_journals) = (left.journals(), right.journals());
    for (folder, journals) in [(left, &left_journals), (right, &right_journals)] {
        if journals.is_empty() {
            return Err(format!("в папке {} нет журнала прогона", folder.path.display()));
        }
    }
    let journal_count = left_journals.len().max(right_journals.len());
    let mut pairs: Vec<FilePair> = (0..journal_count)
        .map(|index| FilePair {
            class: FileClass::Journal,
            left: left_journals.get(index).map(|name| (*name).to_owned()),
            right: right_journals.get(index).map(|name| (*name).to_owned()),
        })
        .collect();
    let has = |folder: &RunFolder, name: &str| folder.names.iter().any(|known| known == name);
    for name in [
        VIDEO_SUMS_FILE_NAME,
        SCREEN_SUMS_FILE_NAME,
        desktop_platform::run_journal::JOURNAL_FILE_NAME,
        REPLAY_JOURNAL_NAME,
    ] {
        let pair = FilePair {
            class: FileClass::of(name),
            left: has(left, name).then(|| name.to_owned()),
            right: has(right, name).then(|| name.to_owned()),
        };
        if pair.left.is_some() || pair.right.is_some() {
            pairs.push(pair);
        }
    }
    Ok(pairs)
}
