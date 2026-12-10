//! Взвод превью видео в службе видеозаписи (D1, пакет P2): какой взвод просил экран, когда его исполнить и как
//! он переживает запись, уход в фон и возврат.
//!
//! Модуль владеет решениями «когда», а не «как»: как взводить — у [`crate::video_recording::VideoArming`] через
//! рекордер. Правила:
//! * **Склейка пачки.** `ArmPreview` по правке настройки (`PreviewArmUrgency::AfterSettle`) ждёт затишья
//!   `settle`; каждая новая такая команда сдвигает срок. Срочная команда (вход в `VIDEO`, переворот, `Dual-Cam`)
//!   исполняет всё накопленное сразу. Любая другая команда (старт, стоп, …) сначала исполняет накопленный взвод:
//!   порядок очереди сохраняется. Итог — один перевзвод на пачку, а исход приходит КАЖДОЙ команде (поглощённые
//!   получают тот же исход, что и исполнившая их последняя).
//! * **Запись запирает спецификацию.** Пока идёт запись, взвод и снятие только запоминаются и исполняются сразу
//!   после её конца.
//! * **Фон.** Ушли в фон — после остановки записи взвод снимается (камера возвращается к базе раньше, чем её
//!   отпустит порядок паузы); желание экрана сохраняется. Вернулись — взвод по последней просьбе экрана.

use std::time::{Duration, Instant};

use camera_screen::video::{PreviewArmCause, PreviewArmUrgency};
use camera_screen::{VideoCommandId, VideoCommandKind};

use crate::camera_screen_video::VideoPortContext;

/// Чего экран хочет от превью (последняя исполненная или поставленная в ожидание просьба).
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) enum PreviewWish {
    /// Экран не просил взвод (или попросил снять).
    #[default]
    Disarmed,
    /// Экран просил взвод под этот контекст.
    Armed(VideoPortContext),
}

/// Команда взвода, ждущая исхода: номер и вид (`ArmPreview` или `DisarmPreview`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PreviewCommandRef {
    pub(super) id: VideoCommandId,
    pub(super) kind: VideoCommandKind,
}

/// Накопленные (склеиваемые) команды взвода.
#[derive(Debug, Clone, PartialEq)]
struct PendingArm {
    ids: Vec<PreviewCommandRef>,
    context: VideoPortContext,
    due: Instant,
}

/// Чем закончился исполненный взвод (для повтора).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArmAttempt {
    Succeeded,
    Failed,
}

/// Что сделать службе с превью прямо сейчас.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum PreviewStep {
    /// Ничего.
    Nothing,
    /// Взвести под контекст и ответить исходом командам `ids` (пусто — взвод по жизненному циклу, без команды).
    Arm {
        ids: Vec<PreviewCommandRef>,
        context: VideoPortContext,
    },
    /// Снять взвод и ответить командам `ids` (пусто — снятие по жизненному циклу).
    Disarm { ids: Vec<PreviewCommandRef> },
}

/// Состояние жизненного цикла, нужное для решения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PreviewConditions {
    /// Идёт ли запись (спецификация заперта).
    pub(super) recording_active: bool,
    /// Приложение в фоне или экран снят (сценарий): превью не нужно никому.
    pub(super) in_background: bool,
    /// Взведено ли превью сейчас.
    pub(super) armed: bool,
}

/// Повтор неудавшегося взвода: камера после холодного открытия или рендер без поверхности показа отказывают
/// временно, а экран сам не повторяет (его желаемое не менялось). Пауза удваивается с каждой попыткой.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ArmRetryPolicy {
    /// Пауза перед первым повтором.
    pub(super) first_delay: Duration,
    /// Сколько повторов подряд, прежде чем сдаться (до следующей просьбы экрана или возврата из фона).
    pub(super) max_attempts: u32,
}

/// Запланированный повтор взвода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArmRetry {
    failed_attempts: u32,
    due: Instant,
}

/// Решения «когда взводить» для службы видеозаписи (см. документацию модуля).
#[derive(Debug)]
pub(super) struct PreviewArmingControl {
    settle: Duration,
    retry_policy: ArmRetryPolicy,
    /// Повтор после неудачи (если запланирован).
    retry: Option<ArmRetry>,
    wish: PreviewWish,
    pending: Option<PendingArm>,
    /// Номера команд, отложенных записью или фоном: ответ придёт, когда желание исполнится.
    deferred_ids: Vec<PreviewCommandRef>,
    /// Взвод снят из-за ухода в фон: по возврату его нужно вернуть.
    suspended_by_background: bool,
    /// Шла ли запись на прошлой сверке (для перехода «запись закончилась»).
    last_recording_active: bool,
}

impl PreviewArmingControl {
    pub(super) fn new(settle: Duration, retry_policy: ArmRetryPolicy) -> Self {
        Self {
            settle,
            retry_policy,
            retry: None,
            wish: PreviewWish::Disarmed,
            pending: None,
            deferred_ids: Vec::new(),
            suspended_by_background: false,
            last_recording_active: false,
        }
    }

    pub(super) fn set_timing(&mut self, settle: Duration, retry_policy: ArmRetryPolicy) {
        self.settle = settle;
        self.retry_policy = retry_policy;
    }

    /// Срок ближайшего отложенного взвода или повтора.
    pub(super) fn next_due(&self) -> Option<Instant> {
        let pending = self.pending.as_ref().map(|pending| pending.due);
        let retry = self.retry.map(|retry| retry.due);
        pending.into_iter().chain(retry).min()
    }

    /// Итог исполненного взвода: удача снимает повтор, неудача планирует следующий (пока не кончились попытки).
    pub(super) fn note_arm_result(&mut self, outcome: ArmAttempt, now: Instant) {
        self.retry = match outcome {
            ArmAttempt::Succeeded => None,
            ArmAttempt::Failed => {
                let failed_attempts = self.retry.map_or(0, |retry| retry.failed_attempts) + 1;
                (failed_attempts <= self.retry_policy.max_attempts).then(|| ArmRetry {
                    failed_attempts,
                    due: now + self.retry_policy.first_delay * 2_u32.saturating_pow(failed_attempts - 1),
                })
            }
        };
    }

    /// Экран снят (сценарий принёс свой рекордер): его желание больше не действует. Свежий экран заявит своё.
    pub(super) fn forget_wish(&mut self) {
        self.wish = PreviewWish::Disarmed;
        self.suspended_by_background = false;
        self.retry = None;
    }

    /// Пришла команда `ArmPreview`.
    pub(super) fn on_arm_requested(
        &mut self,
        id: VideoCommandId,
        cause: PreviewArmCause,
        context: &VideoPortContext,
        now: Instant,
        conditions: PreviewConditions,
    ) -> PreviewStep {
        self.wish = PreviewWish::Armed(context.clone());
        // Новая просьба — новая серия попыток.
        self.retry = None;
        let mut ids = self.pending.take().map(|pending| pending.ids).unwrap_or_default();
        ids.push(PreviewCommandRef {
            id,
            kind: VideoCommandKind::ArmPreview,
        });
        if conditions.recording_active || conditions.in_background {
            // Запись заперла спецификацию (или экран в фоне): желание запомнено, исполнится после конца/возврата.
            self.deferred_ids.extend(ids);
            return PreviewStep::Nothing;
        }
        match cause.urgency() {
            PreviewArmUrgency::Immediate => PreviewStep::Arm {
                ids,
                context: context.clone(),
            },
            PreviewArmUrgency::AfterSettle => {
                self.pending = Some(PendingArm {
                    ids,
                    context: context.clone(),
                    due: now + self.settle,
                });
                PreviewStep::Nothing
            }
        }
    }

    /// Пришла команда `DisarmPreview`: накопленный взвод поглощается снятием.
    pub(super) fn on_disarm_requested(&mut self, id: VideoCommandId, conditions: PreviewConditions) -> PreviewStep {
        self.wish = PreviewWish::Disarmed;
        self.retry = None;
        let mut ids = self.pending.take().map(|pending| pending.ids).unwrap_or_default();
        ids.push(PreviewCommandRef {
            id,
            kind: VideoCommandKind::DisarmPreview,
        });
        if conditions.recording_active {
            self.deferred_ids.extend(ids);
            return PreviewStep::Nothing;
        }
        PreviewStep::Disarm { ids }
    }

    /// Перед любой другой командой: накопленный взвод исполняется сейчас (порядок очереди).
    pub(super) fn flush_before_other_command(&mut self) -> PreviewStep {
        match self.pending.take() {
            Some(pending) => PreviewStep::Arm {
                ids: pending.ids,
                context: pending.context,
            },
            None => PreviewStep::Nothing,
        }
    }

    /// Тик службы: срок затишья вышел — взвод.
    pub(super) fn settle_if_due(&mut self, now: Instant) -> PreviewStep {
        match &self.pending {
            Some(pending) if pending.due <= now => self.flush_before_other_command(),
            Some(_) | None => PreviewStep::Nothing,
        }
    }

    /// Сверка с жизненным циклом в конце итерации службы. Действует только на ПЕРЕХОДАХ (ушли в фон, вернулись,
    /// запись закончилась), на ответах, отложенных записью, и на сроке повтора по [`ArmRetryPolicy`]: неудачный
    /// взвод не повторяется каждой итерацией.
    pub(super) fn reconcile_lifecycle(&mut self, conditions: PreviewConditions, now: Instant) -> PreviewStep {
        let recording_just_ended = self.last_recording_active && !conditions.recording_active;
        self.last_recording_active = conditions.recording_active;
        if conditions.recording_active {
            return PreviewStep::Nothing;
        }
        if conditions.in_background {
            // Отложенная склейка в фоне не исполняется: её желание уже в `wish`, ответы — после возврата.
            if let Some(pending) = self.pending.take() {
                self.deferred_ids.extend(pending.ids);
            }
            // Возврат из фона — событие и для невзведённого превью: неудачный взвод (повторы кончились) иначе так и
            // остался бы неисполненным, а каждая запись упиралась бы в «превью не взведено».
            if conditions.armed || matches!(self.wish, PreviewWish::Armed(_)) {
                self.suspended_by_background = true;
            }
            if conditions.armed {
                return PreviewStep::Disarm { ids: Vec::new() };
            }
            return PreviewStep::Nothing;
        }
        if self.pending.is_some() {
            return PreviewStep::Nothing;
        }
        let resumed = std::mem::take(&mut self.suspended_by_background);
        if resumed {
            // Возврат из фона начинает новую серию попыток (так обещает [`ArmRetryPolicy`]).
            self.retry = None;
        }
        let retry_due = self.retry.is_some_and(|retry| retry.due <= now) && !conditions.armed;
        if !(resumed || recording_just_ended || retry_due || !self.deferred_ids.is_empty()) {
            return PreviewStep::Nothing;
        }
        let ids = std::mem::take(&mut self.deferred_ids);
        match &self.wish {
            PreviewWish::Armed(context) => PreviewStep::Arm {
                ids,
                context: context.clone(),
            },
            PreviewWish::Disarmed if conditions.armed || !ids.is_empty() => PreviewStep::Disarm { ids },
            PreviewWish::Disarmed => PreviewStep::Nothing,
        }
    }
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
