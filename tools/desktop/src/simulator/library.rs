//! Список сцен для панели и агента: карточки проигрывателя плюс место на диске и дата по-человечески.

use std::path::{Path, PathBuf};

use replay_camera::library::{LibraryEntry, SceneCard, list_scenes};
use serde_json::{Value, json};

/// Сколько байт в гигабайте (двоичном, как показывают файловые менеджеры).
const BYTES_PER_GIGABYTE: f64 = 1_073_741_824.0;

/// Строка списка сцен.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneRow {
    /// Каталог сцены.
    pub directory: PathBuf,
    /// Имя папки сцены.
    pub name: String,
    /// `Err` — почему сцену открыть нельзя.
    pub scene: Result<SceneCard, String>,
    /// Место на диске; `None` — не посчиталось.
    pub size_bytes: Option<u64>,
}

/// Читает папку сцен (без кадров). Долго на больших библиотеках — зовётся не с потока окна.
pub fn scan_scenes(root: &Path) -> std::io::Result<Vec<SceneRow>> {
    Ok(list_scenes(root)?.into_iter().map(row_of).collect())
}

fn row_of(entry: LibraryEntry) -> SceneRow {
    SceneRow {
        name: entry
            .directory
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        size_bytes: match directory_size(&entry.directory) {
            Ok(size) => Some(size),
            Err(error) => {
                tracing::warn!(path = %entry.directory.display(), %error, "размер сцены не посчитан");
                None
            }
        },
        scene: entry.scene,
        directory: entry.directory,
    }
}

/// Сумма файлов каталога сцены (подпапок у сцены нет).
fn directory_size(directory: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for file in std::fs::read_dir(directory)? {
        total += file?.metadata()?.len();
    }
    Ok(total)
}

/// Дата из имени сцены `20261220T204443Z` → «20.12.2026 20:44 UTC»; имя другого вида возвращается как есть.
pub fn date_text(name: &str) -> String {
    let bytes = name.as_bytes();
    let stamped = bytes.len() == 16
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes[..8].iter().chain(&bytes[9..15]).all(u8::is_ascii_digit);
    if !stamped {
        return name.to_owned();
    }
    format!(
        "{}.{}.{} {}:{} UTC",
        &name[6..8],
        &name[4..6],
        &name[..4],
        &name[9..11],
        &name[11..13]
    )
}

impl SceneRow {
    /// «2,1 ГБ» или «размер неизвестен».
    pub fn size_text(&self) -> String {
        self.size_bytes.map_or_else(
            || "размер неизвестен".to_owned(),
            |bytes| format!("{:.1} ГБ", bytes as f64 / BYTES_PER_GIGABYTE).replace('.', ","),
        )
    }

    /// Описание сцены одной-двумя строками для панели.
    pub fn summary(&self) -> String {
        let card = match &self.scene {
            Ok(card) => card,
            Err(reason) => return format!("не открывается: {reason}"),
        };
        let cameras: Vec<String> = card.cameras.iter().map(ToString::to_string).collect();
        let rates: Vec<String> = card.frame_rates.iter().map(ToString::to_string).collect();
        let sizes: Vec<String> = card
            .sizes
            .iter()
            .map(|size| format!("{}×{}", size.width, size.height))
            .collect();
        let mut extras = String::new();
        if card.has_audio {
            extras.push_str(", со звуком");
        }
        if card.has_secondary {
            extras.push_str(", две камеры сразу");
        }
        format!(
            "камера {} · {} к/с · {:.1} с · {} · {}{extras}",
            cameras.join(", "),
            rates.join("/"),
            card.duration.as_secs_f64(),
            sizes.join(", "),
            self.size_text(),
        )
    }

    /// Строка для ответа агенту.
    pub fn report(&self) -> Value {
        match &self.scene {
            Ok(card) => json!({
                "name": self.name,
                "path": self.directory,
                "cameras": card.cameras.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "frame_rates": card.frame_rates,
                "seconds": card.duration.as_secs_f64(),
                "frames": card.frames,
                "bytes": self.size_bytes,
                "audio": card.has_audio,
                "two_cameras": card.has_secondary,
            }),
            Err(reason) => json!({ "name": self.name, "path": self.directory, "broken": reason }),
        }
    }
}

#[cfg(test)]
#[path = "library_tests.rs"]
mod tests;
