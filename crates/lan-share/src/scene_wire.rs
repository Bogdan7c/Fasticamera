//! JSON-формы ответов службы сцен (то, что видит ПК).

use serde::Serialize;

use crate::shelf::{ShelfFileEntry, ShelfScene, ShelfSceneState};

/// Тело `GET /v1/info`.
#[derive(Debug, Serialize)]
pub(crate) struct InfoBody<'a> {
    pub(crate) service: &'static str,
    pub(crate) protocol: u32,
    pub(crate) package: &'a str,
    pub(crate) device: &'a str,
    pub(crate) scene_files: &'static str,
}

/// Тело `GET /v1/scenes`.
#[derive(Debug, Serialize)]
pub(crate) struct ScenesBody {
    pub(crate) scenes: Vec<SceneBody>,
}

/// Одна сцена в списке.
#[derive(Debug, Serialize)]
pub(crate) struct SceneBody {
    id: String,
    state: SceneStateBody,
    files: Vec<FileBody>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum SceneStateBody {
    Closed,
    Unfinished,
    Recording,
}

#[derive(Debug, Serialize)]
struct FileBody {
    name: String,
    bytes: u64,
}

/// Тело ответа на удаление.
#[derive(Debug, Serialize)]
pub(crate) struct RemovedBody {
    pub(crate) removed_bytes: u64,
}

impl SceneBody {
    /// Сцена для ответа. У пишущейся сцены список файлов пуст, даже если полка что-то вернула:
    /// файлы, которые ещё дописываются, ПК качать не должен.
    pub(crate) fn from_shelf(scene: ShelfScene) -> Self {
        let (state, files) = match scene.state {
            ShelfSceneState::Closed => (SceneStateBody::Closed, scene.files),
            ShelfSceneState::Unfinished => (SceneStateBody::Unfinished, scene.files),
            ShelfSceneState::Recording => (SceneStateBody::Recording, Vec::new()),
        };
        Self {
            id: scene.id,
            state,
            files: files.into_iter().map(FileBody::from_entry).collect(),
        }
    }
}

impl FileBody {
    fn from_entry(entry: ShelfFileEntry) -> Self {
        Self {
            name: entry.name,
            bytes: entry.bytes,
        }
    }
}
