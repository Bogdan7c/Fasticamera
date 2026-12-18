//! Лента сцены: кадры по порядку вместе со всем, что случилось между ними.
//!
//! Лента отдаёт не только кадры, но и смену потока и дыры отдельными событиями ([`SceneItem`]): чтобы получить
//! кадр, вызывающий проходит мимо дыры, и склеить соседей молча не выйдет. Граница файлов по размеру в ленте
//! не видна — её нет и для камеры.
//!
//! Две камеры сливаются по метке сенсора (шкала у них общая). При равных метках первой идёт основная: порядок
//! один и тот же при каждом чтении.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::StreamPassport;
use shell_contract::clock::BoottimeNanos;

use super::error::SceneReadError;
use super::frame::SceneFrame;
use super::segment::{FramesNotRecorded, SceneStream, SegmentOpening};
use super::tables::{LoadedSegment, SceneTables};
use crate::events::FrameIndex;
use crate::manifest::{InterruptionCause, SkipReason};

/// Поток начался или сменился: дальше кадры с этим паспортом.
#[derive(Debug, Clone)]
pub struct StreamBeginning {
    pub stream: SceneStream,
    /// Номер кадра, с которого действует паспорт.
    pub first_frame: FrameIndex,
    /// Почему сменился; `None` — поток начался впервые в сцене.
    pub change: Option<InterruptionCause>,
    /// Кадры, которые рекордер принял от камеры, но при смене потока выбросил: явный пропуск перед первым кадром
    /// нового потока (не `GapKind::RecorderLost`: это не потеря посреди потока, а часть смены). `None` — таких
    /// кадров не было и у впервые начатого потока.
    pub frames_not_recorded_before: Option<FramesNotRecorded>,
    pub passport: Arc<StreamPassport>,
}

/// Дыра между соседними кадрами потока.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneGap {
    pub stream: SceneStream,
    /// Дыра стоит перед кадром с этим номером.
    pub before: FrameIndex,
    pub kind: GapKind,
}

/// Почему дыра.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GapKind {
    /// Кадры потеряла камера: их не видел и телефон, сравнению с ним дыра не мешает (E68).
    CameraLost { frames: u64 },
    /// Телефон кадры обработал, а в записи их нет: память его алгоритмов дальше не та, что у симулятора.
    /// В целой сцене не бывает (E78); бывает в серии версии 1. `reasons` — причины, названные рекордером;
    /// их сумма меньше `frames`, если часть потерь никто не назвал.
    RecorderLost {
        frames: u64,
        reasons: BTreeMap<SkipReason, u64>,
    },
    /// Запись стояла на паузе, камера работала дальше.
    Paused {
        paused_at: BoottimeNanos,
        resumed_at: BoottimeNanos,
    },
}

/// Событие ленты.
#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "событие живёт один шаг чтения; кадров в ленте подавляющее большинство, и Box на каждый ничего бы не дал"
)]
pub enum SceneItem {
    StreamBegan(StreamBeginning),
    Gap(SceneGap),
    Frame(SceneFrame),
}

/// Лента одного потока. Держит индекс одного сегмента.
#[derive(Debug)]
pub struct StreamTimeline {
    tables: Arc<SceneTables>,
    stream_position: usize,
    next_segment: usize,
    current: Option<OpenSegment>,
    /// События до следующего кадра включительно.
    pending: VecDeque<SceneItem>,
    /// Номер кадра камеры у предыдущего кадра; `None` — сравнивать не с чем (начало, смена потока, пауза).
    previous_sequence: Option<u64>,
    is_finished: bool,
}

#[derive(Debug)]
struct OpenSegment {
    segment: Arc<LoadedSegment>,
    next_frame: usize,
}

impl StreamTimeline {
    pub(super) fn new(tables: Arc<SceneTables>, stream_position: usize) -> Self {
        Self {
            tables,
            stream_position,
            next_segment: 0,
            current: None,
            pending: VecDeque::new(),
            previous_sequence: None,
            is_finished: false,
        }
    }

    /// Готовит события до следующего кадра включительно.
    fn fill_pending(&mut self) -> Result<(), SceneReadError> {
        while self.pending.is_empty() && !self.is_finished {
            self.advance_to_frame()?;
        }
        Ok(())
    }

    fn advance_to_frame(&mut self) -> Result<(), SceneReadError> {
        loop {
            if let Some(open) = &mut self.current {
                let position = open.next_frame;
                if let Some(frame) = open.segment.frame(position) {
                    open.next_frame += 1;
                    let segment = Arc::clone(&open.segment);
                    self.push_frame(&segment, frame);
                    return Ok(());
                }
                self.current = None;
            }
            let tables = Arc::clone(&self.tables);
            let table = &tables.streams[self.stream_position];
            if self.next_segment == table.segments.len() {
                self.is_finished = true;
                return Ok(());
            }
            let segment = tables.load_segment(table, self.next_segment)?;
            self.next_segment += 1;
            self.push_boundary(&segment);
            self.current = Some(OpenSegment { segment, next_frame: 0 });
        }
    }

    /// Что значит начало сегмента для того, кто смотрит сцену.
    fn push_boundary(&mut self, segment: &LoadedSegment) {
        let facts = &segment.facts;
        let stream = facts.segment.stream;
        let beginning = |change, frames_not_recorded_before| {
            SceneItem::StreamBegan(StreamBeginning {
                stream,
                first_frame: facts.first_frame,
                change,
                frames_not_recorded_before,
                passport: Arc::clone(&segment.passport),
            })
        };
        let item = match &facts.opening {
            SegmentOpening::FileSizeLimit => return,
            SegmentOpening::StreamOpened => beginning(None, None),
            SegmentOpening::StreamChanged {
                cause,
                frames_not_recorded_before,
            } => beginning(Some(cause.clone()), *frames_not_recorded_before),
            SegmentOpening::Resumed { paused_at, resumed_at } => SceneItem::Gap(SceneGap {
                stream,
                before: facts.first_frame,
                kind: GapKind::Paused {
                    paused_at: *paused_at,
                    resumed_at: *resumed_at,
                },
            }),
        };
        self.pending.push_back(item);
        self.previous_sequence = None;
    }

    fn push_frame(&mut self, segment: &LoadedSegment, frame: SceneFrame) {
        let sequence = frame.passport.sequence.0;
        if let Some(previous) = self.previous_sequence {
            let mut push_gap = |kind| {
                self.pending.push_back(SceneItem::Gap(SceneGap {
                    stream: frame.stream,
                    before: frame.index,
                    kind,
                }));
            };
            // Номер кадра камеры растёт на единицу за кадр: пропуск — кадр дошёл до телефона, но не в запись.
            let missing = sequence.saturating_sub(previous + 1);
            if missing > 0 {
                let mut reasons = BTreeMap::new();
                for reason in segment
                    .named_skips
                    .range(previous + 1..sequence)
                    .map(|(_, reason)| *reason)
                {
                    *reasons.entry(reason).or_insert(0) += 1;
                }
                push_gap(GapKind::RecorderLost {
                    frames: missing,
                    reasons,
                });
            }
            // Дыра перед первым кадром после границы случилась, когда запись не шла: к сцене она не относится.
            let camera_lost = frame.camera_loss_before.lost_frames();
            if camera_lost > 0 {
                push_gap(GapKind::CameraLost { frames: camera_lost });
            }
        }
        self.previous_sequence = Some(sequence);
        self.pending.push_back(SceneItem::Frame(frame));
    }

    /// Метка кадра, к которому относятся подготовленные события; `None` — кадров больше не будет.
    fn pending_frame_time(&self) -> Option<SensorTimestamp> {
        self.pending.iter().find_map(|item| match item {
            SceneItem::Frame(frame) => Some(frame.passport.sensor_timestamp),
            SceneItem::StreamBegan(_) | SceneItem::Gap(_) => None,
        })
    }
}

impl Iterator for StreamTimeline {
    type Item = Result<SceneItem, SceneReadError>;

    /// После ошибки лента кончается: продолжить за повреждённым сегментом значило бы склеить кадры через дыру.
    fn next(&mut self) -> Option<Self::Item> {
        if let Err(error) = self.fill_pending() {
            self.is_finished = true;
            self.pending.clear();
            return Some(Err(error));
        }
        self.pending.pop_front().map(Ok)
    }
}

/// Лента всей сцены: потоки слиты по метке сенсора.
#[derive(Debug)]
pub struct SceneTimeline {
    streams: Vec<StreamTimeline>,
}

impl SceneTimeline {
    pub(super) fn new(tables: &Arc<SceneTables>) -> Self {
        Self {
            streams: (0..tables.streams.len())
                .map(|position| StreamTimeline::new(Arc::clone(tables), position))
                .collect(),
        }
    }

    /// Поток с самым ранним следующим кадром. Смена потока и дыры идут по метке СВОЕГО кадра, поэтому кадр
    /// другой камеры между ними не встанет. Потоки стоят в порядке [`SceneStream::ALL`], поэтому при равных
    /// метках выигрывает основной; поток без кадров впереди отдаёт остаток событий последним.
    fn choose_stream(&mut self) -> Result<Option<usize>, SceneReadError> {
        let mut best: Option<(i64, usize)> = None;
        for (position, stream) in self.streams.iter_mut().enumerate() {
            stream.fill_pending()?;
            if stream.pending.is_empty() {
                continue;
            }
            let time = stream.pending_frame_time().map_or(i64::MAX, SensorTimestamp::as_nanos);
            if best.is_none_or(|(best_time, _)| time < best_time) {
                best = Some((time, position));
            }
        }
        Ok(best.map(|(_, position)| position))
    }
}

impl Iterator for SceneTimeline {
    type Item = Result<SceneItem, SceneReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.choose_stream() {
            Ok(position) => self.streams[position?].pending.pop_front().map(Ok),
            Err(error) => {
                // Без одного потока общая лента уже не та сцена, что была: она кончается вся.
                self.streams.clear();
                Some(Err(error))
            }
        }
    }
}
