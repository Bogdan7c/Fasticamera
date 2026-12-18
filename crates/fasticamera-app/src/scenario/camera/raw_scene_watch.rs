//! Наблюдатель за каталогом сцен: какая сцена появилась за прогон (sim-04).
//!
//! Сценарий не знает имени сцены заранее: его выбирает служба сцены в момент нажатия `Record`. Поэтому каталог
//! сравнивается ДО нажатия и ПОСЛЕ: новая папка — это сцена, снятая этим прогоном. Две и больше новых папок — не
//! «выбрать любую», а ошибка: чужую сцену сценарий не имеет права ни назвать своей, ни (скриптом) удалить.
//!
//! Наблюдатель только читает список имён: открыть и разобрать сцену — дело `raw_scene_findings`.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

/// Сцена, появившаяся в каталоге за прогон.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewScene {
    /// Имя каталога сцены (оно же номер сцены).
    pub name: String,
    /// Полный путь каталога на накопителе телефона.
    pub directory: PathBuf,
}

/// Что изменилось в каталоге с момента «до».
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewScenes {
    /// Новых каталогов нет.
    None,
    /// Ровно один новый каталог: это сцена прогона.
    One(NewScene),
    /// Новых каталогов несколько: какая из них наша, сказать нельзя.
    Several(Vec<String>),
}

/// Каталог сцен прочитать не удалось.
#[derive(Debug, thiserror::Error)]
#[error("каталог сцен {path} не читается: {source}")]
pub struct WatchError {
    path: PathBuf,
    #[source]
    source: io::Error,
}

/// Наблюдатель: корень каталога и имена, которые были в нём «до».
#[derive(Debug, Clone)]
pub struct SceneDirectoryWatch {
    root: PathBuf,
    before: BTreeSet<String>,
}

impl SceneDirectoryWatch {
    /// Запоминает, какие сцены лежат в каталоге сейчас. Каталога может не быть (его создаёт первая сцена): это
    /// пустой список, а не ошибка.
    pub fn begin(root: &Path) -> Result<Self, WatchError> {
        Ok(Self {
            root: root.to_owned(),
            before: directory_names(root)?,
        })
    }

    /// Что появилось в каталоге с момента [`Self::begin`].
    pub fn new_scenes(&self) -> Result<NewScenes, WatchError> {
        let mut added: Vec<String> = directory_names(&self.root)?
            .into_iter()
            .filter(|name| !self.before.contains(name))
            .collect();
        Ok(match added.len() {
            0 => NewScenes::None,
            1 => {
                let name = added.remove(0);
                NewScenes::One(NewScene {
                    directory: self.root.join(&name),
                    name,
                })
            }
            _ => NewScenes::Several(added),
        })
    }
}

/// Имена подкаталогов `root`; отсутствующий корень — пусто. Файлы в корне (чужие) не считаются сценами.
fn directory_names(root: &Path) -> Result<BTreeSet<String>, WatchError> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(source) => {
            return Err(WatchError {
                path: root.to_owned(),
                source,
            });
        }
    };
    let mut names = BTreeSet::new();
    for entry in entries {
        let entry = entry.map_err(|source| WatchError {
            path: root.to_owned(),
            source,
        })?;
        let is_directory = entry
            .file_type()
            .map_err(|source| WatchError {
                path: entry.path(),
                source,
            })?
            .is_dir();
        if is_directory {
            // Имя не в UTF-8 в каталог сцен попасть не может (номер сцены — ASCII); такую папку пропускаем:
            // чужая, наша быть не может.
            if let Some(name) = entry.file_name().to_str() {
                names.insert(name.to_owned());
            }
        }
    }
    Ok(names)
}

#[cfg(test)]
#[path = "raw_scene_watch_tests.rs"]
mod tests;
