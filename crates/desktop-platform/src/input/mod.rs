//! Ввод ПК как ввод телефона (FR116): мышь превращается в касания, клавиши — в кнопки громкости
//! и поворот телефона. Модули не знают оконных библиотек: инструмент сам переводит события окна в
//! нейтральные [`pointer::PointerInput`] и [`keys::KeyEdge`].

pub mod keys;
pub mod pointer;

#[cfg(test)]
#[path = "pointer_gesture_tests.rs"]
mod pointer_gesture_tests;
