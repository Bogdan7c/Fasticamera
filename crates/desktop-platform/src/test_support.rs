//! Общая поддержка тестов crate-а: временные каталоги и ручные часы порта.
//!
//! `tempfile` в рабочем наборе нет, а новая зависимость ради тестов не нужна: каталог создаётся
//! под `std::env::temp_dir()` с уникальным именем и удаляется при `Drop`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;

/// Номер временного каталога внутри процесса: тесты идут параллельно и не должны делить имя.
static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

/// Временный каталог теста; удаляется вместе со всем содержимым при уничтожении.
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Создаёт пустой каталог `desktop-platform-test-<pid>-<время>-<номер>`.
    pub fn new(label: &str) -> Self {
        let unique = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "desktop-platform-test-{label}-{}-{nanos}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("временный каталог создаётся");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Уборка за тестом: ошибка здесь не должна ронять тест, но и не скрывается молча.
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            eprintln!("временный каталог {} не удалён: {error}", self.path.display());
        }
    }
}

/// Ручные часы порта с обеими шкалами от `nanos`: время стоит, пока тест его не сдвинет.
pub fn manual_time(nanos: i64) -> Arc<ManualTimeSource> {
    ManualTimeSource::starting_at(MonotonicNanos::from_nanos(nanos), BoottimeNanos::from_nanos(nanos))
}

/// Читает все строки JSON Lines файла как значения JSON.
pub fn read_json_lines(path: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(path).expect("файл журнала читается");
    text.lines()
        .map(|line| serde_json::from_str(line).expect("каждая строка журнала — JSON"))
        .collect()
}
