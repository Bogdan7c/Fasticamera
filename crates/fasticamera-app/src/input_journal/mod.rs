//! Входы журнала, которыми владеет приложение: настройки и вид картинки (sim-05, E133, E136, FR108).
//!
//! # Зачем
//! Порт камеры на ПК играет сцену с телефона и обязан считать сам (FR50): ему можно давать только ВХОДЫ — то, что
//! пришло снаружи. Человек меняет настройки и вид картинки, и эти решения принимают не движок камеры, а владельцы
//! здесь, в приложении: исполнитель настроек ([`crate::app_settings::SettingsRuntime`]) и исполнитель вида
//! ([`crate::look_effects::LookEffects`]). Запись-вход объявляет тот, кто владеет входом (E133), поэтому модули
//! этого каталога живут рядом с ними, а журнал только принимает записи через `JournalSink::emit_base` (то есть
//! при любых тумблерах слоёв, FR108).
//!
//! # Части
//! * [`effective_settings`] — действующие настройки: выбор человека с применёнными закрепами запуска и имена закрепов
//!   (E137). Одна функция для записи в журнал, снимка в сцене и проверки на телефоне;
//! * [`file_start`] — книга «для какого файла журнала состояние уже повторено» (E136);
//! * [`settings_feed`] — записи `settings_state` и `settings_change`;
//! * [`look_feed`] — запись `look_recipe`;
//! * [`scene_check`] — проверка входов готовой сцены (для приёмки на телефоне и тестов конвейера ПК-стенда).
//!
//! # Правила
//! * журнал выключен — ничего не вычисляем и не собираем (E10: журнал только наблюдает);
//! * сбой подготовки записи (сериализация) — предупреждение в лог, а не паника и не отказ: журнал не меняет решений.

pub mod effective_settings;
pub mod file_start;
pub mod look_feed;
pub mod scene_check;
pub mod settings_feed;

pub use effective_settings::{EffectiveSettings, pinned_names};
pub use file_start::FileStartLedger;
pub use look_feed::LookInputFeed;
pub use settings_feed::SettingsInputFeed;

#[cfg(test)]
#[path = "effective_settings_tests.rs"]
mod effective_settings_tests;
#[cfg(test)]
#[path = "look_feed_tests.rs"]
mod look_feed_tests;
#[cfg(test)]
#[path = "settings_feed_tests.rs"]
mod settings_feed_tests;
#[cfg(test)]
mod test_support;
