//! Отдача записей движка камеры в журнал («чёрный ящик», план flight-recorder).
//!
//! Движок — владелец фактов, которых больше никто не видит: завершённая смена объектива, откат частоты потока,
//! запрос экспозиции, принятый камерой, снятие точки тапа, план и итог фокуса, действия человека над экспозицией,
//! фокусом и белым. События движка читают только сценарии (`drain_events` разрушающий), поэтому в журнал их отдаёт
//! сам движок — в месте, где факт рождается, а не потребитель потом.
//!
//! # Раскладка
//! * этот файл — [`EngineJournal`]: приёмник и намерения отдачи основы (смена объектива, откат, сбои фокуса, точка);
//! * `ae_request` — запись запроса экспозиции, принятого камерой, и её повтор (FR36);
//! * `focus_state` — запись плана и прогресса фокуса и её повтор (FR36);
//! * `hooks` — точки входа `CameraEngine` (запрос принят, результат кадра, вид фокуса);
//! * `actions` — действия человека и отказы команд (основа) и разметка каждой команды: вход человека или нет;
//! * `input_actions` — запись входа человека с кадром, который движок обработал последним (E135), и намерение
//!   объектива «как получено»;
//! * `input_repeat` — повтор намерений человека в начале каждого файла журнала при любых слоях (E136);
//! * `repeat` — память повтора (общая для слоёв, в том числе для белого);
//! * `translate` — перевод доменных типов в словарь журнала.
//!
//! # Инварианты
//! * журнал только наблюдает (E10): у движка нет ни одной ветки, зависящей от того, включён ли журнал или слой;
//! * отдача не ждёт (`JournalSink::emit_*` — атомарная проверка + `try_send`), движок крутится на потоке камеры,
//!   и журнал его не тормозит;
//! * по умолчанию приёмник выключен (`JournalSink::disabled()`): без `CameraEngine::with_journal` записей нет;
//! * запись слоя собирается лениво: слой выключен — замыкание сборки не вызывается (E13).

mod actions;
mod ae_request;
mod focus_state;
mod hooks;
mod input_actions;
mod input_repeat;
pub(in crate::engine) mod repeat;
pub(in crate::engine) mod translate;

use camera_contract::ids::LensRole;
use camera_contract::three_a::PointRequestId;
use frame_journal::JournalSink;
use frame_journal::record::{
    ActionRecord, AePointReleasedRecord, BaseRecord, EventRecord, ExposureRecord, PointReleaseReason,
    PointReleaseResult, StaticLabel,
};

use crate::backend::ConfigureFailure;
use crate::engine::three_a::point_release::{PointReleaseOutcome, PointReleaseTrigger};
use crate::engine::video_torch::AutoLatchDecision;
use crate::point_hold::PointReleaseCause;
use crate::three_a_status::FocusOutcome;
use ae_request::AeRequestJournal;
pub(in crate::engine) use ae_request::{
    LastResultAnchor, PlanFacts, RequestLine, RequestSubmission, StandingTickets, SubmissionContext,
};
use focus_state::FocusStateJournal;
pub(in crate::engine) use focus_state::FocusView;
pub(in crate::engine) use hooks::nominal_frame_duration_ns;
use input_repeat::InputRepeatLedger;

/// Приёмник журнала внутри движка, память записанного и намерения отдачи.
#[derive(Debug)]
pub(super) struct EngineJournal {
    sink: JournalSink,
    /// Запрос экспозиции в силе и его повтор (FR36).
    ae_request: AeRequestJournal,
    /// Последнее записанное состояние фокуса и его повтор (FR36).
    focus: FocusStateJournal,
    /// Для какого файла журнала повторены входы человека (E136); не зависит от слоёв.
    input_repeat: InputRepeatLedger,
}

impl Default for EngineJournal {
    fn default() -> Self {
        Self::new(JournalSink::disabled())
    }
}

impl EngineJournal {
    pub(super) fn new(sink: JournalSink) -> Self {
        // Входы человека повторяются на СМЕНЕ файла: в файле, действующем при подключении, человек ещё ничего не говорил.
        let input_repeat = InputRepeatLedger::starting_at(sink.file_epoch());
        Self {
            sink,
            ae_request: AeRequestJournal::default(),
            focus: FocusStateJournal::default(),
            input_repeat,
        }
    }

    /// Общий тумблер журнала включён: основа пишется.
    pub(super) fn is_base_active(&self) -> bool {
        self.sink.is_base_active()
    }

    /// Запись основы: действие человека.
    fn emit_action(&self, action: ActionRecord) {
        self.sink.emit_base(|| BaseRecord::Action(action));
    }

    /// Запись основы: сбой или отказ.
    fn emit_event(&self, event: EventRecord) {
        self.sink.emit_base(|| BaseRecord::Event(event));
    }

    /// Смена объектива завершена: первый кадр камеры `to` пришёл.
    ///
    /// Возврат на тот же объектив (`from == to`, откат отменённой или провалившейся смены) сменой не
    /// считается — так же, как в счётчике `switches_completed`, — и записи не даёт.
    pub(super) fn lens_switched(&self, from: LensRole, to: LensRole) {
        if from == to {
            return;
        }
        self.emit_action(ActionRecord::LensSwitched {
            camera: StaticLabel::new(to.name()),
        });
    }

    /// Частота потока откатилась на запасную из-за отказа `failure`.
    pub(super) fn stream_degraded(&self, failure: &ConfigureFailure) {
        self.emit_event(EventRecord::StreamDegraded {
            reason: Some(StaticLabel::new(failure.journal_label())),
        });
    }

    /// Итог фокусировки по тапу `request` — сбой (срок вышел или триггер не дошёл): событие основы `focus_failed`.
    /// Зовётся там же, где растут счётчики `focus_timeouts` и `focus_trigger_failures` (E21). Удачный исход и «камера
    /// не нашла фокус» событием не становятся: их видно в `focus_state` слоя `focus`.
    pub(super) fn focus_settled(&self, request: PointRequestId, outcome: FocusOutcome) {
        if let Some(failure) = translate::focus_failure(outcome) {
            self.emit_event(EventRecord::FocusFailed {
                request: request.0,
                outcome: failure,
            });
        }
    }

    /// Режим `Auto` фонарика видео принял решение (на старте записи или при выборе `Auto` посреди неё): `lit` —
    /// фонарик защёлкнут включённым на весь ролик. Это решение системы, но свет сцены оно меняет так же, как выбор
    /// человека, поэтому пишется действием основы.
    pub(super) fn torch_auto_latched(&self, decision: AutoLatchDecision) {
        self.emit_action(ActionRecord::TorchAutoLatched {
            lit: decision == AutoLatchDecision::Lit,
        });
    }

    /// Точка тапа: итог попытки снять её без команды человека (слой `exposure`). Пишется на каждую попытку, которую
    /// считают счётчики `points_released` и `point_obsolete_ignored` (E21).
    ///
    /// `request` — номер точки, о которой речь: у снятой точки — её номер, у наблюдения рендера — номер тапа, на
    /// который оно ссылалось; у возврата из фона номера нет.
    pub(super) fn point_release_attempted(&self, trigger: PointReleaseTrigger, outcome: PointReleaseOutcome) {
        self.sink.emit_exposure(|| {
            let (request, cause) = match (trigger, outcome) {
                (_, PointReleaseOutcome::Released { request, cause }) => (Some(request), cause),
                (PointReleaseTrigger::Observation(observation), _) => {
                    (Some(observation.request), PointReleaseCause::from(observation.cause))
                }
                (PointReleaseTrigger::ReturnedToApp, _) => (None, PointReleaseCause::ReturnedToApp),
            };
            Ok(ExposureRecord::AePointReleased(AePointReleasedRecord {
                request: request.map(|request| request.0),
                cause: match cause {
                    PointReleaseCause::SceneChanged => PointReleaseReason::SceneChanged,
                    PointReleaseCause::RegionOutsideFrame => PointReleaseReason::RegionOutsideFrame,
                    PointReleaseCause::ReturnedToApp => PointReleaseReason::ReturnedToApp,
                },
                outcome: match outcome {
                    PointReleaseOutcome::Released { .. } => PointReleaseResult::Released,
                    PointReleaseOutcome::OtherRequest => PointReleaseResult::OtherRequest,
                    PointReleaseOutcome::HeldByLock => PointReleaseResult::HeldByLock,
                    PointReleaseOutcome::HoldPolicy => PointReleaseResult::HoldPolicy,
                    PointReleaseOutcome::NoPoint => PointReleaseResult::NoPoint,
                    PointReleaseOutcome::ForeignCamera => PointReleaseResult::ForeignCamera,
                },
            }))
        });
    }

    /// Точка тапа снята из-за смены камеры (конфиг `reset_point_on_camera_switch`).
    pub(super) fn point_released_by_camera_switch(&self, request: PointRequestId) {
        self.sink.emit_exposure(|| {
            Ok(ExposureRecord::AePointReleased(AePointReleasedRecord {
                request: Some(request.0),
                cause: PointReleaseReason::CameraSwitch,
                outcome: PointReleaseResult::Released,
            }))
        });
    }
}
