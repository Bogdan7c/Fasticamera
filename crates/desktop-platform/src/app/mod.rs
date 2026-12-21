//! Настольная сборка целиком (`sim-07`): части платформы ПК для общей сборки `assemble_app`, запуск и управление.
//!
//! * [`launch`] — папки, конфиг, журнал, части платформы и сборка приложения той же функцией, что на телефоне;
//! * [`control`] — окно и агент управляют приложением событиями оболочки (поверхность, мышь, клавиши), снимок;
//! * [`shell`], [`display`], [`camera`] — оболочка, показ и камера ПК (камеры в `sim-07` нет, FR115);
//! * [`config`] — конфиг запуска из файла; [`system_clock`] — настоящие часы `CLOCK_MONOTONIC`;
//! * [`prompts`] — открытое окно ввода текста, общее для окна инструмента и агента.

pub mod camera;
pub mod config;
pub mod control;
pub mod display;
pub mod launch;
pub mod prompts;
pub mod shell;
pub mod system_clock;

#[cfg(test)]
#[path = "control_tests.rs"]
mod control_tests;
