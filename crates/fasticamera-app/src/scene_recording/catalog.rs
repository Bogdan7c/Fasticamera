//! Каталог сцен на накопителе телефона: создание каталога сцены, пометка «пишется сейчас», очистка закрытых сцен и
//! удаление одной закрытой сцены (общее правило очистки и раздачи по сети).
//!
//! # Инварианты
//! * Правило «удалить одну закрытую сцену» ОДНО: [`SceneCatalog::remove_closed_scene`]. Им пользуются и «Clear Scenes»
//!   (`SceneCleaner`), и раздача по сети (`shelf.rs`): второго места, где решается «можно ли стереть», нет.
//! * Замок состояния держится только на проверку и пометку: чтение манифеста, подсчёт байт и удаление идут БЕЗ замка,
//!   поэтому старт съёмки (`open_scene`) не ждёт ни раздачу, ни очистку.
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
        // Пометка «пишется» ставится ДО создания каталога: иначе между `create_dir` и пометкой раздача увидела бы
        // новый каталог «оборванной сценой» и могла бы начать отдавать файлы, которые уже пишутся.
        self.lock_state().active = Some(scene_id.clone());
        if let Err(source) = fs::create_dir(&directory) {
            let mut state = self.lock_state();
            if state.active.as_ref() == Some(&scene_id) {
                state.active = None;
            }
            return Err(CatalogError::SceneDirectory {
                path: directory.clone(),
                source,
            });
        }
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

    /// Пишется ли сейчас сцена с этим номером.
    pub(crate) fn is_active(&self, scene: &SceneId) -> bool {
        self.lock_state().active.as_ref() == Some(scene)
    }

    /// Стирает ли эту сцену кто-то прямо сейчас (очистка или запрос по сети).
    pub(crate) fn is_being_removed(&self, scene: &SceneId) -> bool {
        self.lock_state().being_removed.contains(scene.as_str())
    }

    /// Пишется ли какая-нибудь сцена сейчас: пока да, раздача файлов ждёт (съёмка главнее).
    pub(crate) fn has_active_scene(&self) -> bool {
        self.lock_state().active.is_some()
    }

    /// Удаляет ОДНУ сцену, если она закрыта. Единственное правило удаления: «Clear Scenes» и раздача по сети зовут его.
    ///
    /// Порядок: под замком только «пишется ли» и пометка «стирается» (вторая просьба на ту же сцену получает
    /// [`SceneRemoval::BeingRemoved`], а не ложный сбой); чтение манифеста, подсчёт байт и удаление — без замка.
    pub(crate) fn remove_closed_scene(&self, scene: &SceneId) -> SceneRemoval {
        {
            let mut state = self.lock_state();
            if state.active.as_ref() == Some(scene) {
                return SceneRemoval::Active;
            }
            if !state.being_removed.insert(scene.as_str().to_owned()) {
                return SceneRemoval::BeingRemoved;
            }
        }
        let outcome = self.remove_reserved(scene);
        self.lock_state().being_removed.remove(scene.as_str());
        outcome
    }

    /// Удаление сцены, на которую уже поставлена пометка «стирается» (замок не держим).
    fn remove_reserved(&self, scene: &SceneId) -> SceneRemoval {
        let directory = self.root.join(scene.as_str());
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.is_dir() => {}
            // Нет каталога, или это не каталог (файл, ссылка): сцены с таким именем нет.
            Ok(_) => return SceneRemoval::Absent,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return SceneRemoval::Absent,
            Err(error) => return SceneRemoval::Failed(error),
        }
        if !is_closed_scene(&directory) {
            return SceneRemoval::NotClosed;
        }
        let bytes = directory_bytes(&directory);
        match fs::remove_dir_all(&directory) {
            Ok(()) => SceneRemoval::Removed { bytes },
            // Каталог пропал между проверкой и удалением (убрали снаружи): сцены больше нет, это не сбой.
            Err(error) if error.kind() == io::ErrorKind::NotFound => SceneRemoval::Absent,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, scene = %scene.as_str(), "сцена не удалена");
                SceneRemoval::Failed(error)
            }
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CatalogState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Чем кончилась просьба удалить одну сцену ([`SceneCatalog::remove_closed_scene`]). Исходы различимы: вызывающему
/// важно, что «пишется», что «не закрыта», что «уже стирается», а что «сбой накопителя».
#[derive(Debug)]
pub(crate) enum SceneRemoval {
    /// Сцена закрыта и стёрта; освобождено столько байт.
    Removed { bytes: u64 },
    /// Такой сцены нет (или стёрта только что: удалять нечего).
    Absent,
    /// Сцена пишется прямо сейчас: не трогаем.
    Active,
    /// Сцена не закрыта (оборвана) или не читается как сцена: не трогаем, решает человек.
    NotClosed,
    /// Эту сцену уже стирает другая просьба.
    BeingRemoved,
    /// Сбой накопителя; сцена могла остаться на диске.
    Failed(io::Error),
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

    /// Решает судьбу одного каталога: удалить, оставить (идёт, не закрыт) или зафиксировать сбой. Решение — общее
    /// правило каталога, здесь только счёт для отчёта очистки.
    fn consider(&self, path: &Path, outcome: &mut ClearScenesOutcome) {
        let Some(name) = path.file_name().map(|name| name.to_string_lossy().into_owned()) else {
            return;
        };
        // Каталог с чужим именем (не номер сцены) — не наш: оставляем, как нечитаемый.
        let Ok(scene) = SceneId::new(name) else {
            outcome.kept_unfinished += 1;
            return;
        };
        match self.catalog.remove_closed_scene(&scene) {
            SceneRemoval::Removed { bytes } => {
                outcome.removed_scenes += 1;
                outcome.removed_bytes += bytes;
            }
            SceneRemoval::Active => outcome.kept_active_scene = true,
            SceneRemoval::NotClosed => outcome.kept_unfinished += 1,
            // Уже стирается другой просьбой или исчезла сама: считать нечего.
            SceneRemoval::BeingRemoved | SceneRemoval::Absent => {}
            SceneRemoval::Failed(_) => outcome.failed += 1,
        }
    }
}

/// Закрыта ли сцена: каталог читается как сцена формата v2 и у неё названа причина конца. Оборванная сцена, серия
/// старого формата и всё нечитаемое — НЕ закрыты: приложение их не трогает (решение P9).
pub(super) fn is_closed_scene(directory: &Path) -> bool {
    match SceneReader::open(directory) {
        Ok(reader) => matches!(reader.completion(), SceneCompletion::Ended { .. }),
        Err(error) => {
            tracing::info!(target: LOG_TARGET, %error, directory = %directory.display(), "каталог не читается как сцена: не трогаю");
            false
        }
    }
}

/// Сумма размеров файлов каталога (для отчёта о том, сколько освобождено); нечитаемое считается нулём.
pub(super) fn directory_bytes(directory: &Path) -> u64 {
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
