//! Помощники тестов: временный каталог без внешних crate-ов.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

/// Временный каталог; удаляется при уничтожении.
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn new(label: &str) -> Self {
        let unique = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "fasticamera-app-config-{}-{unique}-{label}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("создание временного каталога");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Уборка тестового каталога: сбой не должен ронять тест, а каталог остаётся в системном tmp.
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            eprintln!("не удалось убрать {}: {error}", self.path.display());
        }
    }
}
