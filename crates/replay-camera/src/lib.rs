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
//! * [`scene_time`] — часы сцены: по ним идут все решения и метки (пауза, скорость, заморозка, шаг);
//! * [`timeline`] — отрезки: где метка сцены приходится на часы прогона и что вставлено между ними (E55).
//!
//! Под пошаговым водителем (`sim-10`) источник отдаёт `CameraSource::stepped_feed`: кадры и отсчёты датчиков идут по
//! заказу, а не по часам.
//!
//! На Android crate пустой: в APK он не входит, но стадия `clippy-android --workspace` его собирает.
#![cfg(not(target_os = "android"))]

mod backend;
pub mod config;
pub mod device;
pub mod journal;
pub mod library;
pub mod material;
mod phone_tempo;
pub mod playback;
pub mod scene_time;
pub mod services;
mod source;
mod stepped;
pub mod timeline;

pub use config::ReplayConfig;
pub use phone_tempo::PhoneQueue;
pub use source::{SourceError, open_scene_source};
