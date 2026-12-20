//! Счётчики сервера: что видит приложение в строке состояния и что проверяют тесты.

use std::sync::atomic::{AtomicU64, Ordering};

/// Снимок счётчиков.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShareStats {
    /// Соединений открыто сейчас.
    pub active_connections: usize,
    /// Принято соединений за всё время (отвергнутые не считаются).
    pub accepted_connections: u64,
    /// Отвергнуто из-за предела числа соединений (ответ 503).
    pub rejected_connections: u64,
    /// Отвергнуто из-за чужого (не частного) адреса.
    pub rejected_peers: u64,
    /// Отдано байт тела ответов всего. Считаются целиком отправленные шаги: шаг, оборванный
    /// ошибкой, в счёт не попадает (сколько ушло до обрыва, система не сообщает).
    pub bytes_sent: u64,
}

/// Живые счётчики; пишут потоки сервера, читает `LanShareServer::stats`.
#[derive(Debug, Default)]
pub(crate) struct StatsCounters {
    accepted_connections: AtomicU64,
    rejected_connections: AtomicU64,
    rejected_peers: AtomicU64,
    bytes_sent: AtomicU64,
}

impl StatsCounters {
    pub(crate) fn record_accepted(&self) {
        self.accepted_connections.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_rejected_connection(&self) {
        self.rejected_connections.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_rejected_peer(&self) {
        self.rejected_peers.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_bytes_sent(&self, bytes: u64) {
        self.bytes_sent.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Снимок; число активных соединений приходит от реестра, который им владеет.
    pub(crate) fn snapshot(&self, active_connections: usize) -> ShareStats {
        ShareStats {
            active_connections,
            accepted_connections: self.accepted_connections.load(Ordering::Relaxed),
            rejected_connections: self.rejected_connections.load(Ordering::Relaxed),
            rejected_peers: self.rejected_peers.load(Ordering::Relaxed),
            bytes_sent: self.bytes_sent.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_reports_every_counter_separately() {
        let counters = StatsCounters::default();
        counters.record_accepted();
        counters.record_accepted();
        counters.record_rejected_connection();
        counters.record_rejected_peer();
        counters.record_rejected_peer();
        counters.record_rejected_peer();
        counters.record_bytes_sent(10);
        counters.record_bytes_sent(32);
        let snapshot = counters.snapshot(4);
        assert_eq!(
            snapshot,
            ShareStats {
                active_connections: 4,
                accepted_connections: 2,
                rejected_connections: 1,
                rejected_peers: 3,
                bytes_sent: 42,
            }
        );
    }
}
