//! GPU ПК одна: тесты с настоящим рендером идут по очереди, а не параллельно (иначе ожидания на общей видеокарте
//! дают ложные пропуски кадров). Замок переживает панику соседнего теста.

use std::sync::{Mutex, MutexGuard, PoisonError};

static GPU_TESTS: Mutex<()> = Mutex::new(());

/// Занимает видеокарту на время теста.
pub fn lock_gpu() -> MutexGuard<'static, ()> {
    GPU_TESTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Имя переменной, которой осознанно пропускают GPU-тесты (то же, что у стендов render-loop).
pub const SKIP_GPU_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";

/// Решает судьбу теста, когда GPU не поднялся: пропуск строкой `SKIP` при осознанной просьбе, иначе провал.
/// `true` — тест надо закончить (пропущен).
pub fn skip_if_gpu_missing(failure: Option<String>) -> bool {
    let Some(reason) = failure else {
        return false;
    };
    if std::env::var(SKIP_GPU_ENV).as_deref() == Ok("1") {
        eprintln!("SKIP: GPU недоступен: {reason} ({SKIP_GPU_ENV}=1)");
        true
    } else {
        panic!("GPU недоступен: {reason}. Установите {SKIP_GPU_ENV}=1, чтобы пропустить GPU-тесты осознанно");
    }
}
