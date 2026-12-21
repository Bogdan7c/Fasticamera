//! Куда складываются снимки экрана агента: файл по запросу или `<папка прогона>/snapshots/NNN.png`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gpu_vulkan::swapchain::ScreenImage;

use crate::png_io::{PngError, write_png};

/// Имя папки снимков внутри папки прогона.
pub const SNAPSHOTS_DIR_NAME: &str = "snapshots";
/// Первый номер снимка в папке прогона: `001.png` (нулевого не бывает — так список читается человеком).
const FIRST_SNAPSHOT_NUMBER: u64 = 1;

/// Почему снимок не сохранён.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotSaveError {
    /// Папка снимков не создана.
    #[error("папка снимков {path}: {source}")]
    Directory {
        /// Путь к папке.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// PNG не записан.
    #[error(transparent)]
    Png(#[from] PngError),
}

/// Записанный снимок.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSnapshot {
    /// Где лежит файл.
    pub path: PathBuf,
    /// Ширина, пикселей.
    pub width: u32,
    /// Высота, пикселей.
    pub height: u32,
}

/// Хранилище снимков одного прогона.
#[derive(Debug)]
pub struct SnapshotStore {
    directory: PathBuf,
    next_number: AtomicU64,
}

impl SnapshotStore {
    /// Хранилище в папке прогона `run_dir` (папка снимков создаётся при первом снимке).
    pub fn new(run_dir: &Path) -> Self {
        Self {
            directory: run_dir.join(SNAPSHOTS_DIR_NAME),
            next_number: AtomicU64::new(FIRST_SNAPSHOT_NUMBER),
        }
    }

    /// Записывает снимок: в `requested`, если путь задан, иначе в следующий номер папки прогона.
    pub fn save(&self, image: &ScreenImage, requested: Option<PathBuf>) -> Result<SavedSnapshot, SnapshotSaveError> {
        let path = match requested {
            Some(path) => path,
            None => {
                std::fs::create_dir_all(&self.directory).map_err(|source| SnapshotSaveError::Directory {
                    path: self.directory.clone(),
                    source,
                })?;
                let number = self.next_number.fetch_add(1, Ordering::Relaxed);
                self.directory.join(format!("{number:03}.png"))
            }
        };
        write_png(&path, image)?;
        Ok(SavedSnapshot {
            path,
            width: image.width,
            height: image.height,
        })
    }
}
