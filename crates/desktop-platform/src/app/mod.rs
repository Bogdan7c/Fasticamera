//! Настольная сборка целиком (`sim-07`): части платформы ПК для общей сборки `assemble_app`, запуск и управление.
//!
//! * [`launch`] — папки, конфиг, журнал, части платформы и сборка приложения той же функцией, что на телефоне;
//! * [`control`] — окно и агент управляют приложением событиями оболочки (поверхность, мышь, клавиши), снимок;
//! * [`shell`], [`display`], [`camera`] — оболочка, показ и камера ПК (источник кадров или «камеры нет», FR115);
//! * [`frame_memory`] — буферы видеокарты под кадры источника и их импорт в рендер (`sim-08`);
//! * [`config`] — конфиг запуска из файла; [`system_clock`] — настоящие часы `CLOCK_MONOTONIC`;
//! * [`source_settings`], [`source_events`] — настройки материала на прогон и события источника (`sim-08`);
//! * [`prompts`] — открытое окно ввода текста, общее для окна инструмента и агента;
//! * [`scenarios`], [`agent_hooks`] — сценарии приложения и ручки для агента.

pub mod agent_hooks;
pub mod camera;
pub mod config;
pub mod control;
pub mod display;
pub mod frame_memory;
pub mod launch;
pub mod prompts;
pub mod scenarios;
pub mod shell;
pub mod source_events;
pub mod source_settings;
pub mod system_clock;

#[cfg(test)]
#[path = "control_tests.rs"]
mod control_tests;
