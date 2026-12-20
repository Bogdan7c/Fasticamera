//! Настройки пользователя в приложении (сессия 16, решения 346–357): запуск, исполнитель на потоке рендера и
//! получатели значений.
//!
//! # Кто чем владеет
//! * `app-config` — единственный владелец значений и файла `settings.json` (`SettingsStore`);
//! * `camera-screen` — показывает настройки и просит изменения (`Effect::Settings`), значений не хранит;
//! * этот модуль — шов между ними и получателями (движок, рендер, план снимка):
//!   - [`startup`] — запуск: порядок открытия, переносы, стартовые значения получателей (всё при СБОРКЕ, до первого
//!     кадра, а не через кадры экрана);
//!   - [`runtime`] — на потоке рендера: донести изменения до получателей, исполнить эффекты экрана, вести паузу камеры
//!     (сквозные тесты — `camera_screen_source_settings_tests.rs`);
//!   - [`delivery`], [`engine_port`] — «желаемое против принятого» и узкий порт к движку;
//!   - [`motion_cap`] — потолок выдержки видео ради резкости (настройка + режим стабилизации → потолок движку);
//!   - [`translate`] — перевод значений настроек в словари получателей;
//!   - [`white_adapter`] — память белой, у которой правило возврата отобрано (владелец — настройки);
//!   - [`startup_preset`] — настройка «Пресет при запуске».

pub mod counters;
pub mod delivery;
pub mod engine_port;
pub mod motion_cap;
pub mod runtime;
pub mod startup;
pub mod startup_preset;
pub mod translate;
pub mod white_adapter;

pub use counters::SettingsCounters;
pub use runtime::{SettingsRuntime, SettingsWiring};
pub use startup::{AppSettingsStartup, open_app_settings};

#[cfg(test)]
mod startup_tests;

#[cfg(test)]
mod runtime_metering_tests;

#[cfg(test)]
mod runtime_video_tests;

#[cfg(test)]
mod runtime_flight_recorder_tests;

#[cfg(test)]
mod runtime_pause_preview_tests;
#[cfg(test)]
mod runtime_raw_scene_tests;
#[cfg(test)]
mod runtime_scene_stream_tests;
