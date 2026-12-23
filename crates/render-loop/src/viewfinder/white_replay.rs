//! Повтор записанной сцены глазами белой на потоке рендера (только ПК, sim-11): то, что приложение говорит бэкенду,
//! когда камера симулятора играет запись.

use shell_contract::white_schedule::SharedWhiteExchangeSchedule;

/// Камера уже шла, когда начиналась запись: её белую продолжают, а не открывают. Если прогон идёт в темпе телефона,
/// вопросы и указания видны рендеру по кадрам записи.
#[derive(Debug, Clone, Default)]
pub struct WhiteReplay {
    /// `None` — прогон в своём темпе.
    pub schedule: Option<SharedWhiteExchangeSchedule>,
}
