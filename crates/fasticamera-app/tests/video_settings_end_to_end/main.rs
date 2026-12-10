//! Сквозной хост-тест настроек видео (`Settings → Video ›`) → план следующей записи.
//!
//! Путь: страница настроек (строки из модели страницы) → `SettingsStore` → `SettingsRuntime` →
//! `CameraHandle` / `RenderControl` / служба видеозаписи → `ProductVideoRecorder` → `VideoRecorderSpec`
//! (план записи глазами платформы) и `VideoArmSpec` (план видеопути глазами рендера).
//!
//! Каждый тест меняет настройку так, как её меняет пользователь (строка страницы), доезжает до записи реальным
//! тапом по затвору и проверяет то, что получил кодер, а не то, что записано в хранилище.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "в сквозных тестах падение и есть сигнал о провале"
)]

#[path = "../video_recording_end_to_end/audio_fakes.rs"]
#[allow(dead_code, reason = "общие заглушки: часть помощников нужна другим тестовым бинарям")]
mod audio_fakes;
#[path = "../video_recording_end_to_end/fakes.rs"]
#[allow(dead_code, reason = "общие заглушки: часть помощников нужна другим тестовым бинарям")]
mod fakes;
#[path = "../video_recording_end_to_end/storage_fakes.rs"]
#[allow(dead_code, reason = "общие заглушки: часть помощников нужна другим тестовым бинарям")]
mod storage_fakes;

mod expect;
mod page_driver;
mod plan_audio;
mod plan_format;
mod plan_motion_cap;
mod plan_numeric_input;
mod plan_saf_resilience;
mod plan_stabilization;
mod plan_stabilization_live;
mod plan_storage_pip;
mod preserve_restart;
mod probe;
mod recorder_bridge;
mod stand;
