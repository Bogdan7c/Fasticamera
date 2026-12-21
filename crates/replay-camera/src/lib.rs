//! `replay-camera` — камера симулятора: играет записанную RAW-сцену за контрактом камеры (план flight-recorder,
//! `sim-08`, E52, E53, E73).
//!
//! Записанные кадры входят в приложение там же, где на телефоне входят кадры сенсора, и дальше идёт настоящий код.
//! Crate знает контракт камеры, поток кадров и формат сцены; о рендере, ISP и интерфейсе он не знает. Чего сцена не
//! содержит, того он не изображает: просьба получает пометку или честный отказ.
//!
//! * [`open_scene_source`] — вход настольной сборки: источник кадров «сцена»;
//! * [`device`] и [`material`] — виртуальное устройство и индекс сцены;
//! * [`playback`] — позиция, пул буферов, чтение, освобождение по fence и поток подачи; `backend` — контракт камеры;
//! * [`journal`] — журнал прогона `replay.jsonl`;
//! * [`timeline`] — единственное место, где время сцены переводится на часы ПК (E55).
//!
//! На Android crate пустой: в APK он не входит, но стадия `clippy-android --workspace` его собирает.
#![cfg(not(target_os = "android"))]

mod backend;
pub mod config;
pub mod device;
pub mod journal;
pub mod library;
pub mod material;
pub mod playback;
pub mod services;
mod source;
pub mod timeline;

pub use config::ReplayConfig;
pub use source::{SourceError, open_scene_source};
