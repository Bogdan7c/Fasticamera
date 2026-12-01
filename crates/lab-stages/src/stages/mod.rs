//! Встроенные стадии стенда. Каждая — один файл: описание, объекты GPU, приём ручек.
//! Регистрация — строка в [`crate::registry::BUILTIN_STAGES`].

pub mod passthrough;
pub mod teaching_echo;
pub mod teaching_neighbour_mean;
pub mod temporal;
