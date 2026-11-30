//! Таблица серий `INDEX.tsv`: колонки `series_id scene camera kind iso exposure_ns` (файл ведётся руками).
//! Отбор серий для замера — по именам сцен и/или по номерам серий.

use std::path::Path;

use serde::Serialize;

use crate::error::CalibrationError;

/// Что снято в серии — определяет, какие меры к ней применимы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneKind {
    /// Закрытый объектив: чёрный, горячие пиксели, шум чтения, неподвижный тёмный узор.
    ClosedLens,
    /// Ровное поле: фотонный шум, зависимость шума от сигнала, PRNU.
    FlatField,
    /// Закрытый объектив на ГОРЯЧЕМ телефоне (после нагрузки): анализируется как тёмная серия, но в модель
    /// шума и в карты дефектов не идёт — только в сравнение «холод против жары».
    ClosedLensHot,
    /// Любая другая сцена: в замер шума не входит (нет ровного сигнала), но серию можно выбрать явно.
    Other,
}

impl SceneKind {
    /// Серия закрытого объектива (холодного или горячего): применимы тёмные меры.
    pub fn is_dark(self) -> bool {
        matches!(self, Self::ClosedLens | Self::ClosedLensHot)
    }

    /// Вид сцены по имени из индекса.
    pub fn from_scene_name(scene: &str) -> Self {
        match scene {
            "lens_covered" => Self::ClosedLens,
            "lens_covered_hot" => Self::ClosedLensHot,
            "flat_field" | "flat_field_bright" => Self::FlatField,
            _ => Self::Other,
        }
    }
}

/// Строка индекса.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeriesEntry {
    /// Номер серии = имя каталога.
    pub series_id: String,
    /// Имя сцены как записано в индексе.
    pub scene: String,
    /// Камера (идентификатор из индекса, например `2`).
    pub camera: String,
    /// Вид записи (`crops_center_corner_top_left_512`, `full_frame`...).
    pub kind: String,
    /// ISO по индексу; `None` — в индексе стоит `auto` (тогда берётся из кадров серии).
    pub iso: Option<u32>,
    /// Выдержка по индексу, нс; `None` — `auto`.
    pub exposure_ns: Option<u64>,
}

impl SeriesEntry {
    /// Вид сцены серии.
    pub fn scene_kind(&self) -> SceneKind {
        SceneKind::from_scene_name(&self.scene)
    }
}

/// Какие серии брать.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeriesSelection {
    /// Имена сцен; пусто — любые сцены, к которым замер применим (закрытый объектив и ровное поле).
    pub scenes: Vec<String>,
    /// Явные номера серий; если заданы, берутся именно они (сцены тогда не фильтруют).
    pub series_ids: Vec<String>,
}

/// Разбирает текст индекса. `origin` — путь для сообщений об ошибках.
pub fn parse_index(text: &str, origin: &Path) -> Result<Vec<SeriesEntry>, CalibrationError> {
    let mut entries = Vec::new();
    for (zero_based, line) in text.lines().enumerate() {
        let line_number = zero_based + 1;
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let syntax = |message: String| CalibrationError::IndexSyntax {
            path: origin.to_owned(),
            line: line_number,
            message,
        };
        if fields.len() != 6 {
            return Err(syntax(format!(
                "ожидалось 6 колонок через табуляцию, найдено {}",
                fields.len()
            )));
        }
        // Первая строка — заголовок: по имени первой колонки.
        if line_number == 1 && fields[0] == "series_id" {
            continue;
        }
        let iso =
            parse_optional_number::<u32>(fields[4]).map_err(|error| syntax(format!("ISO «{}»: {error}", fields[4])))?;
        let exposure_ns = parse_optional_number::<u64>(fields[5])
            .map_err(|error| syntax(format!("выдержка «{}»: {error}", fields[5])))?;
        entries.push(SeriesEntry {
            series_id: fields[0].trim().to_owned(),
            scene: fields[1].trim().to_owned(),
            camera: fields[2].trim().to_owned(),
            kind: fields[3].trim().to_owned(),
            iso,
            exposure_ns,
        });
    }
    Ok(entries)
}

/// Число из колонки индекса; слово `auto` (камера выбрала сама) — `None`.
fn parse_optional_number<T: std::str::FromStr>(field: &str) -> Result<Option<T>, T::Err> {
    let field = field.trim();
    if field == AUTO_VALUE {
        return Ok(None);
    }
    field.parse().map(Some)
}

/// Значение колонки ISO/выдержки, когда параметр выбрала автоматика и в индексе числа нет.
const AUTO_VALUE: &str = "auto";

/// Читает индекс из файла.
pub fn read_index(path: &Path) -> Result<Vec<SeriesEntry>, CalibrationError> {
    let text = std::fs::read_to_string(path).map_err(|source| CalibrationError::IndexIo {
        path: path.to_owned(),
        source,
    })?;
    parse_index(&text, path)
}

/// Отбирает серии по запросу. Явный номер, которого нет в индексе, — ошибка (опечатку не пропускаем).
pub fn select_series(
    entries: &[SeriesEntry],
    selection: &SeriesSelection,
) -> Result<Vec<SeriesEntry>, CalibrationError> {
    let selected: Vec<SeriesEntry> = if selection.series_ids.is_empty() {
        entries
            .iter()
            .filter(|entry| {
                if selection.scenes.is_empty() {
                    entry.scene_kind() != SceneKind::Other
                } else {
                    selection.scenes.iter().any(|scene| scene == &entry.scene)
                }
            })
            .cloned()
            .collect()
    } else {
        let mut chosen = Vec::new();
        for series_id in &selection.series_ids {
            let entry = entries
                .iter()
                .find(|entry| &entry.series_id == series_id)
                .ok_or_else(|| CalibrationError::SeriesNotInIndex {
                    series_id: series_id.clone(),
                })?;
            chosen.push(entry.clone());
        }
        chosen
    };
    if selected.is_empty() {
        return Err(CalibrationError::NothingSelected);
    }
    Ok(selected)
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
