//! Временные папки для проверок: короткие имена (путь Unix-сокета ограничен ~108 байтами) и уборка за собой.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Счётчик папок процесса: разные проверки одного процесса не делят папку.
static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

/// Временная папка; удаляется вместе со значением.
#[derive(Debug)]
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    /// Создаёт папку `<tmp>/fcd-<метка>-<pid>-<n>`. Имя короткое намеренно: внутри лежат сокеты.
    pub fn new(label: &str) -> std::io::Result<Self> {
        let number = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("fcd-{label}-{}-{number}", std::process::id()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// Путь папки.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        // Уборка за проверкой; не удалась — не повод ронять проверку, но и не молчим.
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            eprintln!("временная папка {} не удалена: {error}", self.path.display());
        }
    }
}
