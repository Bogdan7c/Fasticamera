//! Порты прогона записанной сцены на ПК (`sim-10`): действия человека, список действий сцены, режим, запись и журнал.
//!
//! # Роли
//! * [`HumanActionPort`] — подаёт действия ТЕМ ЖЕ входом, что экран (FR41): движок камеры, канал объектива,
//!   хранилище настроек, а где действие принадлежит экрану (запись, фото в записи, вид) — канал входа экрана;
//! * [`scheduled_actions`] — читает действия из каталога сцены и ставит каждое перед кадром материала;
//! * [`RunDirector`] — режим экрана, готовность, запись видео и журнал прогона по названному пути.
//!
//! Порты получают у собранного приложения ([`crate::app_assembly::AssembledApp`]); ручки дёшево клонируются и
//! отдаются потоку-участнику водителя. Только ПК: на Android модуля нет.
//!
//! # Потоки
//! [`HumanActionPort::apply`] не ждёт (водитель зовёт его на стоящих часах). Методы [`RunDirector`], которые ждут
//! записи, ждут только через `shell_contract::turns`.

mod action;
mod camera_apply;
mod decode;
mod director;
#[cfg(test)]
mod look_tests;
mod port;
mod schedule;
mod screen_remote;

#[cfg(test)]
mod tests;

pub use action::{ActionOutcome, HumanAction};
pub use director::{Readiness, RunDirector, RunJournalError, RunMode};
pub use port::HumanActionPort;
pub(crate) use port::ReplayParts;
pub use schedule::{SceneActionsError, ScheduledAction, scheduled_actions};
pub(crate) use screen_remote::{ScreenHandle, ScreenRemote};

/// Слова журнала, которые встречаются в сигнатурах портов: инструменту не нужно тянуть `frame-journal` ради них.
pub use frame_journal::{EndOutcome, JournalLayer, LayerSet, RecordOrigin, RunCloseOutcome, RunOpenOutcome};
