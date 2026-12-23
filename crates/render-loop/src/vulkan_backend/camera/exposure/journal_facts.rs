//! Факты AE для журнала «чёрного ящика» (слой `exposure`, flight-recorder 05): что runner решил на кадре и чем кончился
//! каждый замер. Здесь только ФАКТЫ владельца состояния; перевод в записи `ae_frame` / `ae_metering` — в
//! `journal::exposure` (словарь журнала runner не знает).
//!
//! # Инварианты
//! 1. Журнал только наблюдает (E10): ничто из этого модуля не возвращает значения, от которого зависело бы решение
//!    AE. Факты строятся ЛЕНИВО (внутри замыкания отдачи записи), поэтому выключенный слой не стоит ни работы, ни памяти.
//! 2. Вердикт замера берётся из ТОЙ ЖЕ ветки, что увеличивает соответствующий счётчик `AutoExposureCounters` (E21):
//!    шесть исходов даёт `IngestOutcome` контроллера (он же и считает), три — причина пропуска кадра
//!    (`SkippedMeasurement`), два считает сам runner рядом с вызовом наблюдателя.
//! 3. Наблюдатель замеров ([`MeteringObserver`]) не владеет состоянием runner: он получает копию факта и ничего не
//!    возвращает.

use camera_contract::auto_exposure::{
    ExposureAuthority, ExposureProposal, ExposureTrackingPause, MeasurementQuality, MeteredArea, ProposalConvergence,
};
use camera_contract::geometry::PixelSize;
use camera_contract::three_a::{AeAfLock, PointOfInterest};
use scene_estimation::exposure::{ExposureMeasurement, ExposureMeasurementError, IngestOutcome, SkippedMeasurement};

use super::ExposureRunner;

/// Чем кончился замер кадра или почему кадр не измерен. Ровно те исходы, что считает `AutoExposureCounters`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeteringVerdict {
    /// Замер принят контроллером.
    Accepted,
    /// Исполнитель замера не дал результата.
    Failed,
    /// Замер чужой области отброшен.
    RejectedForeignArea,
    /// Устаревший замер отброшен.
    RejectedStale,
    /// Экспозиция ручная: замер ничего не решает.
    IgnoredManual,
    /// Цель держит замок или пауза слежения.
    IgnoredHolding,
    /// У кадра нет спаренных выдержки и ISO.
    SkippedNoPairedExposure,
    /// Метка экспозиции запроса кадра не вернулась.
    SkippedNoExposureStamp,
    /// Исполнитель замера занят.
    SkippedMeterBusy,
    /// Область замера построить не удалось.
    SkippedAreaUnavailable,
    /// Статистика чужого потока отброшена.
    StatisticsStale,
}

impl MeteringVerdict {
    /// Исход приёма замера контроллером.
    pub(super) fn of_ingest(outcome: IngestOutcome) -> Self {
        match outcome {
            IngestOutcome::Accepted => Self::Accepted,
            IngestOutcome::MeasurementFailed => Self::Failed,
            IngestOutcome::RejectedForeignArea => Self::RejectedForeignArea,
            IngestOutcome::RejectedStale => Self::RejectedStale,
            IngestOutcome::IgnoredManual => Self::IgnoredManual,
            IngestOutcome::IgnoredHolding => Self::IgnoredHolding,
        }
    }

    /// Причина, по которой кадр не дошёл до замера.
    pub(super) fn of_skip(reason: SkippedMeasurement) -> Self {
        match reason {
            SkippedMeasurement::NoPairedExposure => Self::SkippedNoPairedExposure,
            SkippedMeasurement::NoExposureStamp => Self::SkippedNoExposureStamp,
            SkippedMeasurement::MeterBusy => Self::SkippedMeterBusy,
        }
    }
}

/// Что стало со статистикой кадра, отданной замеру: взята ли она в работу. Чем кончился сам замер, говорит
/// [`MeteringVerdict`] — позже и через наблюдателя.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatisticsIntake {
    /// Замер поставлен исполнителю.
    Submitted,
    /// Статистика чужого потока отброшена.
    StreamStale,
    /// Кадр не измеряется: причина та же, что у счётчика пропуска.
    Skipped(SkippedMeasurement),
    /// Область замера построить не удалось.
    AreaUnavailable,
}

/// Почему исполнитель замера не дал результата (для события `ae_measurement_failed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasurementFailure {
    /// Конфиг замера неверен.
    InvalidConfig,
    /// Сетка весов не совпала с сеткой статистики.
    GridMismatch,
    /// В области почти нет плиток с ячейками.
    NoUsableTiles,
    /// Требуемое произведение вышло за допустимые числа.
    ProductOutOfRange,
}

impl MeasurementFailure {
    /// Причина по ошибке исполнителя.
    pub(super) fn of_error(error: &ExposureMeasurementError) -> Self {
        match error {
            ExposureMeasurementError::Config(_) => Self::InvalidConfig,
            ExposureMeasurementError::GridMismatch { .. } => Self::GridMismatch,
            ExposureMeasurementError::NoUsableTiles { .. } => Self::NoUsableTiles,
            ExposureMeasurementError::ProductOutOfRange => Self::ProductOutOfRange,
        }
    }
}

/// Какой кадр измерен: ключ связи с остальными записями журнала (не арифметика номеров, E2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeteredFrame {
    /// Номер кадра камеры.
    pub sequence: u64,
    /// Время сенсора кадра, нс.
    pub sensor_timestamp_nanos: i64,
}

/// Один исход замера, как его видит runner в месте рождения.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeteringNote {
    /// Измеренный кадр (не тот, на котором получен ответ: замеры запаздывают).
    pub frame: MeteredFrame,
    /// Область замера (у замера — та, по которой он посчитан; у пропущенного кадра — действующая).
    pub area: MeteredArea,
    /// Исход.
    pub verdict: MeteringVerdict,
    /// Числа замера; `None` — замера нет (кадр пропущен, исполнитель не ответил).
    pub measurement: Option<ExposureMeasurement>,
    /// Причина отказа исполнителя (есть только у `Failed`).
    pub failure: Option<MeasurementFailure>,
}

impl MeteringNote {
    /// Исход без чисел замера (кадр пропущен или статистика отброшена).
    pub(super) fn without_measurement(frame: MeteredFrame, area: MeteredArea, verdict: MeteringVerdict) -> Self {
        Self {
            frame,
            area,
            verdict,
            measurement: None,
            failure: None,
        }
    }
}

/// Кому runner сообщает об исходах замеров по мере их рождения.
pub trait MeteringObserver {
    /// Исход замера. Вызывается из ветки, где растёт соответствующий счётчик.
    fn note_metering(&mut self, note: MeteringNote);
}

/// Наблюдателя нет (тесты runner без журнала).
#[cfg(test)]
#[derive(Debug, Default, Clone, Copy)]
pub struct NoMeteringObserver;

#[cfg(test)]
impl MeteringObserver for NoMeteringObserver {
    fn note_metering(&mut self, _note: MeteringNote) {}
}

/// Что runner решил на кадре обработки (после `plan_frame`; расписание статистики добавляет вызывающий).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AeFrameFacts {
    /// Кто ведёт экспозицию.
    pub authority: ExposureAuthority,
    /// Пауза слежения.
    pub tracking: ExposureTrackingPause,
    /// Где мерить по указанию движка (с регионом точки).
    pub metering: PointOfInterest,
    /// Замок AE/AF по указанию.
    pub lock: AeAfLock,
    /// Компенсация экспозиции, EV.
    pub bias_ev: f32,
    /// Сглаженная цель, `log2` с·ISO; `None` — оценки сцены ещё нет.
    pub target_log2_seconds_iso: Option<f64>,
    /// Сходимость последнего предложения этого потока.
    pub convergence: Option<ProposalConvergence>,
    /// Надёжность замера последнего предложения.
    pub quality: Option<MeasurementQuality>,
    /// Остаточная подтяжка кадра, EV; `None` — кадр без спаренной экспозиции.
    pub display_gain_ev: Option<f32>,
    /// Поколение применённого указания движка.
    pub directive_generation: Option<u64>,
    /// Предложение, опубликованное движку именно на этом кадре.
    pub proposal_published: Option<ExposureProposal>,
    /// Размер буфера потока кадра (чтобы перевести регион точки в долю кадра); `None` — потока нет.
    pub buffer_size: Option<PixelSize>,
}

impl ExposureRunner {
    /// Факты последнего `plan_frame` для журнала. Читает только состояние, ничего не меняет.
    pub fn frame_facts(&self) -> AeFrameFacts {
        AeFrameFacts {
            authority: self.directive.authority,
            tracking: self.directive.pause,
            metering: self.directive.metering,
            lock: self.directive.lock,
            bias_ev: self.directive.bias.ev(),
            target_log2_seconds_iso: self.controller.target_log2(),
            convergence: self.last_proposal.map(|proposal| proposal.convergence),
            quality: self.last_proposal.map(|proposal| proposal.quality),
            display_gain_ev: self.last_frame_product.map(|_| self.last_gain.ev()),
            directive_generation: self.applied_generation.map(|generation| generation.0),
            proposal_published: self.published_on_frame,
            buffer_size: self.bound.as_ref().map(|bound| bound.passport.buffer_size),
        }
    }
}
