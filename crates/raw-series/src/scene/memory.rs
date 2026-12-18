//! Память алгоритмов на старте сцены: что сбросили и на каком кадре, что оставили и почему (E99, FR81, FR87).
//!
//! Сцена начинается с нуля: рендер сбрасывает память своих алгоритмов перед первым кадром сцены, и порт на ПК
//! делает то же на том же кадре. Здесь — опись этого: у каждого владельца памяти одна строка, либо «сброшена
//! на таком-то кадре», либо «оставлена, потому что…».
//!
//! Владелец памяти — строка-идентификатор, а не перечисление: алгоритмы будут переписаны (FR76), и формат не
//! должен меняться вместе с ними.

use std::fmt;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use serde::{Deserialize, Serialize};

use super::segment::SceneStream;

/// Сколько символов в идентификаторе владельца памяти.
const MAX_OWNER_CHARS: usize = 64;

/// Кадр сцены в ссылке: поток, номер кадра камеры и метка. Номер кадра камеры у каждой камеры свой, поэтому
/// один он кадра не называет.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneFrameRef {
    pub stream: SceneStream,
    pub sequence: FrameSequence,
    pub sensor_timestamp: SensorTimestamp,
}

/// Владелец памяти: `[a-z][a-z0-9_]{0,63}`, например `denoise_history`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct MemoryOwner(String);

/// Идентификатор владельца памяти не годится.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("владелец памяти «{0}»: строчная латинская буква, затем до 63 строчных букв, цифр или «_»")]
pub struct InvalidMemoryOwner(String);

impl MemoryOwner {
    pub fn new(owner: impl Into<String>) -> Result<Self, InvalidMemoryOwner> {
        let owner = owner.into();
        let mut bytes = owner.bytes();
        let starts_well = bytes.next().is_some_and(|first| first.is_ascii_lowercase());
        let is_valid = starts_well
            && owner.len() <= MAX_OWNER_CHARS
            && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
        if is_valid {
            Ok(Self(owner))
        } else {
            Err(InvalidMemoryOwner(owner))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MemoryOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Чтение идёт через [`MemoryOwner::new`]: чужой манифест не вносит в описи произвольные строки.
impl<'de> Deserialize<'de> for MemoryOwner {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// Память этого владельца сброшена перед `frame`: с него она набирается заново.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryReset {
    pub owner: MemoryOwner,
    pub frame: SceneFrameRef,
}

/// Почему память не сбрасывали.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptReason {
    /// Это вход, а не память алгоритма: выбор человека или показание телефона (белое, точка замера, поправка).
    Input,
}

/// Память этого владельца оставлена как есть.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryKept {
    pub owner: MemoryOwner,
    pub reason: KeptReason,
}

/// Опись памяти сцены.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum SceneMemory {
    /// Никто не записал: серия версии 1, сцена, в которой опись не вели, и сцена без итога (опись пишется в
    /// итоговый манифест).
    #[default]
    NotRecorded,
    Recorded {
        reset: Vec<MemoryReset>,
        kept: Vec<MemoryKept>,
    },
}

/// Владелец уже есть в описи: у памяти одна строка.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwnerAlreadyRecorded;

impl SceneMemory {
    /// Владелец, о котором опись уже что-то говорит.
    fn knows(&self, owner: &MemoryOwner) -> bool {
        match self {
            Self::NotRecorded => false,
            Self::Recorded { reset, kept } => {
                reset.iter().any(|entry| &entry.owner == owner) || kept.iter().any(|entry| &entry.owner == owner)
            }
        }
    }

    /// Достаёт списки описи; у «не записано» они пусты. Первая запись превращает «не записано» в опись.
    fn take_lists(&mut self) -> (Vec<MemoryReset>, Vec<MemoryKept>) {
        match std::mem::take(self) {
            Self::Recorded { reset, kept } => (reset, kept),
            Self::NotRecorded => (Vec::new(), Vec::new()),
        }
    }

    pub(super) fn record_reset(&mut self, reset: MemoryReset) -> Result<(), OwnerAlreadyRecorded> {
        if self.knows(&reset.owner) {
            return Err(OwnerAlreadyRecorded);
        }
        let (mut resets, kept) = self.take_lists();
        resets.push(reset);
        *self = Self::Recorded { reset: resets, kept };
        Ok(())
    }

    pub(super) fn record_kept(&mut self, kept: MemoryKept) -> Result<(), OwnerAlreadyRecorded> {
        if self.knows(&kept.owner) {
            return Err(OwnerAlreadyRecorded);
        }
        let (reset, mut kept_list) = self.take_lists();
        kept_list.push(kept);
        *self = Self::Recorded { reset, kept: kept_list };
        Ok(())
    }

    /// Сбросы описи; у «не записано» их нет.
    pub fn resets(&self) -> &[MemoryReset] {
        match self {
            Self::Recorded { reset, .. } => reset,
            Self::NotRecorded => &[],
        }
    }

    /// Оставленная память описи; у «не записано» её нет.
    pub fn kept(&self) -> &[MemoryKept] {
        match self {
            Self::Recorded { kept, .. } => kept,
            Self::NotRecorded => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_is_a_lowercase_identifier() {
        for bad in [
            "",
            "Denoise",
            "1denoise",
            "_x",
            "de-noise",
            "шум",
            "a b",
            &"a".repeat(65),
        ] {
            assert!(MemoryOwner::new(bad).is_err(), "«{bad}» принято");
            assert!(
                serde_json::from_value::<MemoryOwner>(serde_json::json!(bad)).is_err(),
                "«{bad}» прочитано"
            );
        }
        for good in ["a", "denoise_history", "ae2", &"a".repeat(64)] {
            assert!(MemoryOwner::new(good).is_ok(), "«{good}» отвергнуто");
        }
    }
}
