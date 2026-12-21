//! Размещение записей-входов среди кадров сцены: для каждой записи — кадр, после которого она случилась.
//!
//! # Правило места
//! 1. У записи есть ключ кадра (`after` от владельца входа, E135, либо сама запись про кадр) — ищется кадр сцены с
//!    такой меткой сенсора.
//! 2. Ключа нет (настройки, вид, нагрев, питание) — место по сквозному номеру `n`: последняя запись `camera_frame` с
//!    меньшим `n`, и это тоже вход (приход кадра). Её кадр ищется так же.
//! 3. Такой записи нет — вход был до первого кадра.
//! 4. Ключ назван, а кадра в сцене нет, но метка лежит внутри сцены — между двумя её кадрами по общей шкале сенсора.
//!    Это называется прямо: ключ и оба соседа ([`InputPlacement::BetweenFrames`]); запись действует с кадра-соседа
//!    после метки. Так бывает на смене камеры: уходящая камера отдаёт последний кадр, когда рекордер уже пишет новую,
//!    а владелец входа называет действие по последнему увиденному кадру (найдено на приёмке `sim-05`).
//! 5. Ключ назван, а метка вне сцены (кадр предыстории, кадр после конца) — «кадра нет в сцене», с ключом: молча
//!    подставить соседний кадр нельзя.
//!
//! # Поиск кадра
//! `FrameAnchor` не называет поток, а номера кадров у камер свои (E135). Поэтому кадр ищется по метке сенсора (общая
//! шкала обеих камер), а номер `seq` служит проверкой: совпал, не назван или расходится ([`SequenceCheck`]).
//! Расхождение не прячется: либо метка совпала с чужим кадром, либо номера журнала и сцены ведутся по-разному.

use std::collections::BTreeMap;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use frame_journal::input_reader::InputLine;
use frame_journal::record::FrameAnchor;
use raw_series::FrameIndex;
use raw_series::scene::{SceneItem, SceneReadError, SceneReader, SceneStream};

use crate::brief::{FramePhase, WarmUpBoundary};
use crate::input_view::{FrameBinding, FrameKeySource, frame_binding_of};

/// Кадр в сцене, к которому привязан вход.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameLocation {
    pub stream: SceneStream,
    /// Номер кадра в потоке сцены.
    pub index: FrameIndex,
    /// Номер кадра камеры (у каждой камеры свой).
    pub sequence: FrameSequence,
    /// Метка сенсора кадра (общая шкала).
    pub sensor_timestamp: SensorTimestamp,
    pub phase: FramePhase,
}

/// Совпал ли номер кадра из журнала с номером найденного кадра сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceCheck {
    Agrees,
    /// В ключе номера нет (у владельца он неизвестен): проверять нечем.
    NotNamed,
    /// Метка нашла кадр, но номер у него другой: журнал назвал `named`.
    Differs {
        named: u64,
    },
}

/// Место записи-входа среди кадров сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputPlacement {
    /// Запись привязана к кадру, который есть в сцене.
    OnFrame {
        frame: FrameLocation,
        key_source: FrameKeySource,
        sequence_check: SequenceCheck,
    },
    /// До первого кадра: ни ключа, ни предшествующего прихода кадра у записи нет.
    BeforeFirstFrame,
    /// Ключ назван, кадра с такой меткой в сцене нет, но метка лежит между кадрами сцены `previous` и `next` (общая
    /// шкала сенсора, любой поток). Запись действует с кадра `next`: он первый в сцене после метки. Соседи названы
    /// оба, ключ сохранён: подстановки нет, есть место на шкале.
    BetweenFrames {
        key: FrameAnchor,
        key_source: FrameKeySource,
        previous: FrameLocation,
        next: FrameLocation,
    },
    /// Ключ назван, но кадра с такой меткой в сцене нет, и метка вне сцены (раньше первого кадра или позже последнего).
    FrameNotInScene {
        key: FrameAnchor,
        key_source: FrameKeySource,
    },
}

/// Запись-вход и её место среди кадров.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedInput {
    pub line: InputLine,
    pub placement: InputPlacement,
}

/// Кадры сцены по метке сенсора: индекс для размещения входов. Строится одним проходом по ленте, байты кадров не
/// читаются.
pub(crate) struct SceneFrameIndex {
    by_timestamp: BTreeMap<i64, Vec<FrameLocation>>,
}

impl SceneFrameIndex {
    pub(crate) fn build(reader: &SceneReader, warm_up: &WarmUpBoundary) -> Result<Self, SceneReadError> {
        let mut by_timestamp: BTreeMap<i64, Vec<FrameLocation>> = BTreeMap::new();
        for item in reader.timeline() {
            let SceneItem::Frame(frame) = item? else { continue };
            let sensor_timestamp = frame.passport.sensor_timestamp;
            by_timestamp
                .entry(sensor_timestamp.as_nanos())
                .or_default()
                .push(FrameLocation {
                    stream: frame.stream,
                    index: frame.index,
                    sequence: frame.passport.sequence,
                    sensor_timestamp,
                    phase: warm_up.phase_of(sensor_timestamp),
                });
        }
        Ok(Self { by_timestamp })
    }

    /// Кадр по ключу. При нескольких кадрах с одной меткой берётся тот, чей номер назван; иначе первый (основной поток
    /// стоит первым при равных метках, как в ленте).
    fn find(&self, key: &FrameAnchor) -> Option<(FrameLocation, SequenceCheck)> {
        let candidates = self.by_timestamp.get(&key.sensor_ns)?;
        let named_sequence = key.seq;
        let by_number =
            named_sequence.and_then(|named| candidates.iter().find(|candidate| candidate.sequence.0 == named));
        let found = by_number.or_else(|| candidates.first())?;
        let check = match named_sequence {
            None => SequenceCheck::NotNamed,
            Some(named) if found.sequence.0 == named => SequenceCheck::Agrees,
            Some(named) => SequenceCheck::Differs { named },
        };
        Some((*found, check))
    }

    /// Соседи метки ключа на общей шкале сенсора: последний кадр сцены раньше метки и первый позже. `None` — метка вне
    /// сцены (с одной стороны соседа нет). При нескольких кадрах с одной меткой берётся первый (основной поток).
    fn neighbours(&self, key: &FrameAnchor) -> Option<(FrameLocation, FrameLocation)> {
        use std::ops::Bound::{Excluded, Unbounded};
        let previous = self.by_timestamp.range(..key.sensor_ns).next_back()?.1.first()?;
        let next = self
            .by_timestamp
            .range((Excluded(key.sensor_ns), Unbounded))
            .next()?
            .1
            .first()?;
        Some((*previous, *next))
    }
}

/// Итог поиска кадра по ключу, пригодный для запоминания: следующая запись без ключа берёт место отсюда.
#[derive(Clone, Copy)]
struct ResolvedFrame {
    key: FrameAnchor,
    found: Option<(FrameLocation, SequenceCheck)>,
    /// Соседи метки на шкале сенсора; ищутся, только если кадра с такой меткой нет.
    neighbours: Option<(FrameLocation, FrameLocation)>,
}

impl ResolvedFrame {
    fn of(key: FrameAnchor, frames: &SceneFrameIndex) -> Self {
        let found = frames.find(&key);
        let neighbours = if found.is_none() { frames.neighbours(&key) } else { None };
        Self { key, found, neighbours }
    }
}

/// Размещает входы (отсортированные по `n`) среди кадров сцены.
pub(crate) fn place_inputs(lines: &[InputLine], frames: &SceneFrameIndex) -> Vec<PlacedInput> {
    // Последний приход кадра среди уже просмотренных записей: сквозной номер у него меньше, чем у текущей.
    let mut preceding_camera_frame: Option<(u64, ResolvedFrame)> = None;
    let mut placed = Vec::with_capacity(lines.len());
    for line in lines {
        let placement = match frame_binding_of(&line.input) {
            FrameBinding::Keyed { key, source } => {
                let resolved = ResolvedFrame::of(key, frames);
                // Приход кадра — вход, по которому читается место всех записей без ключа после него.
                if is_camera_frame(line) {
                    preceding_camera_frame = Some((line.n, resolved));
                }
                placement_of(resolved, source)
            }
            FrameBinding::ByOrder => match preceding_camera_frame {
                Some((camera_frame_n, resolved)) => {
                    placement_of(resolved, FrameKeySource::PrecedingCameraFrame { camera_frame_n })
                }
                None => InputPlacement::BeforeFirstFrame,
            },
        };
        placed.push(PlacedInput {
            line: line.clone(),
            placement,
        });
    }
    placed
}

fn placement_of(resolved: ResolvedFrame, key_source: FrameKeySource) -> InputPlacement {
    match (resolved.found, resolved.neighbours) {
        (Some((frame, sequence_check)), _) => InputPlacement::OnFrame {
            frame,
            key_source,
            sequence_check,
        },
        (None, Some((previous, next))) => InputPlacement::BetweenFrames {
            key: resolved.key,
            key_source,
            previous,
            next,
        },
        (None, None) => InputPlacement::FrameNotInScene {
            key: resolved.key,
            key_source,
        },
    }
}

fn is_camera_frame(line: &InputLine) -> bool {
    line.input.kind() == frame_journal::record::InputKind::CameraFrame
}

#[cfg(test)]
#[path = "placement_tests.rs"]
mod tests;
