//! Каталог сцен на накопителе телефона: создание каталога сцены, пометка «пишется сейчас» и очистка закрытых сцен.
//!
//! # Инварианты
//! * Пишущуюся сейчас сцену очистка не трогает никогда: пометку держит [`ActiveScene`], она снимается в `Drop`.
//! * Очистка удаляет только ЗАКРЫТЫЕ сцены (манифест с исходом `ended`). Оборванную сцену (приложение убили,
//!   питание) она не удаляет: это самое ценное, что остаётся после сбоя, решает человек (жёсткое правило P9/забора).
//! * Тяжёлое удаление идёт на отдельном потоке: на потоке рендера и службы видео гигабайты не стираются.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use raw_series::scene::{SceneCompletion, SceneId, SceneReader};
use thiserror::Error;

const LOG_TARGET: &str = "fasticamera::scene_recording";
const CLEAR_THREAD_NAME: &str = "fasticamera-scene-clear";

/// Каталог сцены создать не удалось.
#[derive(Debug, Error)]
pub enum CatalogError {
    #[error("каталог сцен {path} не создан: {source}")]
    Root {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("каталог сцены {path} не создан: {source}")]
    SceneDirectory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Состояние каталога, общее для службы сцены и очистки.
#[derive(Debug, Default)]
struct CatalogState {
    /// Сцена, которая пишется сейчас.
    active: Option<SceneId>,
    /// Сцены, которые стирает очистка (чтобы вторая очистка их не трогала).
    being_removed: BTreeSet<String>,
}

/// Каталог сцен. Клон делит состояние.
#[derive(Debug, Clone)]
pub struct SceneCatalog {
    root: Arc<PathBuf>,
    state: Arc<Mutex<CatalogState>>,
}

impl SceneCatalog {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root: Arc::new(root),
            state: Arc::new(Mutex::new(CatalogState::default())),
        }
    }

    /// Корень каталога сцен (по нему читается свободное место).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Свободное имя сцены: `base`, а если каталог с таким именем уже есть — `base-2`, `base-3`…
    pub fn unused_scene_id(&self, base: &str) -> Result<SceneId, raw_series::scene::InvalidSceneId> {
        let mut candidate = base.to_owned();
        let mut suffix = 2_u32;
        while self.root.join(&candidate).exists() {
            candidate = format!("{base}-{suffix}");
            suffix += 1;
        }
        SceneId::new(candidate)
    }

    /// Создаёт каталог сцены (корень — при первом разе) и помечает сцену идущей. Каталог обязан быть новым:
    /// существующий каталог — не повод писать в него вторую сцену.
    pub fn open_scene(&self, scene_id: SceneId) -> Result<ActiveScene, CatalogError> {
        fs::create_dir_all(self.root.as_path()).map_err(|source| CatalogError::Root {
            path: self.root.as_ref().clone(),
            source,
        })?;
        let directory = self.root.join(scene_id.as_str());
        fs::create_dir(&directory).map_err(|source| CatalogError::SceneDirectory {
            path: directory.clone(),
            source,
        })?;
        self.lock_state().active = Some(scene_id.clone());
        Ok(ActiveScene {
            catalog: self.clone(),
            scene_id,
            directory,
        })
    }

    /// Ручка очистки закрытых сцен.
    pub fn cleaner(&self) -> SceneCleaner {
        SceneCleaner { catalog: self.clone() }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CatalogState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Сцена, которая пишется сейчас. Пока жива, очистка её не трогает.
#[derive(Debug)]
pub struct ActiveScene {
    catalog: SceneCatalog,
    scene_id: SceneId,
    directory: PathBuf,
}

impl ActiveScene {
    pub fn scene_id(&self) -> &SceneId {
        &self.scene_id
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Стирает каталог сцены, которая не началась (откат старта). Закрытую или идущую сцену так не стирают.
    pub fn remove_unstarted_directory(&self) -> io::Result<()> {
        fs::remove_dir_all(&self.directory)
    }
}

impl Drop for ActiveScene {
    fn drop(&mut self) {
        let mut state = self.catalog.lock_state();
        if state.active.as_ref() == Some(&self.scene_id) {
            state.active = None;
        }
    }
}

/// Что сделала очистка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClearScenesOutcome {
    /// Сколько закрытых сцен удалено.
    pub removed_scenes: u64,
    /// Сколько байт освобождено.
    pub removed_bytes: u64,
    /// Пишущаяся сейчас сцена осталась нетронутой.
    pub kept_active_scene: bool,
    /// Сколько каталогов остались, потому что сцена не закрыта (оборвана) или манифест не читается.
    pub kept_unfinished: u64,
    /// Сколько сцен удалить не удалось (остаются на диске).
    pub failed: u64,
}

/// Очистка закрытых сцен.
#[derive(Debug, Clone)]
pub struct SceneCleaner {
    catalog: SceneCatalog,
}

impl SceneCleaner {
    /// Просит удалить закрытые сцены на отдельном потоке и сразу возвращается. Итог — в логе.
    pub fn clear_in_background(&self) {
        let cleaner = self.clone();
        let spawned = thread::Builder::new()
            .name(CLEAR_THREAD_NAME.to_owned())
            .spawn(move || {
                let outcome = cleaner.clear_closed();
                tracing::info!(target: LOG_TARGET, ?outcome, "очистка сцен закончена");
            });
        if let Err(error) = spawned {
            tracing::error!(target: LOG_TARGET, %error, "поток очистки сцен не запустился: сцены не тронуты");
        }
    }

    /// Удаляет закрытые сцены на этом потоке. Пишущаяся сейчас и оборванные остаются.
    pub fn clear_closed(&self) -> ClearScenesOutcome {
        let mut outcome = ClearScenesOutcome::default();
        let entries = match fs::read_dir(self.catalog.root()) {
            Ok(entries) => entries,
            // Каталога ещё нет: сцен не снимали, удалять нечего.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return outcome,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "каталог сцен не прочитан: очистка не сделана");
                outcome.failed += 1;
                return outcome;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            self.consider(&path, &mut outcome);
        }
        outcome
    }

    /// Решает судьбу одного каталога: удалить, оставить (идёт, не закрыт) или зафиксировать сбой.
    fn consider(&self, path: &Path, outcome: &mut ClearScenesOutcome) {
        let Some(name) = path.file_name().map(|name| name.to_string_lossy().into_owned()) else {
            return;
        };
        {
            let mut state = self.catalog.lock_state();
            if state.active.as_ref().is_some_and(|active| active.as_str() == name) {
                outcome.kept_active_scene = true;
                return;
            }
            if !is_closed_scene(path) {
                outcome.kept_unfinished += 1;
                return;
            }
            if !state.being_removed.insert(name.clone()) {
                return;
            }
        }
        let bytes = directory_bytes(path);
        match fs::remove_dir_all(path) {
            Ok(()) => {
                outcome.removed_scenes += 1;
                outcome.removed_bytes += bytes;
            }
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, scene = %name, "сцена не удалена");
                outcome.failed += 1;
            }
        }
        self.catalog.lock_state().being_removed.remove(&name);
    }
}

/// Закрыта ли сцена: каталог читается как сцена формата v2 и у неё названа причина конца. Оборванная сцена, серия
/// старого формата и всё нечитаемое — НЕ закрыты: приложение их не трогает (решение P9).
fn is_closed_scene(directory: &Path) -> bool {
    match SceneReader::open(directory) {
        Ok(reader) => matches!(reader.completion(), SceneCompletion::Ended { .. }),
        Err(error) => {
            tracing::info!(target: LOG_TARGET, %error, directory = %directory.display(), "каталог не читается как сцена: не трогаю");
            false
        }
    }
}

/// Сумма размеров файлов каталога (для отчёта о том, сколько освобождено); нечитаемое считается нулём.
fn directory_bytes(directory: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(directory) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(metadata) if metadata.is_dir() => directory_bytes(&entry.path()),
            Ok(metadata) => metadata.len(),
            Err(_) => 0,
        })
        .sum()
}
