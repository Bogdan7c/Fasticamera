//! Состояние пошаговой подачи (план flight-recorder, `sim-10`): отрезок, подготовка, предложения потоков подачи и заказ
//! водителя.
//!
//! # Кто что пишет
//! * поток подачи каждый свой ход предлагает один кадр («срок такой-то») или говорит, что кадров больше не будет;
//! * водитель между ходами читает ближайшее предложение и заказывает его;
//! * поток подачи на своём ходу исполняет заказ и называет итог.
//!
//! Водитель читает только тогда, когда все потоки стоят (между `TurnTable::settle`), поэтому промежуточных состояний
//! внутри хода он не видит.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use camera_contract::ids::CameraId;
use camera_source::{MaterialFrame, MaterialSegment, NothingDue, OrderOutcome, TakeControlError, UpcomingFrame};
use scene_inputs::SceneStream;
use shell_contract::clock::BoottimeNanos;

use super::director::Position;
use super::playlist::{Playlist, Shot};
use crate::journal::StreamRole;
use crate::material::SceneMaterial;
use crate::phone_tempo::{PhoneQueue, PhoneSchedule};
use crate::services::SensorTarget;
use crate::timeline::SceneName;

/// Отрезок, переведённый в номера и метки кадров основной камеры.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SegmentPlan {
    /// Каталог материала основной камеры: отрезок задан по нему.
    material: PathBuf,
    stream: SceneStream,
    /// Номера кадров в списке основной камеры.
    frames: Range<usize>,
    first_ns: i64,
    last_ns: i64,
    /// Половина самого короткого шага между кадрами: допуск, с которым кадр другой камеры считается снятым одновременно.
    half_period_ns: i64,
}

impl SegmentPlan {
    /// Переводит отрезок в кадры потока `stream` материала основной камеры.
    pub(crate) fn resolve(
        segment: MaterialSegment,
        material: &SceneMaterial,
        stream: SceneStream,
    ) -> Result<Self, TakeControlError> {
        let playlist = Playlist::of_stream(material, stream);
        let total = playlist.shots.len();
        let frames = match segment {
            MaterialSegment::Whole => 0..total,
            MaterialSegment::Frames { first, last } => {
                let out_of_range = TakeControlError::SegmentOutOfRange {
                    first,
                    last,
                    frames: u64::try_from(total).unwrap_or(u64::MAX),
                };
                let start = usize::try_from(first).map_err(|_| out_of_range)?;
                let end = usize::try_from(last).map_err(|_| out_of_range)?;
                if start > end || end >= total {
                    return Err(out_of_range);
                }
                start..end + 1
            }
            MaterialSegment::Span { from, to } => {
                let since_first = |shot: &Shot| {
                    let first_ns = playlist.shots.first().map_or(0, |first| first.scene_ns);
                    Duration::from_nanos(u64::try_from(shot.scene_ns.saturating_sub(first_ns)).unwrap_or(0))
                };
                // Кадры стоят по возрастанию меток, поэтому границы ищутся делением пополам.
                let start = playlist.shots.partition_point(|shot| since_first(shot) < from);
                let end = playlist.shots.partition_point(|shot| since_first(shot) < to);
                if start >= end {
                    return Err(TakeControlError::EmptySpan { from, to });
                }
                start..end
            }
        };
        let (Some(first), Some(last)) = (
            playlist.shots.get(frames.start),
            frames.end.checked_sub(1).and_then(|index| playlist.shots.get(index)),
        ) else {
            return Err(TakeControlError::EmptyMaterial);
        };
        let half_period_ns = playlist
            .shots
            .windows(2)
            .filter_map(|pair| match pair {
                [earlier, later] => Some(later.scene_ns.saturating_sub(earlier.scene_ns)),
                _ => None,
            })
            .filter(|&step| step > 0)
            .min()
            .unwrap_or(0)
            / 2;
        Ok(Self {
            half_period_ns,
            material: material.directory().to_owned(),
            stream,
            first_ns: first.scene_ns,
            last_ns: last.scene_ns,
            frames,
        })
    }

    /// Метка первого кадра отрезка: перед ней начинаются часы прогона.
    pub(crate) fn first_ns(&self) -> i64 {
        self.first_ns
    }

    /// Метка последнего кадра отрезка.
    pub(crate) fn last_ns(&self) -> i64 {
        self.last_ns
    }

    /// Поток сцены, по которому задан отрезок (его играет основная камера).
    pub(crate) fn stream(&self) -> SceneStream {
        self.stream
    }

    /// Какие кадры списка `playlist` входят в отрезок; `None` — список отрезком не ограничен (другая запись).
    ///
    /// Основная камера той же записи ограничивается номерами. Вторая камера, снятая одновременно с ней, — временем с
    /// запасом в полкадра: её кадры сдвинуты относительно основной на миллисекунды.
    pub(crate) fn window(
        &self,
        material: &SceneMaterial,
        stream: SceneStream,
        playlist: &Playlist,
    ) -> Option<Range<usize>> {
        if material.directory() != self.material {
            return None;
        }
        if stream == self.stream {
            return Some(self.frames.clone());
        }
        let from = self.first_ns.saturating_sub(self.half_period_ns);
        let until = self.last_ns.saturating_add(self.half_period_ns);
        let inside = |scene_ns: i64| (from..=until).contains(&scene_ns);
        let start = playlist.shots.iter().position(|shot| inside(shot.scene_ns));
        let end = playlist.shots.iter().rposition(|shot| inside(shot.scene_ns));
        Some(match (start, end) {
            (Some(start), Some(end)) => start..end + 1,
            _ => 0..0,
        })
    }
}

/// Номер потока подачи в этой таблице.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) struct LaneId(u64);

/// Кадр, ждущий заказа.
#[derive(Debug, Clone)]
pub(crate) struct DueFrame {
    pub(crate) role: StreamRole,
    pub(crate) at_ns: i64,
    pub(crate) frame: MaterialFrame,
    /// По нему поток подачи узнаёт, тот ли это кадр, что заказывали.
    pub(crate) position: Position,
    pub(crate) scene: SceneName,
    /// На сколько метка прогона кадра больше метки сцены: по нему отметка датчиков переводится на часы прогона.
    pub(crate) shift_ns: i64,
    /// Что с кадром делает темп прогона: вытесненный по записи телефона кадр датчики не продвигает.
    pub(crate) queue: PhoneQueue,
}

/// Что поток подачи говорит водителю.
#[derive(Debug, Clone)]
pub(crate) enum Offer {
    /// Кадра нет: камера не просит кадров или поток меняется.
    Nothing,
    Due(DueFrame),
    /// Отрезок этой камеры сыгран.
    Finished(StreamRole),
}

#[derive(Debug)]
struct Lane {
    camera: CameraId,
    offer: Offer,
}

#[derive(Debug, Default)]
struct State {
    /// `None` — живой режим.
    plan: Option<SegmentPlan>,
    preparing: bool,
    lanes: BTreeMap<LaneId, Lane>,
    lanes_opened: u64,
    order: Option<(LaneId, Position)>,
    outcome: OrderOutcome,
    /// Темп «как на телефоне»; `None` — «ровно».
    phone: Option<Arc<PhoneSchedule>>,
}

impl State {
    /// Ближайшее предложение; при равном сроке основная камера раньше второй.
    fn next_due(&self) -> Option<(LaneId, &Lane, &DueFrame)> {
        self.lanes
            .iter()
            .filter_map(|(id, lane)| match &lane.offer {
                Offer::Due(due) => Some((*id, lane, due)),
                Offer::Nothing | Offer::Finished(_) => None,
            })
            .min_by_key(|(id, _, due)| (due.at_ns, due.role != StreamRole::Primary, *id))
    }

    fn settle_order(&mut self, lane: LaneId, outcome: OrderOutcome) {
        if self.order.is_some_and(|(ordered, _)| ordered == lane) {
            self.order = None;
            self.outcome = outcome;
        }
    }
}

/// Общая таблица пошаговой подачи одного источника.
#[derive(Debug, Default)]
pub(crate) struct Stepping {
    state: Mutex<State>,
}

impl Stepping {
    pub(crate) fn take(&self, plan: SegmentPlan) {
        self.lock().plan = Some(plan);
    }

    /// Управляет ли темпом водитель.
    pub(crate) fn is_taken(&self) -> bool {
        self.lock().plan.is_some()
    }

    pub(crate) fn plan(&self) -> Option<SegmentPlan> {
        self.lock().plan.clone()
    }

    /// Включает темп «как на телефоне» по этому расписанию.
    pub(crate) fn follow_phone(&self, schedule: Arc<PhoneSchedule>) {
        self.lock().phone = Some(schedule);
    }

    /// Расписание темпа телефона; `None` — прогон идёт «ровно».
    pub(crate) fn phone(&self) -> Option<Arc<PhoneSchedule>> {
        self.lock().phone.clone()
    }

    pub(crate) fn set_preparing(&self, preparing: bool) {
        self.lock().preparing = preparing;
    }

    pub(crate) fn is_preparing(&self) -> bool {
        self.lock().preparing
    }

    /// Новый поток подачи камеры `camera`.
    pub(crate) fn open_lane(&self, camera: CameraId) -> LaneId {
        let mut state = self.lock();
        state.lanes_opened += 1;
        let id = LaneId(state.lanes_opened);
        state.lanes.insert(
            id,
            Lane {
                camera,
                offer: Offer::Nothing,
            },
        );
        id
    }

    /// Поток подачи кончился: неисполненный заказ потерян.
    pub(crate) fn close_lane(&self, lane: LaneId) {
        let mut state = self.lock();
        state.lanes.remove(&lane);
        state.settle_order(lane, OrderOutcome::Lost);
    }

    pub(crate) fn offer(&self, lane: LaneId, offer: Offer) {
        if let Some(entry) = self.lock().lanes.get_mut(&lane) {
            entry.offer = offer;
        }
    }

    /// Какой кадр заказан у этого потока.
    pub(crate) fn ordered(&self, lane: LaneId) -> Option<Position> {
        self.lock()
            .order
            .filter(|(ordered, _)| *ordered == lane)
            .map(|(_, position)| position)
    }

    /// Итог заказа этого потока; чужой и отсутствующий заказ не трогает.
    pub(crate) fn settle_order(&self, lane: LaneId, outcome: OrderOutcome) {
        self.lock().settle_order(lane, outcome);
    }

    pub(crate) fn upcoming(&self) -> UpcomingFrame {
        let state = self.lock();
        if let Some((_, lane, due)) = state.next_due() {
            return UpcomingFrame::Due {
                at: BoottimeNanos::from_nanos(due.at_ns),
                frame: due.frame,
                camera: lane.camera.clone(),
            };
        }
        let finished = state
            .lanes
            .values()
            .any(|lane| matches!(lane.offer, Offer::Finished(StreamRole::Primary)));
        if finished {
            UpcomingFrame::Finished
        } else {
            UpcomingFrame::NotRequested
        }
    }

    pub(crate) fn order(&self) -> Result<(), NothingDue> {
        let mut state = self.lock();
        let (lane, position) = state
            .next_due()
            .map(|(lane, _, due)| (lane, due.position))
            .ok_or(NothingDue)?;
        state.order = Some((lane, position));
        state.outcome = OrderOutcome::Pending;
        Ok(())
    }

    pub(crate) fn last_order(&self) -> OrderOutcome {
        self.lock().outcome.clone()
    }

    /// До какой отметки отдавать датчики перед следующим кадром.
    ///
    /// Отметки доставки телефон писал на кадрах основной камеры; перед кадром второй отметка не двигается, иначе
    /// гироскоп убежал бы вперёд отметки следующего основного кадра.
    pub(crate) fn sensor_target(&self) -> SensorTarget {
        let state = self.lock();
        match state.next_due() {
            None => SensorTarget::Now,
            Some((_, _, due)) if due.role != StreamRole::Primary => SensorTarget::Unchanged,
            // Кадр, который телефон не обработал, отметки доставки не имеет: «до сейчас» отдало бы приложению
            // гироскоп раньше, чем его видел телефон.
            Some((_, _, due)) if due.queue == PhoneQueue::Overflowed => SensorTarget::Unchanged,
            // Стоп-кадр подготовки — неподвижный телефон: его отсчёты идут по часам.
            Some((_, _, due)) if due.position.take == super::director::Take::Repeat => SensorTarget::Now,
            Some((_, _, due)) => SensorTarget::FrameMark {
                scene: due.scene.clone(),
                scene_ns: due.frame.scene_ns,
                shift_ns: due.shift_ns,
            },
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Состояние меняется целиком под замком: чужая паника не оставляет его наполовину записанным.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
