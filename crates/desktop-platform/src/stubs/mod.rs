//! Честные заглушки служб Android под трейтами `shell-contract` для ПК.
//!
//! Правила (E54, E156):
//! * каждое обращение пишется в журнал прогона ([`crate::run_journal::RunJournal`]);
//! * заглушка не врёт успехом: где у службы есть слово «не поддерживается» (хаптика, подсказки
//!   производительности, ошибки кодеров), она его говорит; где в контракте такого слова нет
//!   (команды), используется путь контракта — `Queued` и следом `PlatformCommandFailed`;
//! * исключение — хранилище снимков: это настоящий файловый склад (и запись видео — настоящий кодер,
//!   [`crate::recorder`]).
//!
//! Что намеренно НЕ здесь: `OrphanSweepSource` (живёт в `fasticamera-app`, пакет C) и `PlatformFacts`
//! (тоже тип приложения). Здесь только функция уборки черновиков [`media_store::sweep_orphan_drafts`].

pub mod commands;
pub mod diagnostics;
pub mod haptics;
pub mod media_store;
pub mod operator_prompt;
pub mod performance_hint;
pub mod refusal;
pub mod sensors;
pub mod silent_audio;
pub mod sound;
pub mod still_encoders;
pub mod thermal_power;

#[cfg(test)]
mod stub_tests;
