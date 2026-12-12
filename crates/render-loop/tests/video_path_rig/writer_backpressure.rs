//! Обратное давление кодера «от потока записи»: подставной кодер перестаёт отдавать картинки, пока поток записи не
//! забрал выданные пакеты.
//!
//! # Зачем
//! Настоящий кодек (`MediaCodec`) держит ограниченное число выходных буферов: пока слив не забрал готовый пакет и не
//! отпустил буфер, новых входных картинок кодек не принимает, и камера теряет кадры «кодер занят». Если запись пакета в
//! файл тормозит, пакеты копятся, буферы кончаются, кодер занят. Стенд моделирует именно эту цепочку, а не закрывает
//! «ворота» ([`super::EncoderBusyGate`]) из писателя: «занят» наступает от ЧИСЛА неслитых пакетов.
//!
//! * [`PacketsTakenByWriter`] — счётчик: сессия кодера стенда отмечает каждый пакет, который отдала потоку записи
//!   (`poll_video_packet`).
//! * [`UnmergedPacketLimit`] — правило приёмника: показов сделано на `limit` больше, чем пакетов забрано, — `Busy`.
//!
//! Режим необязательный и по умолчанию выключен: приёмник без лимита ведёт себя так, как раньше.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Сколько пакетов поток записи уже забрал у кодера (общий счётчик сессии кодера и приёмника).
#[derive(Clone, Debug, Default)]
pub struct PacketsTakenByWriter(Arc<AtomicUsize>);

impl PacketsTakenByWriter {
    /// Поток записи забрал ещё один пакет кадра (конфигурация кодека не считается: это не кадр).
    pub fn note_packet_taken(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    /// Сколько пакетов кадров забрано к этому моменту.
    pub fn taken(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// Правило «кодер занят, пока слишком много пакетов ждёт потока записи».
#[derive(Clone, Debug)]
pub struct UnmergedPacketLimit {
    /// Наибольшее число пакетов, выданных кодером, но ещё не забранных потоком записи, при котором кодер принимает кадры.
    max_unmerged_packets: usize,
    taken: PacketsTakenByWriter,
}

impl UnmergedPacketLimit {
    /// Правило с пределом `max_unmerged_packets`; `taken` — счётчик, который ведёт сессия кодера.
    pub fn new(max_unmerged_packets: usize, taken: PacketsTakenByWriter) -> Self {
        Self {
            max_unmerged_packets,
            taken,
        }
    }

    /// Кодер сейчас занят: из `presented` показанных кадров поток записи забрал так мало, что неслитых больше предела.
    pub fn encoder_is_busy(&self, presented: usize) -> bool {
        presented.saturating_sub(self.taken.taken()) > self.max_unmerged_packets
    }
}
