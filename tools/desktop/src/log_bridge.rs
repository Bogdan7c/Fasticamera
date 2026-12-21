//! Мост `log` → `tracing`: библиотеки окна (winit, eframe) пишут через крейт `log`, а логи процесса — через
//! `tracing`. Без моста их ошибки (например, «OpenGL недоступен» при создании панели) пропадали бы молча.

use log::{Level, LevelFilter, Log, Metadata, Record};

/// С какого уровня сообщения библиотек доходят до логов: предупреждения и ошибки. Отладочные и трассировочные
/// сообщения winit и eframe — тысячи строк на каждое движение мыши.
const BRIDGE_LEVEL: LevelFilter = LevelFilter::Warn;

struct TracingBridge;

impl Log for TracingBridge {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= BRIDGE_LEVEL
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let origin = record.target();
        match record.level() {
            Level::Error => tracing::error!(origin, "{}", record.args()),
            Level::Warn => tracing::warn!(origin, "{}", record.args()),
            Level::Info | Level::Debug | Level::Trace => tracing::info!(origin, "{}", record.args()),
        }
    }

    fn flush(&self) {}
}

/// Ставит мост. Повторная установка (логгер `log` уже стоит) не ошибка процесса: сообщаем и живём без моста.
pub fn install() {
    static BRIDGE: TracingBridge = TracingBridge;
    match log::set_logger(&BRIDGE) {
        Ok(()) => log::set_max_level(BRIDGE_LEVEL),
        Err(error) => tracing::warn!(%error, "мост log → tracing не установлен: логи библиотек окна не видны"),
    }
}
