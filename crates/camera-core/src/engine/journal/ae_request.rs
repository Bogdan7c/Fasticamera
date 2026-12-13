//! `ae_request`: запись о повторяющемся запросе экспозиции, РЕАЛЬНО принятом бэкендом (слой `exposure`, E24, FR40).
//!
//! # Что и когда пишется
//! * на каждый запрос, который бэкенд принял (ветка `Ok` отправки): номер, якорь («последний результат, который видел
//!   движок»), выдержка, ISO, длительность кадра потока, метка, происхождение значений и разбивка плана. Отказ
//!   бэкенда записи не даёт: «намерение, которое не ушло» в журнал не попадает;
//! * запрос в силе повторяется на первом результате кадра после нового файла журнала и после включения слоя
//!   (FR36): иначе кадры файла ссылались бы на номер запроса, которого в файле нет (E41).
//!
//! # Что журнал помнит
//! Снимок запроса ([`StandingAeRequest`]) — копируемые значения, взятые в момент отправки: сам запрос, его номер,
//! якорь, поколение сессии и факты плана ([`PlanFacts`]). Снимок хранится ВСЕГДА, даже когда слой выключен: слой
//! могут включить посреди работы, и повторять тогда надо именно тот запрос, что стоит в камере, а не пересчитанный
//! план (пересчёт меняет состояние исполнителей). Цена — копия нескольких десятков байт на отправленный запрос;
//! запись при этом не собирается и не отдаётся (E13).
//!
//! # Чего запись не знает
//! * Длительность кадра пишется номинальная — та, что у потока. Бэкенд камеры добавляет `max(поток, выдержка)`:
//!   движок этого не видит, и в журнал идёт то, что известно движку.
//! * Причину переотправки (поток, компенсация, мерцание) движок не знает: он сравнивает запрос целиком. Её видно по
//!   соседним полям и разнице с прежним `ae_request`.

use camera_contract::auto_exposure::{ExposureProduct, ProductReach};
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::request_ticket::RequestTicket;
use frame_journal::JournalLayer;
use frame_journal::record::{
    AE_ADJUSTMENT_CAPACITY, AeAdjustment, AeReach, AeRequestCause, AeRequestExposure, AeRequestLine, AeRequestRecord,
    AeRequestSource, AeSplit, AeStampRecord, ExposureRecord, InlineList, LowLightShutter, MotionCapState, ResultAnchor,
    SplitAnchorKind, ThreeARecordError,
};

use super::repeat::{RepeatLedger, RepeatReason};
use super::{EngineJournal, translate};
use crate::backend_standby::StandbySlotId;
use crate::engine::RepeatingRequest;
use crate::engine::three_a::PlannedRequest;
use crate::exposure_provenance::{DecisionSource, DivisionAnchor, ExposureProvenance, LowLightMode, MotionCapOutcome};
use crate::request_controls::ExposurePlan;
use crate::standby_config::StandbyConfig;
use crate::three_a_status::ControlAdjustment;

/// Сколько поправок снимок плана вмещает: ёмкость записи плюс одна. Лишняя нужна, чтобы переполнение не
/// обрезалось молча, а стало ошибкой сборки записи (`CapacityExceeded`, видна в потерях полосы).
const ADJUSTMENT_SNAPSHOT_CAPACITY: usize = AE_ADJUSTMENT_CAPACITY + 1;

/// Факты плана, который лёг в запрос: то, чего нет в самом запросе. Копируемое значение без кучи.
#[derive(Debug, Clone, Copy)]
pub(in crate::engine) struct PlanFacts {
    provenance: ExposureProvenance,
    reach: ProductReach,
    adjustments: [Option<ControlAdjustment>; ADJUSTMENT_SNAPSHOT_CAPACITY],
}

impl PlanFacts {
    /// Плана исполнителей нет: запрос тёплой или вторичной камеры строится не ими. Происхождение не названо,
    /// пределов и поправок нет.
    pub(in crate::engine) const UNATTRIBUTED: Self = Self {
        provenance: ExposureProvenance::UNATTRIBUTED,
        reach: ProductReach::Unbounded,
        adjustments: [None; ADJUSTMENT_SNAPSHOT_CAPACITY],
    };

    /// Снимок фактов плана. Поправок больше ёмкости снимка отбрасываются уже после `ёмкость записи + 1`:
    /// этого хватает, чтобы сборка записи честно сообщила о переполнении.
    pub(in crate::engine) fn of(planned: &PlannedRequest) -> Self {
        let mut adjustments = [None; ADJUSTMENT_SNAPSHOT_CAPACITY];
        for (slot, adjustment) in adjustments.iter_mut().zip(&planned.adjustments) {
            *slot = Some(*adjustment);
        }
        Self {
            provenance: planned.provenance,
            reach: planned.exposure_reach,
            adjustments,
        }
    }
}

/// Что известно движку в момент отправки запроса помимо самого плана.
#[derive(Debug, Clone, Copy)]
pub(in crate::engine) struct SubmissionContext {
    /// Последний результат кадра, который видел движок (`None` — потока ещё нет или результатов не было).
    pub(in crate::engine) last_result: Option<LastResultAnchor>,
    /// Поколение сессии, в которой действует запрос.
    pub(in crate::engine) stream_generation: u64,
    /// Номинальная длительность кадра потока, нс.
    pub(in crate::engine) frame_duration_ns: i64,
}

/// Номер кадра и метка сенсора последнего результата (без словаря журнала: тот собирается в записи).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::engine) struct LastResultAnchor {
    pub(in crate::engine) frame_number: i64,
    pub(in crate::engine) sensor_ns: i64,
}

/// Принятый бэкендом повторяющийся запрос и всё, что нужно для его записи.
#[derive(Debug, Clone, Copy)]
pub(in crate::engine) struct RequestSubmission {
    pub(in crate::engine) ticket: RequestTicket,
    pub(in crate::engine) request: RepeatingRequest,
    pub(in crate::engine) plan: PlanFacts,
    pub(in crate::engine) context: SubmissionContext,
}

/// Линия запросов: у каждой свой запрос в силе, свой номер и своя память повтора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::engine) enum RequestLine {
    /// Основная сессия (её кадры идут в журнал).
    Primary,
    /// Тёплая камера в ячейке: после повышения её кадры идут на экран с номером ЕЁ запроса.
    Standby(StandbySlotId),
    /// Вторичная фронтальная камера `Dual-Cam`.
    Secondary,
}

/// Сколько линий ведёт журнал: основная, ячейки тёплых и вторичная.
const LINE_COUNT: usize = StandbyConfig::MAX_CAMERAS + 2;

impl RequestLine {
    fn index(self) -> usize {
        match self {
            Self::Primary => 0,
            // Ячейка за пределом лимита конфига невозможна; насыщение вместо паники отправит её в последнюю линию.
            Self::Standby(slot) => (1 + slot.index()).min(LINE_COUNT - 2),
            Self::Secondary => LINE_COUNT - 1,
        }
    }
}

/// Номера запросов, которые движок считает действующими сейчас, по линиям. Запись о запросе повторяется, только
/// если его номер всё ещё в силе.
#[derive(Debug, Clone, Copy)]
pub(in crate::engine) struct StandingTickets([Option<RequestTicket>; LINE_COUNT]);

impl StandingTickets {
    pub(in crate::engine) const NONE: Self = Self([None; LINE_COUNT]);

    /// Номер запроса линии `line` в силе (`None` — запроса нет).
    pub(in crate::engine) fn with(mut self, line: RequestLine, ticket: Option<RequestTicket>) -> Self {
        self.0[line.index()] = ticket;
        self
    }
}

/// Память одной линии: снимок последнего принятого запроса и запись о том, для какого файла он записан.
#[derive(Debug)]
struct LineMemory {
    /// Линия, которой принадлежит запрос в снимке (нужна записи повтора).
    line: RequestLine,
    standing: Option<RequestSubmission>,
    ledger: RepeatLedger,
}

/// Память журнала о запросах в силе по всем линиям (FR36).
#[derive(Debug)]
pub(super) struct AeRequestJournal {
    lines: [LineMemory; LINE_COUNT],
}

impl Default for AeRequestJournal {
    fn default() -> Self {
        Self {
            lines: std::array::from_fn(|_| LineMemory {
                line: RequestLine::Primary,
                standing: None,
                ledger: RepeatLedger::new(JournalLayer::Exposure),
            }),
        }
    }
}

impl EngineJournal {
    /// Включён ли слой `exposure`: пока нет, повторять нечего и даже собирать номера не нужно (E13).
    pub(in crate::engine) fn is_exposure_layer_active(&self) -> bool {
        self.sink.is_layer_active(JournalLayer::Exposure)
    }

    /// Бэкенд принял повторяющийся запрос линии `line`: запомнить снимок и записать `ae_request` (причина
    /// `submitted`). Запись любой причины гасит долг повтора этой линии для текущего файла: на один запрос одна
    /// запись. Линии друг друга не гасят: запись основной не освобождает от повтора тёплую.
    ///
    /// Зачем журналу запросы тёплой и вторичной: номер запроса общий на все линии, а после повышения тёплой её
    /// кадры идут на экран с номером ЕЁ запроса, пока основная не поставит свой. Без записи о нём такие кадры
    /// ссылались бы на номер, которого в журнале нет.
    pub(in crate::engine) fn ae_request_accepted(&mut self, line: RequestLine, submission: RequestSubmission) {
        let memory = &mut self.ae_request.lines[line.index()];
        memory.line = line;
        memory.standing = Some(submission);
        if let Some(check) = memory.ledger.check(&self.sink) {
            self.sink.emit_exposure(|| {
                build_record(line, &submission, AeRequestCause::Submitted).map(ExposureRecord::AeRequest)
            });
            memory.ledger.note_written(check);
        }
    }

    /// Повтор запросов в силе (FR36): вызывается на каждом результате кадра основной сессии. Каждая линия повторяет
    /// СВОЙ запрос своей записью; снимок с номером, которого движок уже не держит (запрос снят или заменён), не
    /// повторяется.
    pub(in crate::engine) fn repeat_ae_requests_if_owed(&mut self, standing: StandingTickets) {
        for (index, memory) in self.ae_request.lines.iter_mut().enumerate() {
            let Some(check) = memory.ledger.check(&self.sink) else {
                continue;
            };
            let Some(reason) = check.owed else {
                continue;
            };
            let Some(snapshot) = memory
                .standing
                .filter(|snapshot| standing.0[index] == Some(snapshot.ticket))
            else {
                continue;
            };
            let cause = match reason {
                RepeatReason::LayerEnabled => AeRequestCause::LayerEnabled,
                RepeatReason::JournalFileStart => AeRequestCause::JournalFileStart,
            };
            self.sink
                .emit_exposure(|| build_record(memory.line, &snapshot, cause).map(ExposureRecord::AeRequest));
            memory.ledger.note_written(check);
        }
    }
}

/// Запись `ae_request` из снимка запроса. Ошибка — только переполнение списка поправок.
fn build_record(
    line: RequestLine,
    submission: &RequestSubmission,
    cause: AeRequestCause,
) -> Result<AeRequestRecord, ThreeARecordError> {
    let request = &submission.request;
    let plan = &submission.plan;
    Ok(AeRequestRecord {
        ticket: submission.ticket.get(),
        cause,
        line: match line {
            RequestLine::Primary => AeRequestLine::Primary,
            RequestLine::Standby(_) => AeRequestLine::Standby,
            RequestLine::Secondary => AeRequestLine::Secondary,
        },
        last_result: submission.context.last_result.map(|anchor| ResultAnchor {
            frame_number: anchor.frame_number,
            sensor_ns: anchor.sensor_ns,
        }),
        exposure: exposure_of(&request.controls.exposure, &plan.provenance),
        frame_duration_ns: Some(submission.context.frame_duration_ns),
        stamp: match request.controls.exposure_stamp {
            ExposureStamp::FromTarget { compensation } => AeStampRecord::FromTarget {
                compensation_ev: compensation.ev(),
            },
            ExposureStamp::Explicit => AeStampRecord::Explicit,
        },
        split: split_of(plan)?,
        flicker: translate::flicker_mode(request.flicker),
        intent: translate::stream_intent(request.intent),
        stream_generation: Some(submission.context.stream_generation),
    })
}

/// Что ушло в запрос: значения сенсора с источником или вендорский AE (значений нет).
fn exposure_of(plan: &ExposurePlan, provenance: &ExposureProvenance) -> AeRequestExposure {
    match plan {
        ExposurePlan::Sensor { exposure_time, iso } => AeRequestExposure::Sensor {
            // Выдержка кадра укладывается в i64 нс на столетия вперёд; насыщение — страховка от переполнения.
            exposure_ns: i64::try_from(exposure_time.duration().as_nanos()).unwrap_or(i64::MAX),
            iso: iso.value(),
            source: match provenance.source {
                DecisionSource::Manual => AeRequestSource::Manual,
                // «Не названо» исполнителем (подставной, деградация) — автомат без подробностей.
                DecisionSource::Unattributed => AeRequestSource::Auto {
                    measured_sensor_ns: None,
                    target_log2_s_iso: None,
                },
                DecisionSource::Automatic { measured_frame, target } => AeRequestSource::Auto {
                    measured_sensor_ns: measured_frame.map(SensorTimestamp::as_nanos),
                    target_log2_s_iso: target.map(log2_of_product),
                },
            },
        },
        ExposurePlan::VendorAuto {
            compensation_steps,
            lock,
            ..
        } => AeRequestExposure::VendorAuto {
            compensation_steps: *compensation_steps,
            lock: translate::lock_state(*lock),
        },
    }
}

/// Разбивка плана: закрепления, достижимые пределы, гистерезис, потолок движения и поправки значений.
fn split_of(plan: &PlanFacts) -> Result<AeSplit, ThreeARecordError> {
    let mut adjustments = InlineList::<AeAdjustment, AE_ADJUSTMENT_CAPACITY>::new();
    for adjustment in plan.adjustments.iter().flatten() {
        adjustments.push(translate::adjustment(adjustment))?;
    }
    Ok(AeSplit {
        anchor: plan.provenance.anchor.map(|anchor| match anchor {
            DivisionAnchor::Free => SplitAnchorKind::Free,
            DivisionAnchor::Iso => SplitAnchorKind::Iso,
            DivisionAnchor::Shutter => SplitAnchorKind::Shutter,
            DivisionAnchor::Both => SplitAnchorKind::Both,
        }),
        reach: match plan.reach {
            ProductReach::Unbounded => AeReach::Unbounded,
            ProductReach::Between { darkest, brightest } => AeReach::Between {
                darkest_log2_s_iso: log2_of_product(darkest),
                brightest_log2_s_iso: log2_of_product(brightest),
            },
        },
        low_light: plan.provenance.low_light.map(|mode| match mode {
            LowLightMode::FastFrameRate => LowLightShutter::FastFrameRate,
            LowLightMode::ExtendedShutter => LowLightShutter::ExtendedShutter,
        }),
        motion_cap: plan.provenance.motion_cap.map(|outcome| match outcome {
            MotionCapOutcome::Inactive => MotionCapState::Inactive,
            MotionCapOutcome::Applied => MotionCapState::Applied,
        }),
        adjustments,
    })
}

/// Шкала журнала для экспозиции: `log2` от произведения «выдержка × ISO» в с·ISO (разность двух чисел — EV).
fn log2_of_product(product: ExposureProduct) -> f64 {
    product.seconds_iso().log2()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use camera_contract::control::{CaptureIntent, ExposureTime, Iso, OpticalStabilizationControl};
    use camera_contract::flash::FlashControl;
    use camera_contract::three_a::FlickerProtectionSetting;
    use frame_journal::record::{AdjustedParameter, AdjustmentCause};

    use super::*;
    use crate::request_controls::{ExposurePlan, FocusPlan, RequestControls};
    use crate::three_a_status::{AdjustmentReason, ControlParameter};

    fn adjustment(parameter: ControlParameter) -> ControlAdjustment {
        ControlAdjustment {
            parameter,
            requested: 1.0,
            applied: 2.0,
            reason: AdjustmentReason::AboveCameraRange,
        }
    }

    fn submission_with(adjustments: usize) -> RequestSubmission {
        let planned = PlannedRequest {
            controls: RequestControls {
                exposure: ExposurePlan::Sensor {
                    exposure_time: ExposureTime::new(Duration::from_millis(8)).expect("выдержка"),
                    iso: Iso::new(100).expect("ISO"),
                },
                focus: FocusPlan::FixedLens,
                flash: FlashControl::Off,
                exposure_stamp: ExposureStamp::Explicit,
                optical_stabilization: OpticalStabilizationControl::VendorDefault,
            },
            trigger: None,
            adjustments: vec![adjustment(ControlParameter::Iso); adjustments],
            exposure_reach: ProductReach::Unbounded,
            provenance: ExposureProvenance::UNATTRIBUTED,
        };
        RequestSubmission {
            ticket: RequestTicket::FIRST,
            request: RepeatingRequest {
                intent: CaptureIntent::Preview,
                controls: planned.controls,
                flicker: FlickerProtectionSetting::Off,
            },
            plan: PlanFacts::of(&planned),
            context: SubmissionContext {
                last_result: None,
                stream_generation: 3,
                frame_duration_ns: 16_666_667,
            },
        }
    }

    #[test]
    fn adjustments_up_to_the_record_capacity_are_written_in_order_with_their_causes() {
        let record = build_record(
            RequestLine::Primary,
            &submission_with(AE_ADJUSTMENT_CAPACITY),
            AeRequestCause::Submitted,
        )
        .expect("шесть поправок помещаются");

        let written: Vec<AeAdjustment> = record.split.adjustments.iter().collect();
        assert_eq!(written.len(), AE_ADJUSTMENT_CAPACITY);
        assert_eq!(written[0].parameter, AdjustedParameter::Iso);
        assert_eq!(written[0].cause, AdjustmentCause::AboveCameraRange);
        assert_eq!((written[0].requested, written[0].applied), (1.0, 2.0));
        assert_eq!(record.stream_generation, Some(3));
        assert_eq!(record.frame_duration_ns, Some(16_666_667));
    }

    #[test]
    fn more_adjustments_than_the_record_holds_is_an_error_and_not_a_silent_cut() {
        for count in [AE_ADJUSTMENT_CAPACITY + 1, AE_ADJUSTMENT_CAPACITY + 5] {
            let error = build_record(RequestLine::Primary, &submission_with(count), AeRequestCause::Submitted)
                .expect_err("переполнение должно быть видно");
            assert!(
                matches!(error, ThreeARecordError::Adjustments(_)),
                "{count} поправок: {error:?}"
            );
        }
    }

    #[test]
    fn the_same_snapshot_gives_the_same_record_except_for_the_cause() {
        let submission = submission_with(2);
        let submitted = build_record(
            RequestLine::Standby(StandbySlotId::new(0)),
            &submission,
            AeRequestCause::Submitted,
        )
        .expect("запись");
        let repeated = build_record(
            RequestLine::Standby(StandbySlotId::new(0)),
            &submission,
            AeRequestCause::JournalFileStart,
        )
        .expect("запись");

        assert_eq!(
            AeRequestRecord {
                cause: AeRequestCause::Submitted,
                ..repeated
            },
            submitted,
            "повтор — тот же запрос, меняется только причина (номер не новый)"
        );
        assert_eq!(
            submitted.line,
            AeRequestLine::Standby,
            "линия записи — линия, которой её отдали"
        );
    }
}
