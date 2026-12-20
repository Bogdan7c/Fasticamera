//! Фальшивая полка сцен: настоящие файлы во временном каталоге, управляемые состояния и ошибки.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use lan_share::{
    OpenFileError, RemoveSceneError, RemovedScene, SceneShelf, ShelfError, ShelfFile, ShelfFileEntry, ShelfReadiness,
    ShelfScene, ShelfSceneState,
};

use super::ScratchDir;

/// Что полка ответит на удаление сцены.
#[derive(Debug, Clone, Copy)]
pub enum RemoveOutcome {
    Removed(u64),
    InvalidName,
    Absent,
    Recording,
    Unfinished,
    BeingRemoved,
    Storage,
}

/// Принудительная ошибка открытия файла (сверх естественных).
#[derive(Debug, Clone, Copy)]
pub enum ForcedOpenError {
    BeingRemoved,
    Storage,
}

struct FakeScene {
    state: ShelfSceneState,
    files: Vec<(String, u64)>,
}

pub struct FakeShelf {
    directory: ScratchDir,
    scenes: Mutex<BTreeMap<String, FakeScene>>,
    waiting_for_recording: AtomicBool,
    remove_outcomes: Mutex<HashMap<String, RemoveOutcome>>,
    remove_calls: Mutex<Vec<String>>,
    open_calls: Mutex<Vec<(String, String)>>,
    rejected_names: Mutex<HashSet<String>>,
    forced_open_error: Mutex<Option<ForcedOpenError>>,
}

impl FakeShelf {
    pub fn new() -> Self {
        Self {
            directory: ScratchDir::new(),
            scenes: Mutex::new(BTreeMap::new()),
            waiting_for_recording: AtomicBool::new(false),
            remove_outcomes: Mutex::new(HashMap::new()),
            remove_calls: Mutex::new(Vec::new()),
            open_calls: Mutex::new(Vec::new()),
            rejected_names: Mutex::new(HashSet::new()),
            forced_open_error: Mutex::new(None),
        }
    }

    fn file_path(&self, scene: &str, name: &str) -> PathBuf {
        self.directory.path().join(scene).join(name)
    }

    /// Добавляет сцену с файлами из памяти.
    pub fn add_scene(&self, id: &str, state: ShelfSceneState, files: &[(&str, Vec<u8>)]) {
        std::fs::create_dir_all(self.directory.path().join(id)).expect("каталог сцены");
        let mut entries = Vec::new();
        for (name, content) in files {
            std::fs::write(self.file_path(id, name), content).expect("файл сцены");
            entries.push(((*name).to_string(), content.len() as u64));
        }
        self.scenes
            .lock()
            .expect("замок")
            .insert(id.to_string(), FakeScene { state, files: entries });
    }

    /// Добавляет закрытую сцену с одним огромным разреженным файлом: больше любых буферов сокета.
    /// В конец пишется метка, чтобы узнать, дошёл ли файл до конца.
    pub fn add_sparse_scene(&self, id: &str, name: &str, length: u64, tail_marker: &[u8]) {
        std::fs::create_dir_all(self.directory.path().join(id)).expect("каталог сцены");
        let file = File::create(self.file_path(id, name)).expect("файл сцены");
        file.set_len(length).expect("разреженная длина");
        {
            use std::os::unix::fs::FileExt;
            file.write_all_at(tail_marker, length - tail_marker.len() as u64)
                .expect("метка в конце");
        }
        self.scenes.lock().expect("замок").insert(
            id.to_string(),
            FakeScene {
                state: ShelfSceneState::Closed,
                files: vec![(name.to_string(), length)],
            },
        );
    }

    /// Включает и выключает заслонку «идёт съёмка».
    pub fn set_waiting_for_recording(&self, waiting: bool) {
        self.waiting_for_recording.store(waiting, Ordering::SeqCst);
    }

    pub fn set_remove_outcome(&self, scene: &str, outcome: RemoveOutcome) {
        self.remove_outcomes
            .lock()
            .expect("замок")
            .insert(scene.to_string(), outcome);
    }

    /// Имена, которые полка сочтёт недопустимыми по своим правилам.
    pub fn reject_name(&self, name: &str) {
        self.rejected_names.lock().expect("замок").insert(name.to_string());
    }

    pub fn force_open_error(&self, error: ForcedOpenError) {
        *self.forced_open_error.lock().expect("замок") = Some(error);
    }

    /// Какие сцены просили удалить (в порядке вызовов).
    pub fn remove_calls(&self) -> Vec<String> {
        self.remove_calls.lock().expect("замок").clone()
    }

    /// Какие файлы просили открыть (сцена, файл) — ровно в том виде, что дошёл до полки.
    pub fn open_calls(&self) -> Vec<(String, String)> {
        self.open_calls.lock().expect("замок").clone()
    }
}

impl SceneShelf for FakeShelf {
    fn scenes(&self) -> Result<Vec<ShelfScene>, ShelfError> {
        let scenes = self.scenes.lock().expect("замок");
        // Порядок намеренно обратный: служба обязана отсортировать сама.
        Ok(scenes
            .iter()
            .rev()
            .map(|(id, scene)| ShelfScene {
                id: id.clone(),
                state: scene.state,
                files: scene
                    .files
                    .iter()
                    .map(|(name, bytes)| ShelfFileEntry {
                        name: name.clone(),
                        bytes: *bytes,
                    })
                    .collect(),
            })
            .collect())
    }

    fn open_file(&self, scene: &str, file: &str) -> Result<ShelfFile, OpenFileError> {
        self.open_calls
            .lock()
            .expect("замок")
            .push((scene.to_string(), file.to_string()));
        let rejected = self.rejected_names.lock().expect("замок");
        if rejected.contains(scene) || rejected.contains(file) {
            return Err(OpenFileError::InvalidName);
        }
        drop(rejected);
        match *self.forced_open_error.lock().expect("замок") {
            Some(ForcedOpenError::BeingRemoved) => return Err(OpenFileError::BeingRemoved),
            Some(ForcedOpenError::Storage) => {
                return Err(OpenFileError::Storage(io::Error::other("тестовый сбой диска")));
            }
            None => {}
        }
        let scenes = self.scenes.lock().expect("замок");
        let Some(found) = scenes.get(scene) else {
            return Err(OpenFileError::SceneAbsent);
        };
        if found.state == ShelfSceneState::Recording {
            return Err(OpenFileError::Recording);
        }
        let Some((_, bytes)) = found.files.iter().find(|(name, _)| name == file) else {
            return Err(OpenFileError::FileAbsent);
        };
        let opened = File::open(self.file_path(scene, file)).map_err(OpenFileError::Storage)?;
        Ok(ShelfFile {
            file: opened,
            bytes: *bytes,
        })
    }

    fn remove_scene(&self, scene: &str) -> Result<RemovedScene, RemoveSceneError> {
        self.remove_calls.lock().expect("замок").push(scene.to_string());
        let outcome = self
            .remove_outcomes
            .lock()
            .expect("замок")
            .get(scene)
            .copied()
            .unwrap_or(RemoveOutcome::Absent);
        match outcome {
            RemoveOutcome::Removed(bytes) => Ok(RemovedScene { bytes }),
            RemoveOutcome::InvalidName => Err(RemoveSceneError::InvalidName),
            RemoveOutcome::Absent => Err(RemoveSceneError::Absent),
            RemoveOutcome::Recording => Err(RemoveSceneError::Recording),
            RemoveOutcome::Unfinished => Err(RemoveSceneError::Unfinished),
            RemoveOutcome::BeingRemoved => Err(RemoveSceneError::BeingRemoved),
            RemoveOutcome::Storage => Err(RemoveSceneError::Storage(io::Error::other("тестовый сбой диска"))),
        }
    }

    fn readiness(&self) -> ShelfReadiness {
        if self.waiting_for_recording.load(Ordering::SeqCst) {
            ShelfReadiness::WaitingForRecording
        } else {
            ShelfReadiness::Ready
        }
    }
}
