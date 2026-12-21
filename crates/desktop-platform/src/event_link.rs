//! Отзываемая связь с очередью событий оболочки.
//!
//! Зачем. Маршрутизатор приложения кончается, когда закрыты ВСЕ отправители очереди. На ПК событиями пишут не
//! только окно и агент, но и службы внутри самого приложения (отказы команд, ответ ввода текста): держи они свои
//! копии отправителя, очередь не закрылась бы никогда — службы живут, пока жив маршрутизатор, а он ждёт их.
//! Поэтому у платформы ПК один настоящий отправитель, и все пишут через эту связь; остановка приложения
//! ([`EventLink::revoke`]) отзывает его разом, маршрутизатор дочитывает очередь и кончается.
//!
//! После отзыва отправка отвечает [`SendOutcome::ReceiverGone`] — тем же ответом, что дала бы очередь без
//! получателя: вызывающий различает «не принято» и «приложение остановлено» по тому же контракту.

use std::sync::{Arc, PoisonError, RwLock};

use shell_contract::event::ShellEvent;
use shell_contract::event_queue::{SendOutcome, ShellEventSender, ShellQueueStats};

/// Что лежит за связью.
#[derive(Debug)]
enum LinkState {
    /// Отправитель жив.
    Open(ShellEventSender),
    /// Отозван; счётчики очереди на момент отзыва (диагностика видит итог, а не нули).
    Revoked(ShellQueueStats),
}

/// Связь с очередью событий: клонируется, отзывается один раз для всех клонов.
#[derive(Debug, Clone)]
pub struct EventLink {
    state: Arc<RwLock<LinkState>>,
}

impl EventLink {
    /// Связь поверх единственного отправителя очереди платформы.
    pub fn new(sender: ShellEventSender) -> Self {
        Self {
            state: Arc::new(RwLock::new(LinkState::Open(sender))),
        }
    }

    /// Отправляет событие (не блокируясь, как сама очередь). Отозвана — `ReceiverGone`.
    pub fn send(&self, event: ShellEvent) -> SendOutcome {
        match &*self.state.read().unwrap_or_else(PoisonError::into_inner) {
            LinkState::Open(sender) => sender.send(event),
            LinkState::Revoked(_) => SendOutcome::ReceiverGone,
        }
    }

    /// Счётчики очереди (после отзыва — на момент отзыва).
    pub fn stats(&self) -> ShellQueueStats {
        match &*self.state.read().unwrap_or_else(PoisonError::into_inner) {
            LinkState::Open(sender) => sender.stats(),
            LinkState::Revoked(stats) => *stats,
        }
    }

    /// Отзывает отправителя для всех клонов: очередь закрывается, когда его последняя копия уходит отсюда.
    pub fn revoke(&self) {
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        if let LinkState::Open(sender) = &*state {
            let stats = sender.stats();
            // Старое состояние с отправителем уничтожается здесь, под замком: отправка параллельно не начнётся.
            *state = LinkState::Revoked(stats);
        }
    }

    /// Отозвана ли связь.
    pub fn is_revoked(&self) -> bool {
        matches!(
            &*self.state.read().unwrap_or_else(PoisonError::into_inner),
            LinkState::Revoked(_)
        )
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "в тестах падение — способ сообщить о провале"
    )]

    use shell_contract::event_queue::{ReceiveError, ShellQueueConfig, shell_event_channel};

    use super::*;

    #[test]
    fn revoking_one_clone_closes_the_queue_for_the_receiver_and_every_clone() {
        let (sender, receiver) = shell_event_channel(ShellQueueConfig::default()).unwrap();
        let link = EventLink::new(sender);
        let service_copy = link.clone();
        assert_eq!(service_copy.send(ShellEvent::Resumed), SendOutcome::Delivered);
        assert!(matches!(receiver.try_recv(), Ok(ShellEvent::Resumed)));

        link.revoke();
        assert!(service_copy.is_revoked());
        assert_eq!(service_copy.send(ShellEvent::Paused), SendOutcome::ReceiverGone);
        // Отправителей не осталось: получатель видит конец очереди (так кончается маршрутизатор).
        assert_eq!(receiver.try_recv().unwrap_err(), ReceiveError::SendersGone);
    }

    #[test]
    fn counters_survive_revocation() {
        let (sender, _receiver) = shell_event_channel(ShellQueueConfig::default()).unwrap();
        let link = EventLink::new(sender);
        link.send(ShellEvent::Resumed);
        link.send(ShellEvent::Paused);
        let before = link.stats();
        link.revoke();
        link.revoke();
        assert_eq!(link.stats(), before, "после отзыва — счётчики на момент отзыва");
        assert_eq!(before.delivered, 2);
    }
}
