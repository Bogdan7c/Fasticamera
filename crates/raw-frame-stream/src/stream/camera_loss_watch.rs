//! «Потери камеры» на приёме: дыры в метках `SENSOR_TIMESTAMP` показываемой эпохи против темпа потока.
//!
//! # Что считается потерей
//! Reader камеры отдаёт кадры строго по порядку съёмки (очередь `AImageReader`), поэтому поток видит
//! метки сенсора подряд. Если между двумя соседними кадрами прошло заметно больше обычного шага, камера
//! не донесла кадры до потока: HAL потерял буфер (`onCaptureBufferLost`), снимок не удался целиком или
//! reader не смог забрать кадр. Такие кадры не получают номера потока — без этого счётчика их не видно.
//!
//! Исчерпание пула reader-а (`dropped_pool_exhausted`) потерей НЕ является: кадр ждёт в очереди reader-а
//! и приходит позже со своей меткой, дыры в метках нет.
//!
//! Итог наблюдения — свойство пришедшего кадра ([`CameraLossBeforeFrame`]: «перед этим кадром камера
//! потеряла N»). Его несёт лизинг кадра, и потребитель (рекордер серий) складывает потери ровно по своим
//! кадрам — без снимков счётчиков «до» и «после», которые захватили бы чужие дыры.
//!
//! # Опора темпа
//! Порог дыры — общее правило `camera_contract::sensor_cadence` (то же, что у проверки серии). Опора —
//! медиана последних [`PACE_WINDOW_INTERVALS`] интервалов, а не `FRAME_DURATION` из метаданных (этот
//! телефон отдаёт его неверно, решение DN13). Медиана не замечает одиночную дыру и плавно идёт за AE,
//! когда тот сам меняет темп. В окно попадают и интервалы-дыры: иначе после резкой смены темпа
//! (например, 30 → 15 к/с) опора никогда бы не догнала поток и считала бы потерей каждый кадр.
//!
//! # Намеренная остановка съёмки
//! Пауза потока (вход в настройки, решение 350) останавливает повторяющийся запрос, но сессия, reader и
//! эпоха остаются. Первый кадр после возврата пришёл бы через «длину паузы» и выглядел бы как дыра в
//! сотни кадров. Поэтому владелец запроса (бэкенд камеры) говорит потоку о намерении:
//! * «повторяющийся запрос остановлен» — кадры, что ещё приходят (хвост запроса в пути, разовые
//!   снимки), не судятся: темпа, с которым их сравнивать, больше нет;
//! * «повторяющийся запрос возобновлён» — опора начинается с нуля, как в новой эпохе.
//!
//! Это сигнал намерения, а не догадка «очень длинная дыра = пауза»: настоящая длинная дыра (камера
//! перестала отдавать кадры, а запрос стоит) по-прежнему считается.
//!
//! # Известные ограничения (сознательные)
//! * **Устойчивое падение темпа не считается.** Если камера начала стабильно отдавать каждый второй
//!   кадр (60 → фактически 30 к/с), медиана окна за `PACE_WINDOW_INTERVALS / 2 + 1` = 4 интервала
//!   переходит на новый шаг, и дальше кадры идут «в темпе». Счётчик ловит разовые дыры, а не устойчивое
//!   падение темпа; падение темпа видно по самим меткам (шаг серии против заказанной частоты).
//! * Резкая смена темпа самой камерой (AE сразу вдвое удлинил шаг) по той же причине неотличима от
//!   «теряется каждый второй кадр», пока медиана не перейдёт на новый шаг: до 4 ложных потерь на такую
//!   смену. Плавная смена темпа ложных потерь не даёт.
//! * Первые [`PACE_MIN_INTERVALS`] интервалов эпохи (и после возобновления запроса) только набирают
//!   опору и не судятся: дыра в самом начале не посчитается.
//! * **Хвост старого запроса после короткой паузы.** Сигнал «возобновлён» отрезает только то, что
//!   пришло ДО него. Если пауза короче задержки конвейера камеры и хвост старого запроса из
//!   ≥ [`PACE_MIN_INTERVALS`] + 1 = 4 кадров приходит уже ПОСЛЕ сигнала, этот хвост набирает опору как
//!   новый поток, и первый кадр нового запроса получает ложную дыру длиной в паузу. Отличить хвост от
//!   нового запроса по меткам нельзя; на практике пауза (вход в настройки) много длиннее конвейера.
//! * **Разовый снимок поверх идущего запроса.** Пока повторяющийся запрос идёт, кадры разового снимка
//!   (снимок со вспышкой, триггер фокуса) судятся как кадры потока. Если у снимка длинная экспозиция
//!   или длительность кадра, сам снимок и ближайший кадр потока после него могут прийти через интервал
//!   больше порога — это ложная дыра, хотя камера ничего не теряла.
//!
//! # Сброс и лог
//! Опора принадлежит эпохе: кадр другой эпохи (новая сессия камеры, перезапуск потока, обмен с тёплой
//! камерой) начинает опору заново. Счётчики потерь при этом НЕ обнуляются: они монотонны на всю жизнь
//! потока. Наблюдение идёт под замком хаба из колбэка камеры, поэтому строку лога оно не пишет, а
//! отдаёт значение [`CameraLossLogEvent`] (первая дыра отрезка опоры и итог отрезка), которое печатается
//! уже после замка — на перегреве это две строки на отрезок, а не строка на каждую дыру.

use std::collections::VecDeque;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::sensor_cadence;

use super::StreamEpoch;
use super::deferred::Deferred;
use super::state::HubState;
use crate::counters::{CameraLossBeforeFrame, StreamAccounting};

/// Сколько последних интервалов держит опора темпа. 7 интервалов — четверть секунды при 30 к/с: окно
/// не замечает одиночную дыру (медиана), но и после резкой смены темпа догоняет поток за 4 кадра.
pub(super) const PACE_WINDOW_INTERVALS: usize = 7;

/// Сколько интервалов эпохи нужно, чтобы начать судить о дырах: медиана трёх уже не сдвигается одной
/// дырой, а меньше — опоры нет.
pub(super) const PACE_MIN_INTERVALS: usize = 3;

/// Что значит пришедший кадр для хода меток (итог наблюдения; счётчики растут только на `Gap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CadenceVerdict {
    /// Первый кадр эпохи (или первый после сброса): опора начата заново, судить не с чем.
    PaceRestarted,
    /// Опора ещё набирается: интервал запомнен, но не судится.
    LearningPace,
    /// Кадр пришёл в темпе.
    OnPace,
    /// Перед кадром дыра: камера потеряла `missing_frames` кадров.
    Gap { missing_frames: u64 },
    /// Метка не позже прошлой (reader так не делает): не судится, опора начинается заново с этого кадра.
    NotAfterPrevious,
    /// Повторяющийся запрос остановлен (хвост запроса в пути или разовый снимок): темпа нет, не судится.
    RepeatingStopped,
}

impl CadenceVerdict {
    /// Что этот вердикт говорит потребителю кадра.
    pub(super) fn loss_before_frame(self) -> CameraLossBeforeFrame {
        match self {
            Self::OnPace => CameraLossBeforeFrame::OnPace,
            Self::Gap { missing_frames } => CameraLossBeforeFrame::Lost { frames: missing_frames },
            Self::PaceRestarted | Self::LearningPace | Self::NotAfterPrevious | Self::RepeatingStopped => {
                CameraLossBeforeFrame::NotJudged
            }
        }
    }
}

/// Строка лога о потерях камеры: решается под замком, печатается после него ([`Self::write_to_log`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CameraLossLogEvent {
    /// Первая дыра отрезка опоры: когда она случилась и сколько стоила.
    FirstGap {
        missing_frames: u64,
        timestamp: SensorTimestamp,
    },
    /// Отрезок опоры закончился (смена эпохи, остановка запроса, сброс), и в нём были дыры: итог.
    RunSummary { gaps: u64, lost_frames: u64 },
}

impl CameraLossLogEvent {
    /// Печатает строку. Зовётся строго без замка хаба (см. `Deferred`).
    pub(super) fn write_to_log(self) {
        match self {
            Self::FirstGap {
                missing_frames,
                timestamp,
            } => tracing::warn!(
                missing_frames,
                ?timestamp,
                "дыра в метках сенсора: камера не донесла кадры до потока (дальнейшие дыры отрезка — в итоге)"
            ),
            Self::RunSummary { gaps, lost_frames } => tracing::warn!(
                gaps,
                lost_frames,
                "итог отрезка опоры темпа: камера не донесла кадры до потока"
            ),
        }
    }
}

/// Идёт ли повторяющийся запрос (со слов его владельца — бэкенда камеры).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum RepeatingRequest {
    /// Запрос стоит (или о нём ничего не сказано — поток по умолчанию судит кадры).
    #[default]
    Running,
    /// Запрос намеренно остановлен: кадры не судятся до возобновления.
    Stopped,
}

/// Дыры текущего отрезка опоры — только для лога (счётчики — в `StreamAccounting`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct GapRun {
    gaps: u64,
    lost_frames: u64,
}

/// Опора темпа показываемой эпохи: последняя метка и окно последних интервалов.
#[derive(Debug, Default)]
pub(super) struct CameraLossWatch {
    /// Чья опора; кадр другой эпохи сбрасывает её.
    epoch: Option<StreamEpoch>,
    last_timestamp: Option<SensorTimestamp>,
    /// Последние интервалы, нс (старейший спереди), не больше [`PACE_WINDOW_INTERVALS`].
    recent_intervals: VecDeque<u64>,
    repeating: RepeatingRequest,
    run: GapRun,
}

/// Итог одного наблюдения: вердикт кадра и строка лога, если её пора напечатать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Observation {
    pub(super) verdict: CadenceVerdict,
    pub(super) log: Option<CameraLossLogEvent>,
}

impl CameraLossWatch {
    /// Учитывает кадр эпохи `epoch` с меткой `timestamp` (кадры подаются в порядке прихода).
    pub(super) fn observe(&mut self, epoch: StreamEpoch, timestamp: SensorTimestamp) -> Observation {
        if self.epoch != Some(epoch) {
            // Новая эпоха — новая сессия со своим запросом: он идёт, пока не сказано обратное.
            self.repeating = RepeatingRequest::Running;
            let log = self.restart_pace(epoch, Some(timestamp));
            return Observation {
                verdict: CadenceVerdict::PaceRestarted,
                log,
            };
        }
        if self.repeating == RepeatingRequest::Stopped {
            return Observation {
                verdict: CadenceVerdict::RepeatingStopped,
                log: None,
            };
        }
        let Some(previous) = self.last_timestamp else {
            // Первый кадр после возобновления запроса: опора с нуля.
            self.last_timestamp = Some(timestamp);
            return Observation {
                verdict: CadenceVerdict::PaceRestarted,
                log: None,
            };
        };
        let interval_nanos = timestamp.as_nanos().saturating_sub(previous.as_nanos());
        let interval_nanos = match u64::try_from(interval_nanos) {
            Ok(interval_nanos) if interval_nanos > 0 => interval_nanos,
            _ => {
                let log = self.restart_pace(epoch, Some(timestamp));
                return Observation {
                    verdict: CadenceVerdict::NotAfterPrevious,
                    log,
                };
            }
        };
        // Судим по опоре ДО этого интервала, потом кладём его в окно (см. описание модуля).
        let verdict = match self.reference_interval_nanos() {
            None => CadenceVerdict::LearningPace,
            Some(reference) => match sensor_cadence::frames_missing_in_interval(interval_nanos, reference) {
                0 => CadenceVerdict::OnPace,
                missing_frames => CadenceVerdict::Gap { missing_frames },
            },
        };
        self.remember_interval(interval_nanos);
        self.last_timestamp = Some(timestamp);
        let log = self.note_gap_for_log(verdict, timestamp);
        Observation { verdict, log }
    }

    /// Владелец запроса намеренно остановил повторяющийся запрос эпохи `epoch`: опора закончилась,
    /// кадры не судятся до [`Self::repeating_request_resumed`]. Возвращает итог закончившегося отрезка.
    pub(super) fn repeating_request_stopped(&mut self, epoch: StreamEpoch) -> Option<CameraLossLogEvent> {
        self.repeating = RepeatingRequest::Stopped;
        self.restart_pace(epoch, None)
    }

    /// Повторяющийся запрос эпохи `epoch` снова пошёл: опора начинается с нуля со следующего кадра.
    pub(super) fn repeating_request_resumed(&mut self, epoch: StreamEpoch) -> Option<CameraLossLogEvent> {
        self.repeating = RepeatingRequest::Running;
        self.restart_pace(epoch, None)
    }

    /// Опора начинается заново (с кадра `timestamp`, если он есть) для эпохи `epoch`. Итог прежнего
    /// отрезка — строкой лога, если в нём были дыры.
    fn restart_pace(&mut self, epoch: StreamEpoch, timestamp: Option<SensorTimestamp>) -> Option<CameraLossLogEvent> {
        self.epoch = Some(epoch);
        self.last_timestamp = timestamp;
        self.recent_intervals.clear();
        let finished = std::mem::take(&mut self.run);
        (finished.gaps > 0).then_some(CameraLossLogEvent::RunSummary {
            gaps: finished.gaps,
            lost_frames: finished.lost_frames,
        })
    }

    /// Копит дыры отрезка; строка лога — только на первую дыру (итог — при конце отрезка).
    fn note_gap_for_log(&mut self, verdict: CadenceVerdict, timestamp: SensorTimestamp) -> Option<CameraLossLogEvent> {
        let CadenceVerdict::Gap { missing_frames } = verdict else {
            return None;
        };
        self.run.gaps += 1;
        self.run.lost_frames = self.run.lost_frames.saturating_add(missing_frames);
        (self.run.gaps == 1).then_some(CameraLossLogEvent::FirstGap {
            missing_frames,
            timestamp,
        })
    }

    fn remember_interval(&mut self, interval_nanos: u64) {
        while self.recent_intervals.len() >= PACE_WINDOW_INTERVALS {
            self.recent_intervals.pop_front();
        }
        self.recent_intervals.push_back(interval_nanos);
    }

    /// Медиана окна (верхняя из двух средних при чётном числе — как у проверки серии); `None`, пока
    /// интервалов меньше [`PACE_MIN_INTERVALS`].
    fn reference_interval_nanos(&self) -> Option<u64> {
        if self.recent_intervals.len() < PACE_MIN_INTERVALS {
            return None;
        }
        // Копия окна на стеке: зовётся под замком хаба из колбэка камеры, выделять память здесь незачем.
        let mut sorted = [0_u64; PACE_WINDOW_INTERVALS];
        let filled = self.recent_intervals.len().min(PACE_WINDOW_INTERVALS);
        for (slot, interval) in sorted.iter_mut().zip(self.recent_intervals.iter()) {
            *slot = *interval;
        }
        let window = &mut sorted[..filled];
        window.sort_unstable();
        window.get(filled / 2).copied()
    }
}

impl HubState {
    /// Кадр показываемой эпохи пришёл: проверить ход меток и посчитать потери камеры, если есть дыра.
    /// Возвращает свойство кадра для его лизинга; строку лога откладывает за замок.
    pub(super) fn watch_camera_losses(
        &mut self,
        epoch: StreamEpoch,
        timestamp: SensorTimestamp,
        deferred: &mut Deferred,
    ) -> CameraLossBeforeFrame {
        let observation = self.camera_loss_watch.observe(epoch, timestamp);
        if let CadenceVerdict::Gap { missing_frames } = observation.verdict {
            StreamAccounting::bump(&self.accounting.camera_loss_gaps);
            self.accounting.add(&self.accounting.camera_lost_frames, missing_frames);
        }
        if let Some(event) = observation.log {
            deferred.log_camera_loss_later(event);
        }
        observation.verdict.loss_before_frame()
    }

    /// Повторяющийся запрос эпохи `epoch` остановлен намеренно. Чужая (тёплая, прошлая) эпоха — no-op:
    /// опора следит только за показываемой, а тёплая начнёт свою с нуля при обмене.
    pub(super) fn note_repeating_request_stopped(&mut self, epoch: StreamEpoch, deferred: &mut Deferred) {
        if !self.accepts(epoch) {
            return;
        }
        if let Some(event) = self.camera_loss_watch.repeating_request_stopped(epoch) {
            deferred.log_camera_loss_later(event);
        }
    }

    /// Повторяющийся запрос эпохи `epoch` возобновлён. Чужая эпоха — no-op (см. выше).
    pub(super) fn note_repeating_request_resumed(&mut self, epoch: StreamEpoch, deferred: &mut Deferred) {
        if !self.accepts(epoch) {
            return;
        }
        if let Some(event) = self.camera_loss_watch.repeating_request_resumed(epoch) {
            deferred.log_camera_loss_later(event);
        }
    }
}

#[cfg(test)]
#[path = "camera_loss_watch_tests.rs"]
mod tests;
