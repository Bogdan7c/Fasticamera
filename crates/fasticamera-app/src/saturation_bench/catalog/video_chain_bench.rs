//! Выбор режима видеоцепочки `16b` для строк каталога: сетка выхода, шумодав, основа тона и цветовой хвост.
//!
//! Вынесено из `catalog.rs` (предел размера модуля); имена по-прежнему доступны как `catalog::VideoChainBench*`.

use serde::Serialize;

use super::{BenchInlineAlignment, FusedSpatialBenchMode};

/// Целевая сетка выхода видео-конвейера `16b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoChainBenchGrid {
    Uhd4k,
    Fhd1080p,
    Hd720p,
}

/// Конфигурация шумодава для работы `video_chain_16b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "denoise_state", rename_all = "snake_case")]
pub enum VideoChainBenchDenoise {
    Off,
    Active {
        spatial: FusedSpatialBenchMode,
        align: BenchInlineAlignment,
    },
}

/// Основа тона для работы `video_lut_parity` / `video_chain_16b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoChainBenchToneBase {
    Agx,
    Aces,
    Filmic,
    Legacy,
}

/// Режим цветового хвоста внутри `VideoFastIsp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoChainBenchColorMode {
    DualLut65,
    Exact,
}
