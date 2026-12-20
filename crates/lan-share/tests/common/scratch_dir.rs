//! Временный каталог теста: создаётся уникальным и стирается при уничтожении.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

/// Каталог в системном временном месте.
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    pub fn new() -> Self {
        let unique = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("lan-share-test-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path).expect("каталог теста создаётся");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        // Уборка за тестом: если не получилась, остаётся мусор во временном каталоге, но не ложный провал.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
