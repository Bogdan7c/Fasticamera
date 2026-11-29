//! Запись серий RAW в сборке REC (denoise 01): проводка рекордера в приложение.
//!
//! # Кто чем владеет
//! * `raw-series` — формат файлов серии; `raw-series-recorder` — серия во времени (очередь, поток записи, исход);
//! * этот модуль — composition root для рекордера: порты платформы, сервис затвора, плашка статуса, сценарий adb.
//!   Решений о формате и очереди здесь нет.
//!
//! # Карта модулей
//! * [`config`] — секция `raw_series` и проверка согласованности (компилируется всегда);
//! * `plate` / `plate_presenter` / `prompts` — плашка оператора: текст (чистая функция), показ не чаще 5 Гц,
//!   право на плашку (чужая подсказка сценария заглушает нас);
//! * `begin_worker` — ЕДИНСТВЕННЫЙ неблокирующий вход к `RecorderHandle::begin` (затвор и сценарий);
//! * `capture_service` — `CaptureService` затвора REC;
//! * `ports` — Android-/POSIX-реализации портов рекордера;
//! * `session` — сборка: приём очереди, гироскоп, рекордер, потоки;
//! * `plan` / `scenario` — сценарий adb `raw-series`.
//!
//! Всё, кроме [`config`], существует только с фичей `raw-series`.

pub mod config;

#[cfg(feature = "raw-series")]
pub mod begin_worker;
#[cfg(feature = "raw-series")]
pub mod capture_service;
#[cfg(feature = "raw-series")]
pub mod plan;
#[cfg(feature = "raw-series")]
pub mod plate;
#[cfg(feature = "raw-series")]
pub mod plate_presenter;
#[cfg(feature = "raw-series")]
pub mod ports;
#[cfg(feature = "raw-series")]
pub mod prompts;
#[cfg(feature = "raw-series")]
pub mod registry;
#[cfg(feature = "raw-series")]
pub mod scenario;
#[cfg(feature = "raw-series")]
pub mod scenario_exposure;
#[cfg(feature = "raw-series")]
pub mod scenario_report;
#[cfg(feature = "raw-series")]
pub mod series_run;
#[cfg(feature = "raw-series")]
pub mod session;
#[cfg(all(test, feature = "raw-series"))]
mod test_support;
#[cfg(feature = "raw-series")]
pub mod wiring;
