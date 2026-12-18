//! Чтение кадров процессором: желание потребителя и решение потока на каждое начало потока (E100).
//!
//! Чтение кадра процессором (`AIMAGE_FORMAT_RAW*` + `AHardwareBuffer_lock`) требует иных флагов
//! использования буфера у `AImageReader`, а значит задаётся при СОЗДАНИИ reader-а, не на лету.
//! Поэтому решение живёт рядом с планом пула в ответе на `begin_stream`: пул и флаг reader-а
//! принимаются как одно решение.
//!
//! * [`CpuReadWanted`] — желание владельца потока (сцена «RAW Scene» включена или нет). Вступает в силу
//!   со следующего `begin_stream` (как `set_video_pool_demand`): идущий поток не пересобирается.
//! * [`CpuRead`] — решение, которое поток вернул камере вместе с планом пула; камера создаёт reader
//!   с чтением процессором, только если решено [`CpuRead::Enabled`].

use serde::Serialize;

/// Что владелец потока хочет на следующий и все последующие потоки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuReadWanted {
    /// Кадры читает только видеокарта (как всегда вне записи сцены).
    #[default]
    No,
    /// Кадры должен уметь читать и процессор (рекордер сцены копирует их в память).
    Yes,
}

/// Решение потока для одного создания reader-а: читать ли кадры процессором.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuRead {
    /// Reader создаётся без чтения процессором.
    #[default]
    Disabled,
    /// Reader создаётся с чтением процессором.
    Enabled,
}

impl CpuRead {
    /// Решение для заданного желания: «хочу» превращается в «включено» ровно на этот поток.
    pub(crate) const fn decided_for(wanted: CpuReadWanted) -> Self {
        match wanted {
            CpuReadWanted::No => Self::Disabled,
            CpuReadWanted::Yes => Self::Enabled,
        }
    }

    /// Включено ли чтение процессором.
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}
