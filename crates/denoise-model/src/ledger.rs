//! Учёт памяти временного слоя — единственный владелец правила «можно ли сложить этот кадр с
//! памятью или память надо начать заново, и почему».
//!
//! # Порядок проверок (первая сработавшая — причина)
//! 1. Кадров ещё не было → [`RestartReason::FirstFrame`] (просьба о сбросе до первого кадра
//!    причиной не становится: памяти ещё нет, сбрасывать нечего).
//! 2. Внешняя просьба о сбросе → [`RestartReason::Requested`] с причиной просьбы.
//! 3. Другой поток (камера или поколение потока) → [`RestartReason::StreamChanged`].
//! 4. Номер кадра не больше номера памяти → [`RestartReason::OutOfOrder`] (перемотка стенда без
//!    просьбы о сбросе; при допущении неподвижности иначе это никто не поймает).
//! 5. Нет модели шума → [`RestartReason::NoNoiseModel`]: без порога слой не складывает.
//! 6. Экспозиция текущего кадра или памяти не известна → [`RestartReason::ExposureUnreported`].
//! 7. Модуль движения не ответил → [`RestartReason::MotionUnavailable`].
//! 8. Модуль движения ответил, но не уверен: ожидаемая ошибка выше допуска совмещения
//!    ([`AlignmentTolerance`], общий параметр слоя) → [`RestartReason::MotionUnreliable`]. Это не
//!    «нет ответа» (п. 7): ответ есть, но складывать по нему — двоить края. Типичный случай —
//!    ответ одного гироскопа на камере с оптическим стабилизатором (ошибка ≈ весь сдвиг, пиксели);
//!    допущение неподвижности (штатив) этой проверки не проходит — у него ошибки нет по смыслу.
//!
//! Пропуск кадров (номер прыгнул больше чем на 1) сам память не сбрасывает (решение DN29):
//! если движение через дыру известно, кадр складывается, а пропуск называется в решении и в
//! счётчиках. Не известно — сработает п. 7.
//!
//! # Чем учёт НЕ владеет
//! Значениями памяти и картой накопления (их держит исполнитель решения — эталон
//! [`crate::driver`] или GPU-crate). Если исполнитель не смог выполнить решение, он обязан
//! попросить сброс ([`MemoryResetCause::ProcessingFailed`]): учёт уже считает кадр сложенным.

use camera_contract::frame_passport::FrameSequence;
use camera_motion::{NoMotionReason, PixelDistance, StreamKey};
use noise_model::NoModelReason;

use crate::alignment::{FrameAlignment, PlaneTransform};
use crate::exposure::{ExposureRatio, FrameExposure};
use crate::noise_thresholds::{NoiseThresholds, SampleNoise};
use crate::params::AlignmentTolerance;

/// Почему память сбрасывают снаружи (не из-за фактов кадра).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryResetCause {
    /// Перемотка серии на стенде.
    Seek,
    /// Слой включили заново (выключенный слой память не ведёт).
    Reenabled,
    /// Смена объектива.
    LensChanged,
    /// Смена режима (формат, частота, разрешение).
    ModeChanged,
    /// Поток перезапущен (известно вызывающему раньше, чем придёт кадр нового поколения).
    StreamRestarted,
    /// Приложение вернулось из фона: камера и сенсор могли сместиться без непрерывной истории.
    ReturnedFromBackground,
    /// Поверхность вывода или swapchain пересоздана со сбросом контекста превью.
    SurfaceLost,
    /// Исполнитель не смог выполнить решение: память в неизвестном состоянии.
    ProcessingFailed,
    /// Явная просьба (кнопка стенда, сценарий).
    Explicit,
    /// Начало RAW-сцены: рендер сбрасывает память алгоритмов перед первым кадром сцены, чтобы и телефон, и порт
    /// начинали сцену с одного и того же чистого листа (решения E98, E99, FR87).
    SceneStart,
}

/// Почему память начата заново.
#[derive(Debug, Clone, PartialEq)]
pub enum RestartReason {
    FirstFrame,
    /// Сброс по внешней просьбе (первой с прошлого кадра).
    Requested(MemoryResetCause),
    StreamChanged,
    /// Номер кадра не после памяти.
    OutOfOrder {
        memory: FrameSequence,
        frame: FrameSequence,
    },
    NoNoiseModel(NoModelReason),
    ExposureUnreported,
    MotionUnavailable(NoMotionReason),
    /// Модуль движения ответил с ожидаемой ошибкой выше допуска: совмещение ненадёжно.
    MotionUnreliable {
        /// Ожидаемая ошибка ответа у оптической оси, пиксели плоскости.
        expected_error: PixelDistance,
        /// Допуск, с которым сравнивали.
        tolerance: AlignmentTolerance,
    },
}

/// Вид причины без подробностей — ключ счётчиков.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RestartKind {
    FirstFrame,
    Requested(MemoryResetCause),
    StreamChanged,
    OutOfOrder,
    NoNoiseModel,
    ExposureUnreported,
    MotionUnavailable,
    MotionUnreliable,
}

impl RestartReason {
    /// Вид причины.
    pub fn kind(&self) -> RestartKind {
        match self {
            Self::FirstFrame => RestartKind::FirstFrame,
            Self::Requested(cause) => RestartKind::Requested(*cause),
            Self::StreamChanged => RestartKind::StreamChanged,
            Self::OutOfOrder { .. } => RestartKind::OutOfOrder,
            Self::NoNoiseModel(_) => RestartKind::NoNoiseModel,
            Self::ExposureUnreported => RestartKind::ExposureUnreported,
            Self::MotionUnavailable(_) => RestartKind::MotionUnavailable,
            Self::MotionUnreliable { .. } => RestartKind::MotionUnreliable,
        }
    }
}

/// Факты кадра, по которым учёт решает.
#[derive(Debug, Clone, Copy)]
pub struct FrameFacts<'a> {
    /// Из какого потока кадр.
    pub stream: &'a StreamKey,
    /// Номер кадра в потоке.
    pub sequence: FrameSequence,
    /// Пороги шума кадра.
    pub noise: &'a NoiseThresholds,
    /// Как ПОСЛЕДНИЙ кадр памяти (не обязательно предыдущий по номеру — через пропуск) лёг на
    /// этот, в координатах плоскости. Опорный кадр запроса к модулю движения — последний
    /// сложенный кадр.
    pub alignment: &'a FrameAlignment,
    /// Экспозиция кадра.
    pub exposure: FrameExposure,
}

/// Решение по кадру.
#[derive(Debug, Clone, PartialEq)]
pub enum FrameDecision {
    /// Память начать заново с этого кадра: выход = вход, карта накопления = 1.
    Restart(RestartReason),
    /// Сложить кадр с памятью.
    Fold(FoldPlan),
}

/// Как сложить кадр с памятью.
#[derive(Debug, Clone, PartialEq)]
pub struct FoldPlan {
    /// Текущая экспозиция / опорная экспозиция памяти.
    pub exposure_ratio: ExposureRatio,
    /// Где точка текущего кадра лежит в памяти.
    pub alignment: FoldAlignment,
    /// Шум отсчётов текущего кадра.
    pub noise: SampleNoise,
    /// Сколько кадров пропущено между памятью и этим кадром (0 — подряд).
    pub skipped_frames: u64,
}

/// Совмещение, с которым складывают (только то, что разрешает сложение).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FoldAlignment {
    /// Явное допущение неподвижности.
    AssumedStatic,
    /// Ответ модуля движения.
    Motion {
        transform: PlaneTransform,
        expected_error: PixelDistance,
    },
}

/// Что учёт помнит о памяти.
#[derive(Debug, Clone, PartialEq)]
struct HeldMemory {
    stream: StreamKey,
    /// Номер последнего кадра, вошедшего в память.
    last_sequence: FrameSequence,
    /// Экспозиция, в единицах которой хранится память (кадр начала памяти).
    reference_exposure: FrameExposure,
    /// Кадров с начала памяти (включая начавший).
    frames_held: u64,
}

/// Снимок состояния учёта памяти для отката неотправленного кадра (бэклог № 27).
#[derive(Debug, Clone)]
pub struct MemoryLedgerSnapshot {
    memory: Option<HeldMemory>,
    pending_reset: Option<MemoryResetCause>,
    seen_frame: bool,
    accounting: LedgerAccounting,
}

/// Учёт памяти временного слоя.
#[derive(Debug, Clone, Default)]
pub struct MemoryLedger {
    memory: Option<HeldMemory>,
    /// Первая внешняя просьба о сбросе с прошлого кадра.
    pending_reset: Option<MemoryResetCause>,
    /// Был ли хоть один кадр (отличает «первый кадр» от «память сброшена»).
    seen_frame: bool,
    accounting: LedgerAccounting,
}

impl MemoryLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Снять снимок состояния учёта перед записью команд GPU, чтобы при отмене сабмита
    /// откатить незафиксированный кадр через [`Self::restore`].
    pub fn snapshot(&self) -> MemoryLedgerSnapshot {
        MemoryLedgerSnapshot {
            memory: self.memory.clone(),
            pending_reset: self.pending_reset,
            seen_frame: self.seen_frame,
            accounting: self.accounting.clone(),
        }
    }

    /// Восстановить состояние учёта из снимка (отмена неотправленного на GPU кадра).
    pub fn restore(&mut self, snapshot: MemoryLedgerSnapshot) {
        self.memory = snapshot.memory;
        self.pending_reset = snapshot.pending_reset;
        self.seen_frame = snapshot.seen_frame;
        self.accounting = snapshot.accounting;
    }

    /// Попросить сброс памяти. Память перестаёт считаться действительной сразу; причина станет
    /// причиной начала памяти на следующем кадре. Несколько просьб до кадра — причиной остаётся
    /// первая (она объясняет, почему память пропала), остальные только считаются.
    pub fn request_reset(&mut self, cause: MemoryResetCause) {
        self.memory = None;
        self.accounting.reset_requests += 1;
        if self.seen_frame && self.pending_reset.is_none() {
            self.pending_reset = Some(cause);
        }
    }

    /// Обновить эталонную экспозицию удерживаемой памяти после мягкой перевязки якоря (`SoftRebase`):
    /// начиная со следующего кадра память хранится в экспозиции текущего кадра.
    pub fn rebase_reference_exposure(&mut self, exposure: FrameExposure) {
        if let Some(memory) = &mut self.memory {
            memory.reference_exposure = exposure;
        }
    }

    /// Решение по кадру. `alignment_tolerance` — допуск совмещения из общих параметров слоя
    /// (`TemporalParams::alignment_tolerance`); подаётся на каждый кадр, потому что параметры
    /// могут смениться между кадрами. Учёт сразу считает решение выполненным (см. модуль-док).
    pub fn decide(&mut self, facts: &FrameFacts<'_>, alignment_tolerance: AlignmentTolerance) -> FrameDecision {
        let decision = match self.restart_reason(facts, alignment_tolerance) {
            Err(reason) => FrameDecision::Restart(reason),
            Ok(plan) => FrameDecision::Fold(plan),
        };
        self.commit(facts, &decision);
        decision
    }

    /// Счётчики и состояние памяти.
    pub const fn accounting(&self) -> &LedgerAccounting {
        &self.accounting
    }

    /// Кадров в памяти с её начала (0 — памяти нет).
    pub fn frames_held(&self) -> u64 {
        self.memory.as_ref().map_or(0, |memory| memory.frames_held)
    }

    /// Проверки по порядку из модуль-дока: `Err` — причина начать заново, `Ok` — план сложения.
    fn restart_reason(
        &self,
        facts: &FrameFacts<'_>,
        alignment_tolerance: AlignmentTolerance,
    ) -> Result<FoldPlan, RestartReason> {
        if !self.seen_frame {
            return Err(RestartReason::FirstFrame);
        }
        if let Some(cause) = self.pending_reset {
            return Err(RestartReason::Requested(cause));
        }
        // Памяти нет только после просьбы о сбросе, а она уже проверена; ветка — на случай
        // нарушения этого инварианта, причиной называем «явный сброс», а не молчим.
        let Some(memory) = &self.memory else {
            return Err(RestartReason::Requested(MemoryResetCause::Explicit));
        };
        if memory.stream != *facts.stream {
            return Err(RestartReason::StreamChanged);
        }
        if facts.sequence <= memory.last_sequence {
            return Err(RestartReason::OutOfOrder {
                memory: memory.last_sequence,
                frame: facts.sequence,
            });
        }
        let noise = match facts.noise {
            NoiseThresholds::Ready(noise) => *noise,
            NoiseThresholds::Unavailable(reason) => return Err(RestartReason::NoNoiseModel(*reason)),
        };
        let exposure_ratio =
            exposure_ratio(facts.exposure, memory.reference_exposure).ok_or(RestartReason::ExposureUnreported)?;
        let alignment = match facts.alignment {
            FrameAlignment::AssumedStatic => FoldAlignment::AssumedStatic,
            FrameAlignment::Aligned {
                transform,
                expected_error,
            } => {
                // Ответ есть, но если модуль сам не уверен сильнее допуска — сложение двоило бы края.
                if !alignment_tolerance.admits(*expected_error) {
                    return Err(RestartReason::MotionUnreliable {
                        expected_error: *expected_error,
                        tolerance: alignment_tolerance,
                    });
                }
                FoldAlignment::Motion {
                    transform: *transform,
                    expected_error: *expected_error,
                }
            }
            FrameAlignment::Unavailable(reason) => return Err(RestartReason::MotionUnavailable(reason.clone())),
        };
        Ok(FoldPlan {
            exposure_ratio,
            alignment,
            noise,
            skipped_frames: facts.sequence.0 - memory.last_sequence.0 - 1,
        })
    }

    /// Обновить память и счётчики по принятому решению.
    fn commit(&mut self, facts: &FrameFacts<'_>, decision: &FrameDecision) {
        self.seen_frame = true;
        self.pending_reset = None;
        match decision {
            FrameDecision::Restart(reason) => {
                self.memory = Some(HeldMemory {
                    stream: facts.stream.clone(),
                    last_sequence: facts.sequence,
                    reference_exposure: facts.exposure,
                    frames_held: 1,
                });
                self.accounting.count_restart(reason);
            }
            FrameDecision::Fold(plan) => {
                if let Some(memory) = &mut self.memory {
                    memory.last_sequence = facts.sequence;
                    memory.frames_held = memory.frames_held.saturating_add(1);
                }
                self.accounting.folds += 1;
                if plan.skipped_frames > 0 {
                    self.accounting.folds_across_gap += 1;
                }
            }
        }
    }
}

/// Множитель экспозиции, если обе известны.
fn exposure_ratio(current: FrameExposure, reference: FrameExposure) -> Option<ExposureRatio> {
    match (current, reference) {
        (FrameExposure::Known(current), FrameExposure::Known(reference)) => ExposureRatio::between(current, reference),
        _ => None,
    }
}

/// Счётчики учёта.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LedgerAccounting {
    restarts: Vec<(RestartKind, u64)>,
    last_restart: Option<RestartReason>,
    folds: u64,
    folds_across_gap: u64,
    reset_requests: u64,
}

impl LedgerAccounting {
    fn count_restart(&mut self, reason: &RestartReason) {
        let kind = reason.kind();
        match self.restarts.iter_mut().find(|(counted, _)| *counted == kind) {
            Some((_, count)) => *count += 1,
            None => self.restarts.push((kind, 1)),
        }
        self.last_restart = Some(reason.clone());
    }

    /// Сколько раз память начиналась по причине вида `kind`.
    pub fn restarts_of(&self, kind: RestartKind) -> u64 {
        self.restarts
            .iter()
            .find(|(counted, _)| *counted == kind)
            .map_or(0, |(_, count)| *count)
    }

    /// Все начала памяти.
    pub fn total_restarts(&self) -> u64 {
        self.restarts.iter().map(|(_, count)| count).sum()
    }

    /// Последняя причина начала памяти.
    pub const fn last_restart(&self) -> Option<&RestartReason> {
        self.last_restart.as_ref()
    }

    /// Сложенных кадров.
    pub const fn folds(&self) -> u64 {
        self.folds
    }

    /// Сложенных через пропуск кадров.
    pub const fn folds_across_gap(&self) -> u64 {
        self.folds_across_gap
    }

    /// Внешних просьб о сбросе (включая слившиеся в одну причину).
    pub const fn reset_requests(&self) -> u64 {
        self.reset_requests
    }
}

#[cfg(test)]
#[path = "ledger_tests.rs"]
mod tests;
