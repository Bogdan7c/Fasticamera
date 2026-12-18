//! Граница начала сцены (E98): номер кадра S, с которого сцена пишется.
//!
//! # Зачем
//! Рендер сбрасывает память алгоритмов перед первым кадром с номером ≥ S (E99), и рекордер обязан начать
//! запись ровно с него: иначе в сцене окажутся кадры, обработанные ещё со старой памятью. Номер S выбирается
//! впереди (кадр, которого ещё нет), поэтому граница — договор из трёх шагов:
//! 1. `propose(S)`: кадры ≥ S с этого момента придерживаются (копией в ячейке; камере буфер возвращается сразу);
//! 2. рендер отвечает «взято» — приложение зовёт `confirm(S)`: придержанные уходят на запись, дальше пишется всё;
//!    рендер ответил «S уже пройден» — приложение зовёт `cancel(S)`: придержанное отбрасывается и выбирается новый S.
//! 3. Предел придержанных — конфиг. Превышен — это ОТКАЗ старта (`HoldOverflowed`), а не дыра в сцене.
//!
//! # Второй поток (две камеры)
//! Номера кадров у камер свои, поэтому граница задана номером только для основного потока. Вторичный поток
//! пишется с первого кадра, чья метка сенсора не раньше метки первого кадра основного потока (`SceneGate`
//! запоминает её). Пока метка не известна, кадры вторичного потока придерживаются так же, как у основного.
//!
//! # Владение
//! Состояние границы — только здесь, за одним коротким замком. Потоки кадров спрашивают «что сделать с этим
//! кадром» (`SceneGate::decide`); приложение двигает границу `propose`/`confirm`/`cancel`. Решение о кадре и
//! проверка «S уже пройден» делаются под одним замком, поэтому кадр не может проскочить между ними.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use raw_series::scene::{FramesNotRecorded, SceneStream};

use crate::end_latch::EndLatch;

/// Где граница сейчас.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateStatus {
    /// Границы нет: кадры возвращаются камере, ничего не пишется (подготовка закончена, S не выбран).
    Closed,
    /// S предложен: кадры ≥ S придерживаются до `confirm` или `cancel`.
    Proposed { from: FrameSequence },
    /// S подтверждён: кадры ≥ S пишутся.
    Confirmed { from: FrameSequence },
    /// Придержанных кадров стало больше предела: старт по этому S отказан. Выйти можно только `cancel`.
    HoldOverflowed { from: FrameSequence },
}

/// Почему шаг границы не выполнен. Различимые причины, а не общий «нет»: приложение действует по-разному.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GateError {
    /// Кадр с номером ≥ S основной поток уже взял в работу: границу на нём не поставить, нужен S побольше.
    #[error("кадр {last_seen:?} уже взят в работу, граница {requested:?} пройдена: выберите номер дальше")]
    AlreadyPast {
        requested: FrameSequence,
        last_seen: FrameSequence,
    },
    /// Граница уже предложена или подтверждена; новую предлагают после `cancel`.
    #[error("граница уже предложена или подтверждена: {current:?}")]
    AlreadyProposed { current: GateStatus },
    /// Нечего подтверждать или отменять: граница не предлагалась.
    #[error("граница не предложена")]
    NotProposed,
    /// Номер не тот, что предлагали: приложение путает границы.
    #[error("граница предложена на {expected:?}, а названа {got:?}")]
    SequenceMismatch {
        expected: FrameSequence,
        got: FrameSequence,
    },
    /// Придержанных кадров стало больше предела: сцену по этой границе не начать, её отменяют.
    #[error("придержанных кадров больше предела: граница {from:?} отказана")]
    HoldOverflowed { from: FrameSequence },
    /// Граница уже подтверждена: назад пути нет, сцену останавливают.
    #[error("граница {from:?} уже подтверждена: отменить нельзя, сцену останавливают")]
    AlreadyConfirmed { from: FrameSequence },
    /// Сцена кончилась: границу двигать некому.
    #[error("сцена уже кончилась")]
    SceneEnded,
}

/// Почему паузу нельзя начать или снять.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PauseError {
    #[error("сцена уже кончилась")]
    SceneEnded,
    #[error("сцена ещё не началась: граница не подтверждена")]
    NotStarted,
    #[error("запись уже на паузе")]
    AlreadyPaused,
    #[error("запись не на паузе")]
    NotPaused,
}

/// Что делать с кадром, пришедшим из очереди.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameFate {
    /// Вернуть камере, не копируя: кадр не из сцены (до границы, граница закрыта, пауза).
    Discard,
    /// Скопировать и придержать до подтверждения границы. `epoch` — какой предложенной границе принадлежит кадр.
    Hold { epoch: u64 },
    /// Скопировать и отдать на запись.
    Record,
    /// Придерживать некуда, граница только предложена: старт отказан (`HoldOverflowed`), кадр отбрасывается.
    HoldRefused,
    /// Придерживать некуда, а сцена уже началась (вторичный поток ждёт метку основного): кадр потерян рекордером.
    HoldLost,
}

impl GateState {
    /// Входил ли бы кадр в сцену по границе (без учёта придержки и паузы). Основной поток — по номеру кадра, вторичный —
    /// по метке: с метки первого кадра основного потока, а пока она неизвестна — с метки новее последнего кадра
    /// основного (кадр не новее него началом сцены быть не может).
    fn is_in_scene(&self, stream: SceneStream, sequence: FrameSequence, timestamp: SensorTimestamp) -> bool {
        match (stream, self.status) {
            (_, GateStatus::Closed | GateStatus::HoldOverflowed { .. }) => false,
            (SceneStream::Main, GateStatus::Proposed { from } | GateStatus::Confirmed { from }) => sequence >= from,
            (SceneStream::Secondary, GateStatus::Proposed { .. } | GateStatus::Confirmed { .. }) => {
                match self.main_start {
                    Some(start) => timestamp >= start,
                    None => self.last_main_timestamp.is_none_or(|last| timestamp > last),
                }
            }
        }
    }
}

#[derive(Debug)]
struct GateState {
    status: GateStatus,
    /// Номер предложенной границы: растёт на каждое `propose`; придержанные кадры других границ не годятся.
    epoch: u64,
    /// Последний номер кадра основного потока, который поток записи взял из очереди.
    last_seen_main: Option<FrameSequence>,
    /// Метка первого кадра основного потока сцены: по ней начинается вторичный поток.
    main_start: Option<SensorTimestamp>,
    /// Метка последнего кадра основного потока, который поток кадров взял из очереди: кадр вторичного потока не
    /// новее неё не может оказаться началом сцены (метка старта строго позже).
    last_main_timestamp: Option<SensorTimestamp>,
    paused: bool,
}

/// Граница сцены: общее состояние потоков кадров и ручки приложения.
#[derive(Debug)]
pub(crate) struct SceneGate {
    state: Mutex<GateState>,
    /// Конец сцены назначен — границу двигать некому.
    latch: Arc<EndLatch>,
}

impl SceneGate {
    pub(crate) fn new(latch: Arc<EndLatch>) -> Self {
        Self {
            latch,
            state: Mutex::new(GateState {
                status: GateStatus::Closed,
                epoch: 0,
                last_seen_main: None,
                main_start: None,
                last_main_timestamp: None,
                paused: false,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, GateState> {
        // Под замком только присваивания: паника в другом потоке не оставляет полусостояния.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn status(&self) -> GateStatus {
        self.lock().status
    }

    #[cfg(test)]
    pub(crate) fn main_start(&self) -> Option<SensorTimestamp> {
        self.lock().main_start
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.lock().paused
    }

    /// Предлагает границу S. `AlreadyPast`, если кадр ≥ S основной поток уже взял в работу.
    pub(crate) fn propose(&self, from: FrameSequence) -> Result<(), GateError> {
        let mut state = self.lock();
        if self.latch.is_ended() {
            return Err(GateError::SceneEnded);
        }
        if state.status != GateStatus::Closed {
            return Err(GateError::AlreadyProposed { current: state.status });
        }
        if let Some(last_seen) = state.last_seen_main.filter(|last_seen| *last_seen >= from) {
            return Err(GateError::AlreadyPast {
                requested: from,
                last_seen,
            });
        }
        state.epoch += 1;
        state.status = GateStatus::Proposed { from };
        Ok(())
    }

    /// Подтверждает границу: придержанные кадры можно писать.
    #[cfg(test)]
    pub(crate) fn confirm(&self, from: FrameSequence) -> Result<(), GateError> {
        self.confirm_with(from, || {})
    }

    /// То же, но `on_confirmed` вызывается, пока замок границы держится, ДО того как кадры начнут писаться:
    /// событие `scene_started` в журнале обязано стоять раньше любого события записи.
    pub(crate) fn confirm_with(&self, from: FrameSequence, on_confirmed: impl FnOnce()) -> Result<(), GateError> {
        let mut state = self.lock();
        if self.latch.is_ended() {
            return Err(GateError::SceneEnded);
        }
        match state.status {
            GateStatus::Proposed { from: proposed } if proposed == from => {
                on_confirmed();
                state.status = GateStatus::Confirmed { from };
                Ok(())
            }
            // Повторное подтверждение: событие `scene_started` уже записано, второго не будет.
            GateStatus::Confirmed { from: confirmed } if confirmed == from => {
                Err(GateError::AlreadyConfirmed { from: confirmed })
            }
            GateStatus::Proposed { from: proposed } | GateStatus::Confirmed { from: proposed } => {
                Err(GateError::SequenceMismatch {
                    expected: proposed,
                    got: from,
                })
            }
            GateStatus::HoldOverflowed { from: refused } if refused == from => Err(GateError::HoldOverflowed { from }),
            GateStatus::HoldOverflowed { from: refused } => Err(GateError::SequenceMismatch {
                expected: refused,
                got: from,
            }),
            GateStatus::Closed => Err(GateError::NotProposed),
        }
    }

    /// Отменяет предложенную границу: придержанное отбрасывается, можно предлагать новую.
    pub(crate) fn cancel(&self, from: FrameSequence) -> Result<(), GateError> {
        let mut state = self.lock();
        if self.latch.is_ended() {
            return Err(GateError::SceneEnded);
        }
        match state.status {
            GateStatus::Proposed { from: proposed } | GateStatus::HoldOverflowed { from: proposed }
                if proposed == from =>
            {
                state.status = GateStatus::Closed;
                // Метка старта принадлежала отменённой границе: у новой будет своя.
                state.main_start = None;
                Ok(())
            }
            GateStatus::Proposed { from: proposed } | GateStatus::HoldOverflowed { from: proposed } => {
                Err(GateError::SequenceMismatch {
                    expected: proposed,
                    got: from,
                })
            }
            GateStatus::Confirmed { from: confirmed } => Err(GateError::AlreadyConfirmed { from: confirmed }),
            GateStatus::Closed => Err(GateError::NotProposed),
        }
    }

    /// Начинает паузу. Только после подтверждения границы: до неё сцены ещё нет.
    pub(crate) fn begin_pause(&self) -> Result<(), PauseError> {
        let mut state = self.lock();
        if self.latch.is_ended() {
            return Err(PauseError::SceneEnded);
        }
        if !matches!(state.status, GateStatus::Confirmed { .. }) {
            return Err(PauseError::NotStarted);
        }
        if state.paused {
            return Err(PauseError::AlreadyPaused);
        }
        state.paused = true;
        Ok(())
    }

    /// Можно ли продолжать: пауза идёт и сцена жива.
    pub(crate) fn check_resumable(&self) -> Result<(), PauseError> {
        let state = self.lock();
        if self.latch.is_ended() {
            return Err(PauseError::SceneEnded);
        }
        if !state.paused {
            return Err(PauseError::NotPaused);
        }
        Ok(())
    }

    /// Снимает флаг паузы. Зовётся ПОСЛЕ того, как команда продолжения ушла писателю: кадры, пошедшие после
    /// снятия флага, в канале стоят позже команды и писатель уже не на паузе.
    pub(crate) fn end_pause(&self) {
        self.lock().paused = false;
    }

    /// Решает судьбу кадра. `held_now` — сколько кадров этот поток уже придерживает, `hold_limit` — предел.
    pub(crate) fn decide(
        &self,
        stream: SceneStream,
        sequence: FrameSequence,
        timestamp: SensorTimestamp,
        held_now: usize,
        hold_limit: usize,
    ) -> FrameFate {
        let mut state = self.lock();
        if stream == SceneStream::Main {
            state.last_seen_main = Some(sequence);
        }
        if state.paused {
            if stream == SceneStream::Main {
                state.last_main_timestamp = Some(timestamp);
            }
            return FrameFate::Discard;
        }
        let confirmed = matches!(state.status, GateStatus::Confirmed { .. });
        let wanted = state.is_in_scene(stream, sequence, timestamp);
        if stream == SceneStream::Main {
            state.last_main_timestamp = Some(timestamp);
        }
        if !wanted {
            return FrameFate::Discard;
        }
        if stream == SceneStream::Main {
            state.main_start.get_or_insert(timestamp);
        }
        // Основной поток после подтверждения и вторичный, у которого метка старта известна, пишут сразу;
        // остальные придерживают до подтверждения (вторичный ещё и до метки основного).
        let start_known = stream == SceneStream::Main || state.main_start.is_some();
        if confirmed && start_known {
            return FrameFate::Record;
        }
        if held_now < hold_limit {
            return FrameFate::Hold { epoch: state.epoch };
        }
        if confirmed {
            return FrameFate::HoldLost;
        }
        if let GateStatus::Proposed { from } = state.status {
            state.status = GateStatus::HoldOverflowed { from };
        }
        FrameFate::HoldRefused
    }

    /// Состояние и номер границы одним замком: потоки кадров решают судьбу придержанных по обоим сразу.
    pub(crate) fn view(&self) -> GateView {
        let state = self.lock();
        GateView {
            status: state.status,
            epoch: state.epoch,
            main_start: state.main_start,
            last_main_timestamp: state.last_main_timestamp,
        }
    }

    /// Что значит для сцены выброс принятых кадров `discarded` при смене потока. Решение и возможный отказ старта
    /// делаются под одним замком, как у [`Self::classify_loss`].
    ///
    /// Основной поток судится по номерам: до границы S кадры не сцены. У второго потока номера свои, а меток времени у
    /// выброшенных кадров нет, поэтому судит консервативно: кадры могли входить в сцену — во время сцены пропуск
    /// называется, до её начала старт отказывается (лишний пропуск лучше молчаливой дыры).
    pub(crate) fn classify_discarded_on_stream_change(
        &self,
        stream: SceneStream,
        discarded: FramesNotRecorded,
    ) -> DiscardImpact {
        let mut state = self.lock();
        // Конец сцены уже назначен (предел объёма, стоп, потеря): кадры после него в сцену не входили бы, и называть
        // их пропуском нельзя — иначе за концом сцены в журнале появится ложная дыра.
        if state.paused || self.latch.is_ended() {
            return DiscardImpact::NotInScene;
        }
        match (stream, state.status) {
            (_, GateStatus::Closed | GateStatus::HoldOverflowed { .. }) => DiscardImpact::NotInScene,
            (SceneStream::Main, GateStatus::Proposed { from }) => {
                if discarded.last_sequence < from {
                    return DiscardImpact::NotInScene;
                }
                // Кадры начала сцены (≥ S) потеряны до подтверждения: сцена началась бы с дырой.
                state.status = GateStatus::HoldOverflowed { from };
                DiscardImpact::RefusesStart
            }
            (SceneStream::Main, GateStatus::Confirmed { from }) => discarded
                .clipped_from(from)
                .map_or(DiscardImpact::NotInScene, DiscardImpact::Gap),
            (SceneStream::Secondary, GateStatus::Proposed { from }) => {
                state.status = GateStatus::HoldOverflowed { from };
                DiscardImpact::RefusesStart
            }
            (SceneStream::Secondary, GateStatus::Confirmed { .. }) => DiscardImpact::Gap(discarded),
        }
    }

    /// Что значит для сцены потеря кадра `sequence` (брак очереди, нечитаемый буфер). Решение и возможный отказ
    /// старта делаются под одним замком.
    pub(crate) fn classify_loss(
        &self,
        stream: SceneStream,
        sequence: FrameSequence,
        timestamp: SensorTimestamp,
    ) -> LossImpact {
        let mut state = self.lock();
        // Конец сцены уже назначен: кадр, потерянный после него (очередь продолжает наполняться, пока поток не
        // остановлен), в сцену не входил бы. Без этой проверки после конца по пределу объёма в журнале появлялось
        // ложное `scene_frame_not_recorded` за `last_seq` (телефон, `sim-04`).
        if state.paused || self.latch.is_ended() {
            return LossImpact::NotInScene;
        }
        if !state.is_in_scene(stream, sequence, timestamp) {
            return LossImpact::NotInScene;
        }
        match state.status {
            GateStatus::Proposed { from } => {
                // Сцена ещё не началась: потеря кадра границы — отказ старта, а не конец сцены.
                state.status = GateStatus::HoldOverflowed { from };
                LossImpact::RefusesStart
            }
            _ => LossImpact::EndsScene,
        }
    }
}

/// Как выброс принятых кадров при смене потока сказывается на сцене.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiscardImpact {
    /// Выброшенные кадры в сцену не входили (граница закрыта, пауза, кадры раньше S): называть нечего.
    NotInScene,
    /// Сцена ещё не началась, а выброшены кадры её начала: старт по этой границе отказан (приложение её отменит).
    RefusesStart,
    /// Сцена идёт: выброшенные кадры входили бы в неё, пропуск надо назвать. Номера уже обрезаны по границе S.
    Gap(FramesNotRecorded),
}

/// Снимок границы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GateView {
    pub(crate) status: GateStatus,
    pub(crate) epoch: u64,
    pub(crate) main_start: Option<SensorTimestamp>,
    pub(crate) last_main_timestamp: Option<SensorTimestamp>,
}

/// Как потеря кадра сказывается на сцене.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LossImpact {
    /// Кадр в сцену не входил (до границы, граница закрыта, пауза): потеря сцену не портит.
    NotInScene,
    /// Сцена ещё не началась: старт по этой границе отказан (приложение отменит границу и повторит).
    RefusesStart,
    /// Кадр был бы в сцене: сцена кончается (FR69).
    EndsScene,
}

#[cfg(test)]
#[path = "gate_tests.rs"]
mod tests;
