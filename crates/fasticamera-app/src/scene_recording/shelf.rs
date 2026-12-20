//! Полка сцен для раздачи по сети: `SceneCatalog` как реализация порта `lan_share::SceneShelf` (sim-04b).
//!
//! Сервер раздачи не знает ни путей, ни форматов: он спрашивает полку, что лежит, как открыть файл и можно ли
//! удалить сцену. Все решения принимает каталог, потому что только он знает, какая сцена пишется сейчас.
//!
//! # Инварианты
//! * Каталог сцен плоский: сцена — каталог с номером [`SceneId`] прямо в корне, файл — обычный файл прямо в сцене.
//!   Имя файла — одно безопасное имя без разделителей; ссылки и вложенные каталоги не отдаются и не открываются.
//! * Пишущаяся сцена: в списке есть, файлов нет, открыть файл нельзя ([`OpenFileError::Recording`]), удалить нельзя.
//! * Оборванная и нечитаемая сцена: файлы отдаются (это самое ценное после сбоя), по сети не удаляется никогда.
//! * Удаление — то же правило, что у «Clear Scenes» ([`SceneCatalog::remove_closed_scene`]); здесь оно лишь
//!   переводится в ответы порта. Гигабайты не читаются и не стираются под замком каталога: съёмка не ждёт раздачу.
//! * [`SceneShelf::readiness`] — `WaitingForRecording`, пока жива пометка [`ActiveScene`](super::ActiveScene).

use std::fs;
use std::io;
use std::path::Path;

use lan_share::{
    OpenFileError, RemoveSceneError, RemovedScene, SceneShelf, ShelfError, ShelfFile, ShelfFileEntry, ShelfReadiness,
    ShelfScene, ShelfSceneState,
};
use raw_series::scene::SceneId;

use super::catalog::{SceneCatalog, SceneRemoval, is_closed_scene};

const LOG_TARGET: &str = "fasticamera::scene_recording";

/// Предел длины имени файла: как у файловых систем телефона (ext4, f2fs, FAT с длинными именами).
const MAX_FILE_NAME_BYTES: usize = 255;

impl SceneShelf for SceneCatalog {
    fn scenes(&self) -> Result<Vec<ShelfScene>, ShelfError> {
        let entries = match fs::read_dir(self.root()) {
            Ok(entries) => entries,
            // Корня ещё нет: сцен не снимали, полка пуста (это не сбой).
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(ShelfError::Storage(error)),
        };
        let mut scenes = Vec::new();
        for entry in entries {
            let entry = entry.map_err(ShelfError::Storage)?;
            // Только каталоги (ссылка на каталог сюда не попадает: `file_type` её не разворачивает).
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            // Имя, которое не годится как номер сцены, не наше и клиенту недоступно: его не показываем.
            let Some(scene_id) = entry.file_name().to_str().and_then(|name| SceneId::new(name).ok()) else {
                continue;
            };
            if let Some(scene) = self.shelf_scene(&scene_id, &entry.path()) {
                scenes.push(scene);
            }
        }
        scenes.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(scenes)
    }

    fn open_file(&self, scene: &str, file: &str) -> Result<ShelfFile, OpenFileError> {
        let scene_id = SceneId::new(scene).map_err(|_| OpenFileError::InvalidName)?;
        if !is_plain_file_name(file) {
            return Err(OpenFileError::InvalidName);
        }
        if self.is_active(&scene_id) {
            return Err(OpenFileError::Recording);
        }
        if self.is_being_removed(&scene_id) {
            return Err(OpenFileError::BeingRemoved);
        }
        let scene_directory = self.root().join(scene_id.as_str());
        let path = scene_directory.join(file);
        let opened = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => fs::File::open(&path),
            // Каталог, ссылка и прочее — не файл сцены.
            Ok(_) => return Err(OpenFileError::FileAbsent),
            Err(error) => Err(error),
        };
        match opened.and_then(|handle| handle.metadata().map(|metadata| (handle, metadata.len()))) {
            Ok((handle, bytes)) => Ok(ShelfFile { file: handle, bytes }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Файла нет. Если сцену стирают прямо сейчас, это «уже удаляется», а не «нет файла».
                if self.is_being_removed(&scene_id) {
                    Err(OpenFileError::BeingRemoved)
                } else if directory_exists(&scene_directory) {
                    Err(OpenFileError::FileAbsent)
                } else {
                    Err(OpenFileError::SceneAbsent)
                }
            }
            Err(error) => Err(OpenFileError::Storage(error)),
        }
    }

    fn remove_scene(&self, scene: &str) -> Result<RemovedScene, RemoveSceneError> {
        let scene_id = SceneId::new(scene).map_err(|_| RemoveSceneError::InvalidName)?;
        match self.remove_closed_scene(&scene_id) {
            SceneRemoval::Removed { bytes } => Ok(RemovedScene { bytes }),
            SceneRemoval::Absent => Err(RemoveSceneError::Absent),
            SceneRemoval::Active => Err(RemoveSceneError::Recording),
            SceneRemoval::NotClosed => Err(RemoveSceneError::Unfinished),
            SceneRemoval::BeingRemoved => Err(RemoveSceneError::BeingRemoved),
            SceneRemoval::Failed(error) => Err(RemoveSceneError::Storage(error)),
        }
    }

    fn readiness(&self) -> ShelfReadiness {
        if self.has_active_scene() {
            ShelfReadiness::WaitingForRecording
        } else {
            ShelfReadiness::Ready
        }
    }
}

impl SceneCatalog {
    /// Описание одной сцены для списка; `None` — сцену не показываем (её стирают, или она исчезла по дороге).
    fn shelf_scene(&self, scene_id: &SceneId, directory: &Path) -> Option<ShelfScene> {
        if self.is_being_removed(scene_id) {
            return None;
        }
        let id = scene_id.as_str().to_owned();
        if self.is_active(scene_id) {
            return Some(ShelfScene {
                id,
                state: ShelfSceneState::Recording,
                files: Vec::new(),
            });
        }
        let files = match scene_files(directory) {
            Ok(files) => files,
            // Каталог пропал между чтением корня и чтением сцены (стёрт): в списке его нет.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => {
                // Одна нечитаемая сцена не должна прятать остальные: она в списке как неоконченная, без файлов.
                tracing::warn!(target: LOG_TARGET, %error, scene = %id, "файлы сцены не прочитаны: показываю без файлов");
                return Some(ShelfScene {
                    id,
                    state: ShelfSceneState::Unfinished,
                    files: Vec::new(),
                });
            }
        };
        let state = if is_closed_scene(directory) {
            ShelfSceneState::Closed
        } else {
            ShelfSceneState::Unfinished
        };
        Some(ShelfScene { id, state, files })
    }
}

/// Обычные файлы сцены (имя и размер) по порядку имён.
fn scene_files(directory: &Path) -> io::Result<Vec<ShelfFileEntry>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_plain_file_name(&name) {
            continue;
        }
        files.push(ShelfFileEntry {
            name,
            bytes: entry.metadata()?.len(),
        });
    }
    files.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(files)
}

fn directory_exists(directory: &Path) -> bool {
    fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.is_dir())
}

/// Годится ли имя как имя файла сцены: одно имя без разделителей и управляющих символов, не `.` и не `..`.
fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_FILE_NAME_BYTES
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|symbol| matches!(symbol, '/' | '\\') || symbol.is_control())
}

#[cfg(test)]
#[path = "shelf_tests.rs"]
mod tests;
