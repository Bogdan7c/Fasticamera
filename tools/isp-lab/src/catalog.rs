//! Каталог серий: какие серии лежат в корне записей и что о каждой видно без чтения кадров.
//!
//! Корень — каталог, куда `scripts/raw_series_pull.py` переносит серии с телефона. Серия — подкаталог с
//! `series.json`. Если рядом лежит `INDEX.tsv` (его ведёт агент при штативных съёмках), из него берётся сцена.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use raw_series::layout::RegionKind;
use raw_series::manifest::{SeriesManifest, SeriesOutcome};

/// Имя файла манифеста серии.
const MANIFEST_FILE: &str = "series.json";
/// Имя таблицы сцен рядом с сериями.
const INDEX_FILE: &str = "INDEX.tsv";

/// Серия в каталоге.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesEntry {
    /// Каталог серии.
    pub directory: PathBuf,
    /// Имя серии.
    pub id: String,
    /// Камера.
    pub camera: String,
    /// Весь кадр или вырезки.
    pub whole_frame: bool,
    /// Записано кадров.
    pub frames_written: u64,
    /// Названных пропусков.
    pub frames_skipped: u64,
    /// Чем кончилась запись.
    pub outcome: String,
    /// Сцена из `INDEX.tsv` (`None` — таблицы нет или серии в ней нет).
    pub scene: Option<String>,
}

impl SeriesEntry {
    /// Подпись для списка серий в окне.
    pub fn label(&self) -> String {
        let kind = if self.whole_frame { "кадр" } else { "вырезки" };
        let scene = self.scene.as_deref().unwrap_or("—");
        format!(
            "{} · камера {} · {kind} · {scene} · {} кадров",
            self.id, self.camera, self.frames_written
        )
    }
}

/// Серия, которую не удалось описать (манифест битый) — показывается в окне с причиной, а не прячется.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableSeries {
    /// Каталог.
    pub directory: PathBuf,
    /// Причина.
    pub reason: String,
}

/// Содержимое корня записей.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SeriesCatalog {
    /// Серии, новые сверху.
    pub series: Vec<SeriesEntry>,
    /// Каталоги с битым манифестом.
    pub unreadable: Vec<UnreadableSeries>,
}

/// Ошибка чтения корня записей.
#[derive(Debug, thiserror::Error)]
#[error("каталог серий {root}: {source}")]
pub struct CatalogError {
    /// Корень.
    pub root: PathBuf,
    /// Причина.
    pub source: std::io::Error,
}

/// Читает корень записей: каждая подпапка с `series.json` — серия.
pub fn read_catalog(root: &Path) -> Result<SeriesCatalog, CatalogError> {
    let entries = fs::read_dir(root).map_err(|source| CatalogError {
        root: root.to_owned(),
        source,
    })?;
    let scenes = read_scene_index(&root.join(INDEX_FILE));
    let mut catalog = SeriesCatalog::default();
    for entry in entries {
        let entry = entry.map_err(|source| CatalogError {
            root: root.to_owned(),
            source,
        })?;
        let directory = entry.path();
        if !directory.join(MANIFEST_FILE).is_file() {
            continue;
        }
        match SeriesManifest::read_from(&directory) {
            Ok(manifest) => catalog.series.push(describe(directory, &manifest, &scenes)),
            Err(error) => catalog.unreadable.push(UnreadableSeries {
                directory,
                reason: error.to_string(),
            }),
        }
    }
    // Имя серии начинается с даты и времени: обратный порядок имён — новые сверху.
    catalog.series.sort_by(|left, right| right.id.cmp(&left.id));
    catalog
        .unreadable
        .sort_by(|left, right| left.directory.cmp(&right.directory));
    Ok(catalog)
}

fn describe(directory: PathBuf, manifest: &SeriesManifest, scenes: &BTreeMap<String, String>) -> SeriesEntry {
    let id = manifest.series_id.0.clone();
    SeriesEntry {
        scene: scenes.get(&id).cloned(),
        camera: manifest.stream.camera.to_string(),
        whole_frame: manifest
            .regions
            .iter()
            .any(|region| region.kind == RegionKind::WholeBuffer),
        frames_written: manifest.counters.written,
        frames_skipped: manifest.counters.skipped_total(),
        outcome: outcome_label(&manifest.outcome),
        directory,
        id,
    }
}

/// Подпись итога записи.
pub fn outcome_label(outcome: &SeriesOutcome) -> String {
    match outcome {
        SeriesOutcome::InProgress => "не закончена".to_owned(),
        SeriesOutcome::Completed => "целая".to_owned(),
        SeriesOutcome::CompletedWithSkips => "с пропусками".to_owned(),
        SeriesOutcome::OutOfSpace => "кончилось место".to_owned(),
        SeriesOutcome::CameraInterrupted { cause } => format!("оборвана: {cause:?}"),
        SeriesOutcome::WriteFailed { message } => format!("ошибка записи: {message}"),
        SeriesOutcome::Cancelled => "отменена".to_owned(),
    }
}

/// `INDEX.tsv`: первая колонка — имя серии, вторая — сцена; дальше — уточнения (камера, вид, ISO, выдержка).
/// Таблицы нет или строка кривая — сцены просто нет (таблица — подсказка, не источник правды о серии).
fn read_scene_index(path: &Path) -> BTreeMap<String, String> {
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let columns: Vec<&str> = line.split('\t').collect();
            let id = columns.first()?;
            let scene = columns.get(1)?;
            let details: Vec<&str> = columns.iter().skip(3).copied().collect();
            let label = if details.is_empty() {
                (*scene).to_owned()
            } else {
                format!("{scene} {}", details.join(" "))
            };
            Some(((*id).to_owned(), label))
        })
        .collect()
}
