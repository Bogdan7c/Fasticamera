//! Срез состояния раздачи для журнала «чёрный ящик» и тестов: включена ли, ждёт ли съёмку, сколько соединений
//! и отдано байт.

/// Фаза раздачи глазами журнала.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharingPhase {
    /// Сервера нет: тумблер выключен, приложение не на экране, нет Wi-Fi или порт не открылся.
    Off,
    /// Сервер открыт и отдаёт.
    Serving,
    /// Сервер открыт, но идёт съёмка RAW-сцены: тела файлов замерли, съёмка главнее.
    WaitingForRecording,
}

/// Срез раздачи в один момент.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharingTelemetry {
    /// Фаза.
    pub phase: SharingPhase,
    /// Соединений открыто сейчас (у выключенной раздачи — 0).
    pub connections: usize,
    /// Отдано байт тела ответов за всё время работы текущего сервера (у выключенной раздачи — 0).
    pub bytes_sent: u64,
}

impl SharingTelemetry {
    /// Раздача выключена.
    pub const OFF: Self = Self {
        phase: SharingPhase::Off,
        connections: 0,
        bytes_sent: 0,
    };

    /// Меняется ли то, что журнал считает «сменой»: фаза или число соединений. Счётчик байт растёт на каждой
    /// передаче и сменой не считается (иначе журнал заполнился бы строками о каждом шаге).
    pub fn differs_for_journal(&self, other: &Self) -> bool {
        self.phase != other.phase || self.connections != other.connections
    }
}
