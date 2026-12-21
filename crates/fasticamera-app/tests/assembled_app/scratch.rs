//! Временные каталоги теста: папка приложения, каталог журнала, каталог видео. Удаляются вместе с владельцем.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Счётчик, чтобы два приложения в одном процессе не получили один каталог.
static NEXT_SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

/// Временный каталог: создаётся при рождении, стирается при `Drop`.
pub struct Scratch(PathBuf);

impl Scratch {
    /// Новый пустой каталог. `label` попадает в имя, чтобы по остаткам на диске было видно, чей он.
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "fasticamera-assembled-{label}-{}-{}",
            std::process::id(),
            NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("каталог теста создаётся");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Вложенный каталог (создаётся).
    pub fn subdirectory(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).expect("вложенный каталог создаётся");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("каталог теста {} не удалён: {error}", self.0.display());
        }
    }
}
