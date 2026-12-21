//! Библиотека сцен: что лежит в папке записей, быстро и без чтения кадров.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use camera_contract::geometry::PixelSize;
use camera_contract::ids::CameraId;
use scene_inputs::{SceneClosure, SceneOutline, SceneStream};

use crate::timeline::SceneName;

/// Что снято в сцене.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneCard {
    pub name: SceneName,
    /// Камеры обоих потоков.
    pub cameras: BTreeSet<CameraId>,
    /// Частоты кадров отрезков, к/с.
    pub frame_rates: BTreeSet<u32>,
    /// Размеры буфера отрезков.
    pub sizes: Vec<PixelSize>,
    /// Длительность кадров основного потока; паузы и смены камеры не входят.
    pub duration: Duration,
    /// Кадры обоих потоков.
    pub frames: u64,
    pub closure: SceneClosure,
    pub has_secondary: bool,
    pub has_audio: bool,
}

/// Строка списка: сцена или папка, которая сценой не читается.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryEntry {
    pub directory: PathBuf,
    /// `Err` — причина, по которой сцену открыть нельзя.
    pub scene: Result<SceneCard, String>,
}

/// Перечисляет подпапки `root` по имени. Битая сцена остаётся в списке со своей причиной.
pub fn list_scenes(root: &Path) -> std::io::Result<Vec<LibraryEntry>> {
    let mut directories = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let path = entry?.path();
        if path.is_dir() {
            directories.push(path);
        }
    }
    directories.sort();
    Ok(directories
        .into_iter()
        .map(|directory| LibraryEntry {
            scene: card_of(&directory),
            directory,
        })
        .collect())
}

fn card_of(directory: &Path) -> Result<SceneCard, String> {
    let outline = SceneOutline::read(directory).map_err(|error| error.to_string())?;
    let mut card = SceneCard {
        name: SceneName(outline.brief.scene_id.as_str().into()),
        cameras: BTreeSet::new(),
        frame_rates: BTreeSet::new(),
        sizes: Vec::new(),
        duration: Duration::ZERO,
        frames: 0,
        closure: outline.brief.closure,
        has_secondary: outline.brief.streams.contains(&SceneStream::Secondary),
        has_audio: outline.has_audio,
    };
    for run in &outline.runs {
        card.cameras.insert(run.passport.camera.clone());
        card.frame_rates.insert(run.passport.frame_rate.frames_per_second());
        if !card.sizes.contains(&run.passport.buffer_size) {
            card.sizes.push(run.passport.buffer_size);
        }
        card.frames += run.frames;
        if run.stream == SceneStream::Main {
            card.duration += Duration::from_nanos(run.duration_nanos);
        }
    }
    Ok(card)
}
