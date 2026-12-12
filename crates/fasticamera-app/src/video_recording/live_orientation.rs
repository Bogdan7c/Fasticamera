//! Живая ориентация телефона во взведённом превью видео (D1, пакет G3-D): пересылка «верха» рендеру без перевзвода.
//!
//! Поворот телефона больше не пересобирает путь: экран не просит нового взвода, а приложение один раз на каждое
//! изменение ориентации шлёт рендеру [`VideoProbeCommand::SetLiveOrientation`] (стабилизатор плавно переезжает за
//! 400 мс). Этот модуль владеет двумя вещами:
//! * [`LiveOrientationTracker`] — «что сейчас у рендера» и защита от шторма повторов;
//! * `impl ProductVideoRecorder` — единственное место, где команда уходит рендеру, и обёртки взвода/снятия, которые
//!   держат трекер в согласии с настоящим состоянием рендера.
//!
//! # Инварианты
//! * Команда уходит только во взведённый путь с живой стабилизацией: без неё рендер ГАРАНТИРОВАННО отказал бы
//!   («ориентация цепочку не определяет»), поэтому отказ не провоцируется ([`LiveOrientationOutcome::NoStabilization`]).
//! * Одно изменение ориентации — одна команда. Повтор той же ориентации, а также повтор той же НЕДОСТАВЛЕННОЙ
//!   ориентации команд не рождает: новая попытка — только при смене ориентации или новом взводе.
//! * База трекера сбрасывается ТОЛЬКО когда рендер реально получил взвод (`Armed` / `Rearmed`) или снятие.
//!   `ArmOutcome::Unchanged` рендеру ничего не отправляет, поэтому базу не трогает: взвод по желанию, оставшемуся после
//!   записи, не должен вызвать повторную пересылку уже доставленной ориентации. Сюда же относится взвод, отличающийся
//!   от прежнего только ориентацией: `VideoArming` считает его `Unchanged`, и «верх» рендера по-прежнему тот, что
//!   доставлялся ему живой командой.
//! * Подключение кодера замораживает «верх» рендера ориентацией файла: база становится ею
//!   ([`ProductVideoRecorder::note_orientation_frozen_by_encoder`]); после стопа рендер сам применит последнее принятое
//!   значение, приложение ничего не пересылает и ничего не теряет.
//! * Исход уровня ДОСТАВКИ: сколько рендер ответит (`Applied` или `DeferredWhileRecording`) приложение не ждёт, чтобы
//!   не держать поток службы на каждый поворот; но «отправлено во время записи» ([`SendPhase::DuringRecording`])
//!   считается отдельно от «отправлено в покое» — рендер ответит на них разными исходами.

use render_loop::viewfinder::VideoProbeCommand;
use video_stabilization::VideoOrientationHint;

use super::arming::{ArmOutcome, DisarmOutcome, VideoArmFailure};
use super::arming_plan::VideoArmRequest;
use super::service::ProductVideoRecorder;
use crate::viewfinder_control::ControlDelivery;

/// Когда команда ушла: от этого зависит ответ рендера (в записи «верх» заморожен и поворот откладывается).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendPhase {
    /// Записи нет: рендер начнёт плавный переезд «верха».
    PreviewOnly,
    /// Идёт запись: рендер ответит `DeferredWhileRecording`, запомнит значение и применит его после стопа.
    DuringRecording,
}

/// Чем закончилась попытка переслать ориентацию рендеру.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveOrientationOutcome {
    /// Путь не взведён: пересылать некуда (ориентация вернётся из контекста при следующем взводе).
    NotArmed,
    /// Путь взведён без стабилизации (она выключена, `QuickTake`): ориентация цепочку не определяет, команду рендер
    /// отверг бы, поэтому не шлём.
    NoStabilization,
    /// У рендера уже эта ориентация (или эту недоставленную мы уже пробовали): команда не нужна.
    Unchanged,
    /// Команда лежит в ящике потока рендера.
    Sent(SendPhase),
    /// Рендеру команда не дошла (поток пропал или не поднимался). Та же ориентация повторно не шлётся.
    NotDelivered { delivery: ControlDelivery },
}

/// Счётчики пересылки ориентации приложением (исходы не сливаются, см. [`LiveOrientationOutcome`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveOrientationCounters {
    /// Отправлено в покое.
    pub sent_preview_only: u64,
    /// Отправлено во время записи (рендер отложит до стопа).
    pub sent_during_recording: u64,
    /// Не доставлено рендеру.
    pub not_delivered: u64,
    /// Пропущено: ориентация уже та же.
    pub skipped_unchanged: u64,
    /// Пропущено: путь не взведён.
    pub skipped_not_armed: u64,
    /// Пропущено: у пути нет стабилизации.
    pub skipped_no_stabilization: u64,
}

/// Что приложение знает о ориентации «верха» у рендера.
#[derive(Debug, Default)]
pub(super) struct LiveOrientationTracker {
    /// Ориентация, с которой рендер взведён, или последняя ДОСТАВЛЕННАЯ ему (в записи — принятая отложенной).
    render_orientation: Option<VideoOrientationHint>,
    /// Последняя ориентация, которую рендеру доставить не удалось: повторно её не шлём, пока она не сменится.
    undelivered_orientation: Option<VideoOrientationHint>,
    counters: LiveOrientationCounters,
}

/// Решение трекера о запрошенной ориентации.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendDecision {
    Skip,
    Send,
}

impl LiveOrientationTracker {
    /// Нужна ли команда для ориентации `requested`.
    fn decide(&mut self, requested: VideoOrientationHint) -> SendDecision {
        if self.render_orientation == Some(requested) {
            // Вернулись к тому, что у рендера: прежняя неудачная попытка устарела, новая смена снова будет попыткой.
            self.undelivered_orientation = None;
            return SendDecision::Skip;
        }
        if self.undelivered_orientation == Some(requested) {
            return SendDecision::Skip;
        }
        SendDecision::Send
    }

    /// Рендер принял (положил в ящик) ориентацию `delivered`.
    fn note_delivered(&mut self, delivered: VideoOrientationHint) {
        self.render_orientation = Some(delivered);
        self.undelivered_orientation = None;
    }

    /// Рендеру ориентацию `attempted` доставить не удалось.
    fn note_not_delivered(&mut self, attempted: VideoOrientationHint) {
        self.undelivered_orientation = Some(attempted);
    }

    /// Новая основа: рендер получил взвод с ориентацией `orientation` (`None` — путь снят или без стабилизации).
    fn rebase(&mut self, orientation: Option<VideoOrientationHint>) {
        self.render_orientation = orientation;
        self.undelivered_orientation = None;
    }
}

impl ProductVideoRecorder {
    /// Пересылает рендеру новую ориентацию телефона без перевзвода (см. документацию модуля). Дёшево вызывать на любое
    /// изменение контекста: то, что уже известно рендеру, команд не рождает.
    pub fn set_live_orientation(&mut self, requested: VideoOrientationHint) -> LiveOrientationOutcome {
        let outcome = self.decide_and_send_orientation(requested);
        let counters = &mut self.live_orientation.counters;
        match &outcome {
            LiveOrientationOutcome::NotArmed => counters.skipped_not_armed += 1,
            LiveOrientationOutcome::NoStabilization => counters.skipped_no_stabilization += 1,
            LiveOrientationOutcome::Unchanged => counters.skipped_unchanged += 1,
            LiveOrientationOutcome::Sent(SendPhase::PreviewOnly) => counters.sent_preview_only += 1,
            LiveOrientationOutcome::Sent(SendPhase::DuringRecording) => counters.sent_during_recording += 1,
            LiveOrientationOutcome::NotDelivered { .. } => counters.not_delivered += 1,
        }
        outcome
    }

    /// Счётчики пересылки ориентации (диагностика и тесты).
    pub fn live_orientation_counters(&self) -> LiveOrientationCounters {
        self.live_orientation.counters
    }

    fn decide_and_send_orientation(&mut self, requested: VideoOrientationHint) -> LiveOrientationOutcome {
        let Some(armed) = self.arming.armed_spec() else {
            return LiveOrientationOutcome::NotArmed;
        };
        if armed.orientation_hint().is_none() {
            return LiveOrientationOutcome::NoStabilization;
        }
        if self.live_orientation.decide(requested) == SendDecision::Skip {
            return LiveOrientationOutcome::Unchanged;
        }
        // Фаза фиксируется ДО отправки: именно она определяет, что ответит рендер (запись замораживает «верх»).
        let phase = if self.is_recording_active() {
            SendPhase::DuringRecording
        } else {
            SendPhase::PreviewOnly
        };
        match self
            .render
            .video_probe(VideoProbeCommand::SetLiveOrientation(requested))
        {
            ControlDelivery::Delivered => {
                self.live_orientation.note_delivered(requested);
                LiveOrientationOutcome::Sent(phase)
            }
            delivery => {
                self.live_orientation.note_not_delivered(requested);
                LiveOrientationOutcome::NotDelivered { delivery }
            }
        }
    }

    /// Взвод пути с согласованием трекера: основа обновляется, только если рендер реально получил взвод.
    pub(super) fn arm_path(&mut self, request: &VideoArmRequest) -> Result<ArmOutcome, VideoArmFailure> {
        match self.arming.arm(request) {
            Ok(outcome @ (ArmOutcome::Armed | ArmOutcome::Rearmed)) => {
                let armed_orientation = self.arming.armed_spec().and_then(|spec| spec.orientation_hint());
                self.live_orientation.rebase(armed_orientation);
                Ok(outcome)
            }
            // Рендеру ничего не отправлено: у него по-прежнему то, что мы ему доставляли.
            Ok(ArmOutcome::Unchanged) => Ok(ArmOutcome::Unchanged),
            // Неудачный взвод откатывается снятием: у рендера пути больше нет.
            Err(failure) => {
                self.live_orientation.rebase(None);
                // Единственная точка, через которую идёт любой взвод (превью и разовая запись): отказ — в журнал.
                self.journal.event(frame_journal::record::EventRecord::ArmFailed {
                    reason: super::journal_labels::arm_failure_label(&failure),
                });
                Err(failure)
            }
        }
    }

    /// Снятие взвода с согласованием трекера (пути нет — запоминать нечего).
    pub(super) fn disarm_path(&mut self) -> DisarmOutcome {
        let outcome = self.arming.disarm();
        self.live_orientation.rebase(None);
        outcome
    }

    /// Кодер подключён: рендер заморозил «верх» ориентацией файла, она и есть то, что у него сейчас.
    pub(super) fn note_orientation_frozen_by_encoder(&mut self, file_orientation: VideoOrientationHint) {
        self.live_orientation.rebase(Some(file_orientation));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use VideoOrientationHint::{Landscape0, Portrait90, ReversePortrait270};

    #[test]
    fn the_tracker_sends_each_change_once_and_skips_the_rendered_orientation() {
        let mut tracker = LiveOrientationTracker::default();
        tracker.rebase(Some(Portrait90));
        assert_eq!(
            tracker.decide(Portrait90),
            SendDecision::Skip,
            "взвод уже с этим верхом"
        );
        assert_eq!(tracker.decide(Landscape0), SendDecision::Send);
        tracker.note_delivered(Landscape0);
        assert_eq!(
            tracker.decide(Landscape0),
            SendDecision::Skip,
            "доставленное повтора не рождает"
        );
        assert_eq!(
            tracker.decide(Portrait90),
            SendDecision::Send,
            "возврат к прежнему — снова изменение"
        );
    }

    #[test]
    fn an_undelivered_orientation_is_not_retried_until_the_orientation_changes() {
        let mut tracker = LiveOrientationTracker::default();
        tracker.rebase(Some(Portrait90));
        assert_eq!(tracker.decide(Landscape0), SendDecision::Send);
        tracker.note_not_delivered(Landscape0);
        for _ in 0..5 {
            assert_eq!(tracker.decide(Landscape0), SendDecision::Skip, "шторма повторов нет");
        }
        // Вернулись к тому, что у рендера (ему ничего не нужно), потом снова повернули — это новое изменение.
        assert_eq!(tracker.decide(Portrait90), SendDecision::Skip);
        assert_eq!(tracker.decide(Landscape0), SendDecision::Send);
        // Другая ориентация, не равная ни рендеровой, ни недоставленной, — тоже попытка.
        tracker.note_not_delivered(Landscape0);
        assert_eq!(tracker.decide(ReversePortrait270), SendDecision::Send);
    }

    #[test]
    fn rebasing_forgets_the_delivered_value_and_the_failed_attempt() {
        let mut tracker = LiveOrientationTracker::default();
        tracker.note_delivered(Landscape0);
        tracker.note_not_delivered(Portrait90);
        tracker.rebase(Some(ReversePortrait270));
        assert_eq!(tracker.decide(Landscape0), SendDecision::Send);
        assert_eq!(
            tracker.decide(Portrait90),
            SendDecision::Send,
            "недоставленная попытка забыта новым взводом"
        );
        tracker.rebase(None);
        assert_eq!(tracker.decide(ReversePortrait270), SendDecision::Send);
    }
}
