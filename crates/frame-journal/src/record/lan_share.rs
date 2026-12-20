//! Состояние раздачи сцен по Wi-Fi (событие `lan_share`, sim-05).
//!
//! Раздача сцен на ПК занимает процессор, сеть и накопитель телефона в то же время, когда идёт обычное видео или
//! съёмка RAW-сцены. Без названия в журнале любую просадку видео в такой момент нельзя было бы объяснить: журнал
//! видел бы просадку, но не видел бы виновника. Поэтому приложение пишет по событию на каждую смену состояния
//! раздачи (включили, выключили, раздача замерла ради съёмки) и по событию на открытие и закрытие соединения.
//!
//! Это отдельный ВИД события, а не новое слово в чужом закрытом словаре: новое слово закрытого словаря растит версию
//! схемы журнала, а новый вид события — нет (инструмент на ПК неизвестные виды событий и так принимает). Номер схемы
//! (`SCHEMA_VERSION` в `writer/header.rs`) этим событием не меняется.
//!
//! Событие читается обратно: [`LanShareState::parse_line`] разбирает целую строку журнала. Так приложение и
//! инструмент проверяют, что записанное не искажено, а неверное слово фазы или пропавшее поле отвергаются, а не
//! молча превращаются в значение по умолчанию.

use serde::{Deserialize, Serialize};

use super::EventRecord;

/// Фаза раздачи сцен (`lan_share.phase`). Словарь закрытый: новое слово — отдельное решение со своей версией.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanSharePhase {
    /// Раздача выключена: сервер не принимает соединений.
    Off,
    /// Раздача включена и отдаёт: ответы идут на ПК.
    Serving,
    /// Раздача включена, но идёт съёмка RAW-сцены: тела файлов замерли, съёмка главнее раздачи.
    WaitingForRecording,
}

/// Состояние раздачи на момент события: фаза плюс два счётчика сервера.
///
/// Это прочитанная обратно форма события [`EventRecord::lan_share`]; на горячем пути приложение её не строит —
/// оно зовёт конструктор события напрямую.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct LanShareState {
    /// Фаза раздачи.
    pub phase: LanSharePhase,
    /// Сколько соединений открыто сейчас.
    pub connections: u32,
    /// Сколько байт тела ответов отдано за всё время работы сервера (накопительно, не за интервал).
    pub bytes_sent: u64,
}

impl EventRecord {
    /// Раздача сцен в состоянии `phase`: открыто `connections` соединений, за всё время работы сервера отдано
    /// `bytes_sent` байт тела ответов.
    pub fn lan_share(phase: LanSharePhase, connections: u32, bytes_sent: u64) -> Self {
        Self::LanShare {
            phase,
            connections,
            bytes_sent,
        }
    }
}

impl LanShareState {
    /// Читает строку журнала `{"t":..,"k":"event","event":"lan_share",...}` обратно: метка времени (BOOTTIME, нс)
    /// и состояние раздачи.
    ///
    /// Любая другая строка журнала (другой вид, другое событие) — [`LanShareParseError::NotLanShare`]. Строка
    /// `lan_share` с неизвестным словом фазы, без одного из полей или с полем не того типа —
    /// [`LanShareParseError::Malformed`].
    pub fn parse_line(line: &str) -> Result<(u64, Self), LanShareParseError> {
        /// Конверт строки: метка времени и то, что за запись.
        #[derive(Deserialize)]
        struct Envelope<'a> {
            t: u64,
            #[serde(borrow)]
            k: std::borrow::Cow<'a, str>,
            #[serde(borrow, default)]
            event: Option<std::borrow::Cow<'a, str>>,
        }
        let envelope: Envelope<'_> = serde_json::from_str(line).map_err(LanShareParseError::Malformed)?;
        let is_lan_share = envelope.k == "event" && envelope.event.as_deref() == Some("lan_share");
        if !is_lan_share {
            return Err(LanShareParseError::NotLanShare {
                kind: envelope.k.into_owned(),
                event: envelope.event.map(std::borrow::Cow::into_owned),
            });
        }
        // Тело читается прямо в структуру: поля `t`, `k` и `event` для неё лишние и пропускаются.
        let state: Self = serde_json::from_str(line).map_err(LanShareParseError::Malformed)?;
        Ok((envelope.t, state))
    }
}

/// Строка журнала не читается как событие `lan_share`.
#[derive(Debug, thiserror::Error)]
pub enum LanShareParseError {
    /// Не JSON, нет `t`/`k`, неизвестное слово фазы, нет одного из полей события или поле не того типа.
    #[error("malformed lan_share journal line: {0}")]
    Malformed(serde_json::Error),
    /// Это другая запись журнала: вид `kind` и (если это событие) его имя `event`.
    #[error("journal line `{kind}`/{event:?} is not a lan_share event")]
    NotLanShare { kind: String, event: Option<String> },
}
