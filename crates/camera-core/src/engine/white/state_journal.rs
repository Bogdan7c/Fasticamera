//! `white_state`: удерживаемое белое движка и слежение за источником (слой `white`, «чёрный ящик»).
//!
//! # Что и когда пишется
//! * на каждое уведомление владельца: белая сменилась (`changed`), белую сдвинуло слежение (`followed`), слежение
//!   включили, выключили или сменили скорость (`follow_changed`);
//! * смена одного только происхождения при том же значении (рука назвала то же, что дал телефон): `origin_changed`;
//! * смена режима слежения без уведомления (пауза экрана, блокировка AE/AF): `follow_changed`;
//! * повтор текущего состояния на первом событии нового файла журнала и после включения слоя (FR36).
//!
//! Поколение указания (`generation`) — номер последней публикации указания рендеру. Рендер пишет поколение, которое
//! применил на кадре, поэтому связь «запись движка → кадр» — «наибольшее поколение движка не больше поколения кадра».
//! Смена происхождения без смены указания новой публикации не даёт: тогда поколение прежнее.
//!
//! Журнал только наблюдает (E10): владелец белого ничего не возвращает от него решениям. Память повтора живёт здесь,
//! а не в `WhiteOwner`: владельцу про журнал знать не нужно.

use camera_contract::control::WhiteBalanceSetting;
use camera_contract::three_a::DirectiveGeneration;
use camera_contract::white::{HeldWhite, WhiteOrigin, WhiteTransition};
use frame_journal::record::{
    HeldWhiteRecord, ThreeARecordError, WhiteFollowMode, WhiteOriginRecord, WhiteRecord, WhiteResumeRuleRecord,
    WhiteSourceName, WhiteStateCause, WhiteStateRecord,
};
use frame_journal::{JournalLayer, JournalSink};

use crate::engine::journal::repeat::{RepeatLedger, RepeatReason};
use crate::white::{WhiteFollowState, WhiteResumeRule};

/// Состояние белого, как его видит журнал. Копируемое значение без кучи.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct WhiteStateView {
    pub(super) held: HeldWhite,
    pub(super) follow: WhiteFollowState,
    /// Действующая скорость слежения, мс.
    pub(super) follow_speed_ms: u64,
    pub(super) resume_rule: WhiteResumeRule,
    /// Заявка источнику по команде или открытию (вопросы слежения сюда не входят: они идут по десять раз в секунду).
    pub(super) request: Option<u64>,
    /// Как переехать к `held` (переход последнего изменения).
    pub(super) transition: WhiteTransition,
}

/// Повод записи, который назвал владелец, — причина записи (если она не заменена `origin_changed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WhiteStateHint {
    Changed,
    Followed,
    FollowChanged,
}

/// Память о записанном состоянии белого и приёмник журнала.
#[derive(Debug)]
pub(super) struct WhiteStateJournal {
    sink: JournalSink,
    ledger: RepeatLedger,
    /// Что записано последним (без перехода); `None` — слой выключен или записи ещё не было.
    last_written: Option<WhiteStateView>,
}

impl Default for WhiteStateJournal {
    fn default() -> Self {
        Self {
            sink: JournalSink::disabled(),
            ledger: RepeatLedger::new(JournalLayer::White),
            last_written: None,
        }
    }
}

impl WhiteStateJournal {
    /// Подключить приёмник журнала (по умолчанию он выключен).
    pub(super) fn attach(&mut self, sink: JournalSink) {
        self.sink = sink;
    }

    /// Включён ли слой `white`: пока нет, владелец вид состояния даже не собирает (E13).
    pub(super) fn is_active(&self) -> bool {
        self.sink.is_layer_active(JournalLayer::White)
    }

    /// Слой выключен: память стёрта, чтобы включение посреди работы записало состояние заново.
    pub(super) fn forget(&mut self) {
        self.last_written = None;
        let _ = self.ledger.check(&self.sink);
    }

    /// Владелец сообщает текущее состояние. `hint` — повод от уведомления владельца (`None` — уведомления не было:
    /// изменилось ли состояние, выясняется сравнением). `generation` — последняя опубликованная директива.
    pub(super) fn observe(
        &mut self,
        hint: Option<WhiteStateHint>,
        generation: Option<DirectiveGeneration>,
        view: WhiteStateView,
    ) {
        let Some(check) = self.ledger.check(&self.sink) else {
            self.last_written = None;
            return;
        };
        let cause = match (hint, self.last_written) {
            // Назван повод владельцем. Тот же вид и другое происхождение — отдельная причина.
            (Some(WhiteStateHint::Changed), Some(written)) if only_origin_differs(&written, &view) => {
                WhiteStateCause::OriginChanged
            }
            (Some(WhiteStateHint::Changed), _) => WhiteStateCause::Changed,
            (Some(WhiteStateHint::Followed), _) => WhiteStateCause::Followed,
            (Some(WhiteStateHint::FollowChanged), _) => WhiteStateCause::FollowChanged,
            // Без повода владельца состояние ушло от записанного само: режим слежения (пауза экрана, блокировка AE/AF)
            // или заявка источнику. Смену слежения называем своей причиной, остальное — просто сменой.
            (None, Some(written)) if differs_for_journal(&written, &view) => {
                if written.follow != view.follow || written.follow_speed_ms != view.follow_speed_ms {
                    WhiteStateCause::FollowChanged
                } else {
                    WhiteStateCause::Changed
                }
            }
            (None, _) => match check.owed {
                Some(RepeatReason::LayerEnabled) => WhiteStateCause::LayerEnabled,
                Some(RepeatReason::JournalFileStart) => WhiteStateCause::JournalFileStart,
                None => return,
            },
        };
        self.sink
            .emit_white(|| build_record(cause, generation, &view).map(WhiteRecord::WhiteState));
        self.last_written = Some(view);
        self.ledger.note_written(check);
    }
}

/// Отличие только в происхождении: значение белой то же, остальное тоже.
fn only_origin_differs(written: &WhiteStateView, current: &WhiteStateView) -> bool {
    written.held.setting == current.held.setting
        && written.held.origin != current.held.origin
        && written.follow == current.follow
        && written.follow_speed_ms == current.follow_speed_ms
        && written.resume_rule == current.resume_rule
}

/// Отличается ли состояние от записанного так, что это стоит записи (переход последнего изменения не считается).
fn differs_for_journal(written: &WhiteStateView, current: &WhiteStateView) -> bool {
    written.held != current.held
        || written.follow != current.follow
        || written.follow_speed_ms != current.follow_speed_ms
        || written.resume_rule != current.resume_rule
        || written.request != current.request
}

/// Запись `white_state` из вида состояния. Ошибка — имя источника длиннее встроенного текста.
fn build_record(
    cause: WhiteStateCause,
    generation: Option<DirectiveGeneration>,
    view: &WhiteStateView,
) -> Result<WhiteStateRecord, ThreeARecordError> {
    let WhiteBalanceSetting { temperature, tint } = view.held.setting;
    Ok(WhiteStateRecord {
        generation: generation.map(|generation| generation.0),
        cause,
        held: HeldWhiteRecord {
            kelvin: temperature.kelvin(),
            duv: tint.duv(),
            origin: match view.held.origin {
                WhiteOrigin::Source(source) => WhiteOriginRecord::Source {
                    source: WhiteSourceName::new(source.name())?,
                },
                WhiteOrigin::Manual => WhiteOriginRecord::Manual,
                WhiteOrigin::Fallback => WhiteOriginRecord::Fallback,
            },
        },
        follow: match view.follow {
            WhiteFollowState::Off => WhiteFollowMode::Off,
            WhiteFollowState::Following { source } => WhiteFollowMode::Following {
                source: WhiteSourceName::new(source.name())?,
            },
            WhiteFollowState::HeldByLock { source } => WhiteFollowMode::HeldByLock {
                source: WhiteSourceName::new(source.name())?,
            },
            WhiteFollowState::Paused { source } => WhiteFollowMode::Paused {
                source: WhiteSourceName::new(source.name())?,
            },
        },
        follow_speed_ms: Some(u32::try_from(view.follow_speed_ms).unwrap_or(u32::MAX)),
        transition: Some(crate::engine::journal::translate::transition(view.transition)),
        request: view.request,
        resume_rule: match view.resume_rule {
            WhiteResumeRule::TakeFromSource => WhiteResumeRuleRecord::TakeFromSource,
            WhiteResumeRule::KeepLast => WhiteResumeRuleRecord::KeepLast,
        },
    })
}
