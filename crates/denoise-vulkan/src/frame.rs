//! Что владелец слоя сообщает о кадре ДО записи ([`TemporalFrameFacts`]) и что слой отвечает после
//! ([`TemporalOutcome`]).

use camera_contract::frame_passport::FrameSequence;
use camera_motion::StreamKey;
use denoise_model::anchored::AlignmentReference;
use denoise_model::{FoldAlignment, FrameAlignment, FrameExposure, FrameFacts, NoiseThresholds, RestartReason};

/// Факты кадра для учёта памяти (`denoise_model::MemoryLedger`): владелец собирает их из паспорта кадра, источника
/// модели шума и модуля движения и подаёт через `TemporalDenoiser::prepare_frame` перед записью кадра.
///
/// Шов V4 (`MosaicStageFrame`) знает только поколение потока и номер кадра; учёту нужен полный ключ потока
/// (камера + эпоха), поэтому он приходит здесь. Номер кадра — в обоих местах: слой отказывает, если они
/// разошлись (факты другого кадра).
#[derive(Debug, Clone, PartialEq)]
pub struct TemporalFrameFacts {
    pub stream: StreamKey,
    pub sequence: FrameSequence,
    pub noise: NoiseThresholds,
    /// Как опорный или прошлый кадр лёг на этот, в координатах плоскости (относительно `alignment_reference`).
    pub alignment: FrameAlignment,
    /// К какому кадру относится `alignment`: к предыдущему (`PreviousFrame`) или прямо к опорному кадру
    /// текущей памяти (`AnchorFrame`, убирает накопленный дрейф в опорной памяти).
    pub alignment_reference: AlignmentReference,
    pub exposure: FrameExposure,
}

impl TemporalFrameFacts {
    /// Факты в форме учёта.
    pub(crate) fn as_ledger_facts(&self) -> FrameFacts<'_> {
        FrameFacts {
            stream: &self.stream,
            sequence: self.sequence,
            noise: &self.noise,
            alignment: &self.alignment,
            exposure: self.exposure,
        }
    }
}

/// Почему слой не записал кадр (ни одной команды; память и учёт не тронуты).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemporalRefusal {
    /// Факты кадра не поданы (`prepare_frame` не звали после прошлого кадра).
    FactsMissing,
    /// Поданы факты другого кадра.
    FactsForAnotherFrame { prepared: u64, frame: u64 },
    /// Размер плоскости не тот, под который создан слой.
    ExtentMismatch { expected: (u32, u32), actual: (u32, u32) },
    /// Плоскости разложены не под режим слоя (`MosaicStage::access`).
    WrongPlaneLayout,
    /// Режим «чтение соседей», а вход, черновик и выход — не три разных буфера (стадия гонялась бы сама с собой).
    NeighbourPlanesShared,
    /// Буфер плоскости меньше кадра.
    PlaneTooSmall { needed_bytes: u64, actual_bytes: u64 },
    /// Слот кадра вне колец слоя.
    FrameSlotOutOfRange { slot: usize, slots: usize },
    /// Текущий вариант не поддерживается выбранной формой памяти (`Anchored` работает только с проверкой шума).
    UnsupportedVariantForMemoryForm,
}

impl std::fmt::Display for TemporalRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FactsMissing => write!(formatter, "временной слой: факты кадра не поданы"),
            Self::FactsForAnotherFrame { prepared, frame } => {
                write!(
                    formatter,
                    "временной слой: факты кадра {prepared}, а записывается кадр {frame}"
                )
            }
            Self::ExtentMismatch { expected, actual } => {
                write!(
                    formatter,
                    "временной слой создан под {expected:?}, а плоскость {actual:?}"
                )
            }
            Self::WrongPlaneLayout => write!(formatter, "временной слой: плоскости разложены не под его режим"),
            Self::NeighbourPlanesShared => write!(
                formatter,
                "временной слой: в режиме «чтение соседей» вход, черновик и выход должны быть разными буферами"
            ),
            Self::PlaneTooSmall {
                needed_bytes,
                actual_bytes,
            } => write!(
                formatter,
                "временной слой: буфер плоскости {actual_bytes} байт, нужно {needed_bytes}"
            ),
            Self::FrameSlotOutOfRange { slot, slots } => {
                write!(formatter, "временной слой: слот {slot} вне 0..{slots}")
            }
            Self::UnsupportedVariantForMemoryForm => {
                write!(
                    formatter,
                    "временной слой: выбранный вариант не поддерживается формой памяти"
                )
            }
        }
    }
}

/// Что слой сделал с последним кадром, который ему дали записать.
#[derive(Debug, Clone, PartialEq)]
pub enum TemporalOutcome {
    /// Кадров ещё не было.
    NoFrameYet,
    /// Память начата с этого кадра: выход = вход бит-в-бит; причина — от учёта (в том числе «нет модели шума»,
    /// «движение не известно»).
    Restarted(RestartReason),
    /// Кадр сложен с памятью.
    Folded {
        alignment: FoldAlignment,
        /// Кадров пропущено между памятью и этим кадром (DN29: дыра переносится, но называется).
        skipped_frames: u64,
    },
    /// Кадр не записан (см. причину); память и учёт не тронуты.
    Refused(TemporalRefusal),
    /// Запись команд не удалась ПОСЛЕ решения учёта: память в неизвестном состоянии, учёт попросил сброс
    /// (`MemoryResetCause::ProcessingFailed`) — следующий кадр начнёт память заново.
    Failed,
}
