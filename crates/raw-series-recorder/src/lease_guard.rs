//! Страж лизинга: кадр камеры возвращается на ЛЮБОМ пути, включая раннюю ошибку и панику записи.

use raw_frame_stream::RawFrameLease;

/// Держит лизинг до явного возврата; если до него не дошли (ошибка, паника при развороте
/// стека), в `Drop` возвращает кадр как неиспользованный. Выброшенный лизинг — утечка буфера
/// камеры (решение 43), поэтому страж обязателен для каждого вынутого из очереди кадра.
pub(crate) struct LeaseGuard {
    lease: Option<RawFrameLease>,
}

impl LeaseGuard {
    pub(crate) fn new(lease: RawFrameLease) -> Self {
        Self { lease: Some(lease) }
    }

    /// Лизинг для чтения (паспорт, буфер). Пока страж не вернул кадр, лизинг всегда есть.
    pub(crate) fn lease(&self) -> &RawFrameLease {
        // Лизинг убирается только в `give_back_unused`, который забирает `self` целиком, поэтому
        // у живого стража поле заполнено; пустое значение здесь — нарушение инварианта типа.
        match &self.lease {
            Some(lease) => lease,
            None => unreachable!("страж лизинга без лизинга"),
        }
    }

    /// Возвращает кадр камере: GPU его не касался, а процессор уже прочитал байты.
    pub(crate) fn give_back_unused(mut self) {
        if let Some(lease) = self.lease.take() {
            lease.release_unused();
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            lease.release_unused();
        }
    }
}
