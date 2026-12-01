//! Кадры RAW работы стенда, у которой может быть стадия над мозаикой (пакет G1): один кадр по кругу (как у прежних
//! работ) или серия ([`super::sequence`]), и как снимать отпечаток выхода.

use camera_contract::geometry::PixelSize;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;

use super::bench_stage::{PlaneShift, PreviousFrameShift, SequenceFrameFacts};
use super::error::SaturationWorkError;
use super::scene::{SceneContent, synthesize_raw10};
use super::sequence::{SequenceConfig, synthesize_sequence};
use super::source::{RawFrameHolder, synthetic_raw10_holder};
use crate::quality::StreamGeneration;

/// Поколение потока кадров окна замера.
pub(crate) const WINDOW_STREAM: StreamGeneration = StreamGeneration(1);
/// Поколение потока кадров отпечатка: новый поток — память стадии из окна для неё чужая (вдобавок к явному сбросу).
pub(crate) const DIGEST_STREAM: StreamGeneration = StreamGeneration(2);
/// Кадров отпечатка по умолчанию: два круга серии по умолчанию (память стадии успевает наполниться и пройти круг).
pub const DEFAULT_DIGEST_FRAMES: u32 = 16;

/// Какие кадры RAW гонит работа.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BenchFrames {
    /// Один синтетический кадр по кругу с содержимым `content` конфига работы (как у прежних работ; отпечатки прежние).
    RepeatedContent,
    /// Серия разных кадров со сдвигом и шумом (строки со стадией).
    Sequence(SequenceConfig),
}

/// Как снимается отпечаток выхода после окна замера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestRecipe {
    /// Картинка последнего кадра окна (как у прежних работ). Годится, только если выход не зависит от числа кадров окна
    /// (без стадии или со стадией без памяти — но второе работа не знает, поэтому со стадией не принимается).
    LastWindowFrame,
    /// После окна: сброс памяти стадии и РОВНО `frames` блокирующих кадров с кадра 0 серии на новом потоке; отпечаток —
    /// выход последнего из них. Детерминирован при любой длине окна.
    DeterministicTail {
        /// Сколько кадров прогнать (≥ 1).
        frames: u32,
    },
}

impl DigestRecipe {
    /// Отпечаток со стадией по умолчанию.
    pub const DEFAULT_TAIL: Self = Self::DeterministicTail {
        frames: DEFAULT_DIGEST_FRAMES,
    };
}

/// Проверка сочетания «стадия, кадры, отпечаток» (без GPU): у стадии с памятью выход окна зависит от длины окна и от
/// того, совпадает ли кадр с памятью, поэтому строка со стадией обязана идти на серии и с детерминированным отпечатком.
pub(crate) fn check_stage_frames(
    stage_present: bool,
    frames: &BenchFrames,
    digest: DigestRecipe,
) -> Result<(), SaturationWorkError> {
    if let BenchFrames::Sequence(sequence) = frames {
        sequence.validate()?;
    }
    if let DigestRecipe::DeterministicTail { frames: 0 } = digest {
        return Err(SaturationWorkError::invalid_config(
            "отпечаток из 0 кадров: нечего читать",
        ));
    }
    if stage_present {
        if !matches!(frames, BenchFrames::Sequence(_)) {
            return Err(SaturationWorkError::invalid_config(
                "строка со стадией на одном повторяющемся кадре: временная стадия вырождена (нужна серия BenchFrames::Sequence)",
            ));
        }
        if digest == DigestRecipe::LastWindowFrame {
            return Err(SaturationWorkError::invalid_config(
                "строка со стадией с отпечатком «последний кадр окна»: выход зависит от длины окна (нужен DeterministicTail)",
            ));
        }
    }
    Ok(())
}

/// Кадры, загруженные на GPU, и факты серии. Держатели живут, пока жив набор (GPU читает их память).
pub(crate) struct FrameSet {
    sources: Vec<MosaicSource>,
    _holders: Vec<Box<dyn RawFrameHolder>>,
    /// `None` — один повторяющийся кадр (фактов серии нет).
    sequence: Option<SequenceConfig>,
    gpu_bytes: u64,
}

impl FrameSet {
    /// Синтезирует и загружает кадры (до окна замера).
    pub(crate) fn synthesize(
        context: &GpuContext,
        frames: &BenchFrames,
        content: SceneContent,
        size: PixelSize,
        row_padding_bytes: u32,
    ) -> Result<Self, SaturationWorkError> {
        let (raw_frames, sequence) = match frames {
            BenchFrames::RepeatedContent => (vec![synthesize_raw10(size, content, row_padding_bytes)?], None),
            BenchFrames::Sequence(config) => (synthesize_sequence(config, size, row_padding_bytes)?, Some(*config)),
        };
        let gpu_bytes = raw_frames.iter().map(|frame| frame.bytes.len() as u64).sum();
        let holders = raw_frames
            .iter()
            .map(|frame| synthetic_raw10_holder(context, frame))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self::from_holders(holders, sequence, gpu_bytes))
    }

    /// Один кадр вызывающего (его память — его держатель; `gpu_bytes` — её размер).
    pub(crate) fn single(holder: Box<dyn RawFrameHolder>, gpu_bytes: u64) -> Self {
        Self::from_holders(vec![holder], None, gpu_bytes)
    }

    fn from_holders(holders: Vec<Box<dyn RawFrameHolder>>, sequence: Option<SequenceConfig>, gpu_bytes: u64) -> Self {
        Self {
            sources: holders.iter().map(|holder| holder.source()).collect(),
            _holders: holders,
            sequence,
            gpu_bytes,
        }
    }

    /// Все источники (проверка размера).
    pub(crate) fn sources(&self) -> &[MosaicSource] {
        &self.sources
    }

    /// Источник кадра с номером `frame_index` (по кругу серии).
    pub(crate) fn source_for(&self, frame_index: u64) -> MosaicSource {
        self.sources[(frame_index % self.sources.len() as u64) as usize]
    }

    /// Байт памяти кадров на GPU (упакованные RAW10 всех кадров).
    pub(crate) fn gpu_bytes(&self) -> u64 {
        self.gpu_bytes
    }

    /// Факты кадра `frame_index` потока `stream` (`None` — кадр один, фактов серии нет).
    pub(crate) fn facts_for(&self, frame_index: u64, stream: StreamGeneration) -> Option<SequenceFrameFacts> {
        let config = self.sequence?;
        let length = config.frames as u64;
        let current = (frame_index % length) as usize;
        let previous = ((frame_index + length - 1) % length) as usize;
        let offset = config.offset_of(current);
        Some(SequenceFrameFacts {
            frame_in_sequence: current,
            sequence_length: config.frames,
            to_previous_frame: if frame_index == 0 {
                PreviousFrameShift::StreamStart
            } else {
                PreviousFrameShift::Known(PlaneShift::target_to_reference(offset, config.offset_of(previous)))
            },
            to_sequence_start: offset,
            exposure_relative_to_start: config.exposure.relative_to_start(current),
            previous_exposure_relative_to_start: config.exposure.relative_to_start(previous),
            noise: config.noise.facts(),
            stream,
            sequence: frame_index,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saturation::sequence::{ExposureStep, SequenceExposure};

    fn sequence_frames(config: SequenceConfig) -> FrameSet {
        FrameSet {
            sources: Vec::new(),
            _holders: Vec::new(),
            sequence: Some(config),
            gpu_bytes: 0,
        }
    }

    #[test]
    fn facts_wrap_the_circle_start_the_stream_once_and_give_shifts_and_exposure_of_both_frames() {
        let config = SequenceConfig {
            exposure: SequenceExposure::StepAt(ExposureStep {
                first_frame: 3,
                ratio: 0.5,
            }),
            ..SequenceConfig::default()
        };
        let frames = sequence_frames(config);
        let first = frames.facts_for(0, WINDOW_STREAM).unwrap();
        assert_eq!(first.to_previous_frame, PreviousFrameShift::StreamStart);
        assert_eq!(first.to_sequence_start, PlaneShift::ZERO);
        assert_eq!((first.stream, first.sequence), (WINDOW_STREAM, 0));
        // Кадр 9 потока — кадр 1 круга; его прошлый — кадр 0 круга (не начало потока).
        let ninth = frames.facts_for(9, WINDOW_STREAM).unwrap();
        assert_eq!((ninth.frame_in_sequence, ninth.sequence), (1, 9));
        assert_eq!(
            ninth.to_previous_frame,
            PreviousFrameShift::Known(config.offset_of(1)),
            "сдвиг «кадр 1 → кадр 0» — сдвиг кадра 1 от начала"
        );
        // Кадр 8 потока — снова кадр 0 круга: прошлый — последний кадр круга, шаг назад по кругу.
        let wrapped = frames.facts_for(8, WINDOW_STREAM).unwrap();
        assert_eq!(wrapped.frame_in_sequence, 0);
        assert_eq!(
            wrapped.to_previous_frame,
            PreviousFrameShift::Known(PlaneShift::target_to_reference(PlaneShift::ZERO, config.offset_of(7)))
        );
        // Ступень экспозиции: кадр 3 темнее своего прошлого; кадр 0 после круга — снова светлее прошлого.
        let step = frames.facts_for(3, WINDOW_STREAM).unwrap();
        assert_eq!(
            (
                step.exposure_relative_to_start,
                step.previous_exposure_relative_to_start
            ),
            (0.5, 1.0)
        );
        assert_eq!(
            (
                wrapped.exposure_relative_to_start,
                wrapped.previous_exposure_relative_to_start
            ),
            (1.0, 0.5)
        );
        assert_eq!(step.noise, config.noise.facts());
    }

    #[test]
    fn a_repeated_frame_has_no_sequence_facts_and_stage_rows_need_a_sequence_and_a_tail() {
        let repeated = FrameSet {
            sources: Vec::new(),
            _holders: Vec::new(),
            sequence: None,
            gpu_bytes: 0,
        };
        assert_eq!(repeated.facts_for(5, WINDOW_STREAM), None);
        let sequence = BenchFrames::Sequence(SequenceConfig::default());
        assert!(check_stage_frames(true, &BenchFrames::RepeatedContent, DigestRecipe::DEFAULT_TAIL).is_err());
        assert!(check_stage_frames(true, &sequence, DigestRecipe::LastWindowFrame).is_err());
        assert!(check_stage_frames(true, &sequence, DigestRecipe::DeterministicTail { frames: 0 }).is_err());
        assert!(check_stage_frames(true, &sequence, DigestRecipe::DEFAULT_TAIL).is_ok());
        assert!(check_stage_frames(false, &BenchFrames::RepeatedContent, DigestRecipe::LastWindowFrame).is_ok());
    }
}
