//! Подтверждение команд видеопути рендером (D1, пакет P2).
//!
//! `RenderControl::video_probe` возвращает только «доставлено в ящик»: отказ (`Rejected`, `SpecMismatch`) рендер
//! пишет позже в `RenderStatus::video_probe_commands`. Здесь — ограниченное ожидание этого итога и закрытия
//! кодера после стопа. Каждый исход — отдельный вариант: «рендер принял», «отказал», «статуса нет», «срок вышел»
//! не сливаются в один `bool`.

use std::time::Duration;

use render_loop::viewfinder::{EncoderLoss, VideoPathPhase, VideoProbeCommandKind, VideoProbeCommandOutcome};
use shell_contract::turns::Wait;

use crate::gpu_services::{RenderObservation, RenderStatusSource};

/// Шаг опроса статуса рендера при ожидании.
const STATUS_POLL_STEP: Duration = Duration::from_millis(2);

/// Отметка журнала команд рендера до отправки команды.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandLogMark {
    handled: u64,
    /// Сколько подключений кодера рендер уже довёл до итога. Подключение строит цель на служебном потоке и отвечает
    /// не сразу, а за это время рендер успевает ответить на другие команды: итог подключения ждётся по собственному
    /// счётчику, а не по общему (иначе чужой ответ принимался бы за ответ на `AttachEncoder`).
    attach_completions: u64,
}

/// Итог ожидания одной команды.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderCommandConfirmation {
    /// Рендер исполнил команду с этим итогом.
    Handled(VideoProbeCommandOutcome),
    /// Рендер исполнил команду, но последней в журнале оказалась другая (параллельное фото в видео): итог неизвестен.
    Unattributed,
    /// Статуса рендера нет (поток не поднят или источник не подключён): подтвердить нечем.
    StatusUnavailable,
    /// Рендер не исполнил команду за срок.
    TimedOut,
}

/// Итог ожидания закрытия кодера после `DetachEncoder`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderCloseWait {
    /// Рендер закрыл подключение кодера (хвост до кадра границы записан, swapchain отпущен).
    Closed,
    /// Диагностики видеопути нет (стенды без видоискателя): закрытие видно только по исполненной команде.
    DetachHandled,
    /// Статуса рендера нет: ждать нечего.
    StatusUnavailable,
    /// Кодера на стопе уже не было: рендер потерял его раньше (не по этой команде), файл оборван на последнем
    /// записанном кадре. Это НЕ обычное закрытие: запись обязана закончиться с причиной, а не «сохранена как есть».
    /// `loss` — подробности из ответа рендера или диагностики (`None`, если их нет нигде).
    EncoderLost { loss: Option<EncoderLoss> },
    /// Кодер не закрылся за срок (финализация пойдёт всё равно).
    TimedOut,
}

/// Итог ожидания снятия взвода видеопути рендером. Снятие асинхронно: команда `Disarm` принимается сразу
/// (`Applied`), а фаза `Disarmed` наступает позже — после хвоста стопа и простоя шагов видео на GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderTeardownWait {
    /// Рендер подтвердил фазу `Disarmed`: лизинги кадров возвращены, камеру можно возвращать к базе.
    Disarmed,
    /// Статуса рендера (или диагностики видеопути) нет: подтвердить нечем, ждать нечего.
    StatusUnavailable,
    /// Команда не дошла до потока рендера: снятия не будет.
    CommandNotDelivered,
    /// Рендер не принял команду или не снял путь за срок: камера возвращается к базе без подтверждения.
    TimedOut,
}

/// Отметка закрытий кодера до стопа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderCloseMark {
    log: CommandLogMark,
    sessions_closed: Option<u64>,
    /// Сколько команд рендер уже ответил «кодер потерян» до стопа: потеря именно этого стопа — рост относительно него.
    commands_found_lost: u64,
}

/// Снимает отметку журнала команд (вызывать ДО отправки команды).
pub fn mark_command_log(source: &dyn RenderStatusSource) -> Option<CommandLogMark> {
    match source.observe() {
        RenderObservation::Live { status, .. } => Some(CommandLogMark {
            handled: handled_commands(&status.video_probe_commands),
            attach_completions: status.video_probe_commands.attach_completions,
        }),
        RenderObservation::Unavailable { .. } => None,
    }
}

/// Ждёт, пока рендер исполнит команду вида `kind`, отправленную после отметки `mark`.
pub fn await_command(
    source: &dyn RenderStatusSource,
    mark: Option<CommandLogMark>,
    kind: VideoProbeCommandKind,
    timeout: Duration,
) -> RenderCommandConfirmation {
    let Some(mark) = mark else {
        return RenderCommandConfirmation::StatusUnavailable;
    };
    let wait = Wait::begin_limited(timeout);
    loop {
        match source.observe() {
            RenderObservation::Live { status, .. } => {
                let log = &status.video_probe_commands;
                // Подключение кодера отвечает позже самой команды и других команд: его итог читается из собственной
                // записи журнала, поэтому «неопределённого» ответа у него нет.
                if kind == VideoProbeCommandKind::AttachEncoder {
                    if log.attach_completions > mark.attach_completions
                        && let Some(outcome) = &log.last_attach_encoder
                    {
                        return RenderCommandConfirmation::Handled(outcome.clone());
                    }
                } else if handled_commands(log) > mark.handled {
                    return match &log.last {
                        Some(record) if record.kind == kind => {
                            RenderCommandConfirmation::Handled(record.outcome.clone())
                        }
                        Some(_) | None => RenderCommandConfirmation::Unattributed,
                    };
                }
            }
            RenderObservation::Unavailable { .. } => return RenderCommandConfirmation::StatusUnavailable,
        }
        if wait.expired() {
            return RenderCommandConfirmation::TimedOut;
        }
        wait.pause(STATUS_POLL_STEP);
    }
}

/// Что показывает фаза видеопути о команде, итог которой в журнале вытеснила другая команда.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnattributedVerdict {
    /// Следствие команды видно в фазе пути: она исполнена.
    EffectVisible,
    /// Следствия нет: команду отклонили (итог вытеснила следующая команда), пути в нужном состоянии нет.
    EffectMissing,
    /// Фазу прочитать нельзя (нет диагностики видоискателя): подтвердить нечем.
    CannotTell,
}

/// Фаза видеопути по статусу рендера (`None` — статуса или диагностики видоискателя нет).
pub fn observed_video_path_phase(source: &dyn RenderStatusSource) -> Option<VideoPathPhase> {
    match source.observe() {
        RenderObservation::Live { status, .. } => status
            .backend
            .viewfinder
            .as_ref()
            .map(|viewfinder| viewfinder.video_probe.phase),
        RenderObservation::Unavailable { .. } => None,
    }
}

/// Приговор для команды `kind`, итог которой в журнале занят другой командой (журнал хранит только последнюю).
///
/// Раньше такой исход считался успехом: отказ `AttachEncoder`, прикрытый следующей командой (паузой, фото в видео),
/// давал запись без кадров и без плашки. Теперь решает наблюдаемое состояние пути, а не догадка.
pub fn judge_unattributed(kind: VideoProbeCommandKind, phase: Option<VideoPathPhase>) -> UnattributedVerdict {
    let Some(phase) = phase else {
        return UnattributedVerdict::CannotTell;
    };
    let effect_visible = match kind {
        VideoProbeCommandKind::Arm => !matches!(phase, VideoPathPhase::Disarmed),
        VideoProbeCommandKind::AttachEncoder => {
            matches!(phase, VideoPathPhase::Recording | VideoPathPhase::StoppingAtBoundary)
        }
        // Остальные команды этим путём не подтверждаются: следствие по фазе не определить.
        _ => return UnattributedVerdict::CannotTell,
    };
    if effect_visible {
        UnattributedVerdict::EffectVisible
    } else {
        UnattributedVerdict::EffectMissing
    }
}

/// Снимает отметку закрытий кодера (вызывать ДО `DetachEncoder`).
pub fn mark_encoder_close(source: &dyn RenderStatusSource) -> Option<EncoderCloseMark> {
    match source.observe() {
        RenderObservation::Live { status, .. } => Some(EncoderCloseMark {
            log: CommandLogMark {
                handled: handled_commands(&status.video_probe_commands),
                attach_completions: status.video_probe_commands.attach_completions,
            },
            commands_found_lost: status.video_probe_commands.encoder_lost,
            sessions_closed: status
                .backend
                .viewfinder
                .as_ref()
                .map(|viewfinder| viewfinder.video_probe.encoder_sessions_closed),
        }),
        RenderObservation::Unavailable { .. } => None,
    }
}

/// Ждёт закрытия кодера: счётчик `encoder_sessions_closed` вырос или путь уже не пишет (`Armed`/`Disarmed`).
pub fn await_encoder_close(
    source: &dyn RenderStatusSource,
    mark: Option<EncoderCloseMark>,
    timeout: Duration,
) -> EncoderCloseWait {
    let Some(mark) = mark else {
        return EncoderCloseWait::StatusUnavailable;
    };
    let wait = Wait::begin_limited(timeout);
    loop {
        match source.observe() {
            RenderObservation::Live { status, .. } => {
                let detach_handled = handled_commands(&status.video_probe_commands) > mark.log.handled;
                if detach_handled && status.video_probe_commands.encoder_lost > mark.commands_found_lost {
                    // Рендер ответил на `DetachEncoder` «кодера нет»: подробности — из ответа, иначе из диагностики.
                    let from_answer = match status.video_probe_commands.last.as_ref().map(|record| &record.outcome) {
                        Some(VideoProbeCommandOutcome::EncoderLost(loss)) => Some(*loss),
                        _ => None,
                    };
                    let from_diagnostics = status
                        .backend
                        .viewfinder
                        .as_ref()
                        .and_then(|viewfinder| viewfinder.video_probe.last_encoder_loss);
                    return EncoderCloseWait::EncoderLost {
                        loss: from_answer.or(from_diagnostics),
                    };
                }
                match (status.backend.viewfinder.as_ref(), mark.sessions_closed) {
                    (Some(viewfinder), Some(before)) => {
                        let probe = &viewfinder.video_probe;
                        let no_longer_recording =
                            detach_handled && matches!(probe.phase, VideoPathPhase::Armed | VideoPathPhase::Disarmed);
                        if probe.encoder_sessions_closed > before || no_longer_recording {
                            return EncoderCloseWait::Closed;
                        }
                    }
                    _ if detach_handled => return EncoderCloseWait::DetachHandled,
                    _ => {}
                }
            }
            RenderObservation::Unavailable { .. } => return EncoderCloseWait::StatusUnavailable,
        }
        if wait.expired() {
            return EncoderCloseWait::TimedOut;
        }
        wait.pause(STATUS_POLL_STEP);
    }
}

/// Ждёт фазу `Disarmed` после принятой команды `Disarm`. Вызывать ПОСЛЕ подтверждения самой команды
/// ([`await_command`]): статус, снятый до её обработки, мог показывать `Disarmed` от прошлого пути.
///
/// Никогда не вызывать на потоке рендера: цикл ждёт между опросами статуса, который этот же поток публикует.
pub fn await_video_path_disarmed(source: &dyn RenderStatusSource, timeout: Duration) -> RenderTeardownWait {
    let wait = Wait::begin_limited(timeout);
    loop {
        match source.observe() {
            RenderObservation::Live { status, .. } => match status.backend.viewfinder.as_ref() {
                None => return RenderTeardownWait::StatusUnavailable,
                Some(viewfinder) if viewfinder.video_probe.phase == VideoPathPhase::Disarmed => {
                    return RenderTeardownWait::Disarmed;
                }
                Some(_) => {}
            },
            RenderObservation::Unavailable { .. } => return RenderTeardownWait::StatusUnavailable,
        }
        if wait.expired() {
            return RenderTeardownWait::TimedOut;
        }
        wait.pause(STATUS_POLL_STEP);
    }
}

/// Сколько команд видеопути рендер обработал (любым исходом, включая «кодер потерян»).
///
/// Отложенные до конца записи ([`VideoProbeCommandOutcome::DeferredWhileRecording`], живая ориентация) НЕ считаются
/// сознательно: их никто не ждёт, а счёт такого ответа «подтвердил» бы чужую команду раньше её исполнения.
pub(crate) fn handled_commands(log: &render_loop::viewfinder::VideoProbeCommandLog) -> u64 {
    log.applied + log.already_attached + log.nothing_to_detach + log.rejected + log.unsupported + log.encoder_lost
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_command_that_found_the_encoder_lost_counts_as_handled() {
        let mut log = render_loop::viewfinder::VideoProbeCommandLog::default();
        assert_eq!(handled_commands(&log), 0);
        log.note(
            VideoProbeCommandKind::DetachEncoder,
            VideoProbeCommandOutcome::EncoderLost(render_loop::viewfinder::EncoderLoss {
                cause: render_loop::viewfinder::EncoderLossCause::PainterRebuilt,
                last_written_sensor_ts_ns: None,
            }),
        );
        assert_eq!(
            handled_commands(&log),
            1,
            "иначе ожидание закрытия кодера ждало бы весь срок"
        );
    }

    use super::*;

    /// Источник статуса стенда: отдаёт один и тот же журнал команд.
    struct FixedLogSource(render_loop::viewfinder::VideoProbeCommandLog);

    impl RenderStatusSource for FixedLogSource {
        fn observe(&self) -> RenderObservation {
            let mut status = crate::gpu_test_support::presenting_status();
            status.video_probe_commands = self.0.clone();
            RenderObservation::Live {
                status: Box::new(status),
                validation: crate::gpu_services::ValidationState::Enabled,
            }
        }
    }

    /// Ответ на другую команду, пришедший за время подключения кодера, не принимается за ответ на `AttachEncoder`:
    /// ожидание ждёт итог подключения и возвращает именно его (раньше это давало `Unattributed` и откат записи).
    #[test]
    fn an_attach_wait_ignores_other_commands_answered_while_the_target_builds() {
        let mut log = render_loop::viewfinder::VideoProbeCommandLog::default();
        let mark = CommandLogMark {
            handled: handled_commands(&log),
            attach_completions: log.attach_completions,
        };
        // За время подключения рендер ответил на другую команду.
        log.note(VideoProbeCommandKind::SetViewAssist, VideoProbeCommandOutcome::Applied);
        let source = FixedLogSource(log.clone());
        assert_eq!(
            await_command(
                &source,
                Some(mark),
                VideoProbeCommandKind::AttachEncoder,
                Duration::from_millis(30)
            ),
            RenderCommandConfirmation::TimedOut,
            "чужой ответ подключение не подтверждает"
        );

        // Теперь подключение дошло до итога, а потом рендер ответил на ещё одну команду, затёршую `last`.
        log.note(VideoProbeCommandKind::AttachEncoder, VideoProbeCommandOutcome::Applied);
        log.note(VideoProbeCommandKind::SetViewAssist, VideoProbeCommandOutcome::Applied);
        let source = FixedLogSource(log);
        assert_eq!(
            await_command(
                &source,
                Some(mark),
                VideoProbeCommandKind::AttachEncoder,
                Duration::from_millis(30)
            ),
            RenderCommandConfirmation::Handled(VideoProbeCommandOutcome::Applied)
        );
    }

    /// Отказ цели и отмена подключения приходят как итог подключения (с причиной), а не как таймаут.
    #[test]
    fn an_attach_wait_returns_a_target_rejection_and_a_cancellation_as_the_outcome() {
        for outcome in [
            VideoProbeCommandOutcome::Rejected {
                reason: "swapchain не создан".to_owned(),
            },
            VideoProbeCommandOutcome::AttachCancelled,
        ] {
            let mut log = render_loop::viewfinder::VideoProbeCommandLog::default();
            let mark = CommandLogMark {
                handled: 0,
                attach_completions: 0,
            };
            log.note(VideoProbeCommandKind::AttachEncoder, outcome.clone());
            assert_eq!(
                await_command(
                    &FixedLogSource(log),
                    Some(mark),
                    VideoProbeCommandKind::AttachEncoder,
                    Duration::from_millis(30)
                ),
                RenderCommandConfirmation::Handled(outcome)
            );
        }
    }

    #[test]
    fn unattributed_attach_is_a_success_only_when_the_path_is_really_recording() {
        for (phase, expected) in [
            (VideoPathPhase::Recording, UnattributedVerdict::EffectVisible),
            (VideoPathPhase::StoppingAtBoundary, UnattributedVerdict::EffectVisible),
            (VideoPathPhase::Armed, UnattributedVerdict::EffectMissing),
            (VideoPathPhase::Disarmed, UnattributedVerdict::EffectMissing),
        ] {
            assert_eq!(
                judge_unattributed(VideoProbeCommandKind::AttachEncoder, Some(phase)),
                expected,
                "{phase:?}"
            );
        }
    }

    #[test]
    fn unattributed_arm_is_a_success_only_when_the_chain_is_up() {
        for (phase, expected) in [
            (VideoPathPhase::Armed, UnattributedVerdict::EffectVisible),
            (VideoPathPhase::Recording, UnattributedVerdict::EffectVisible),
            (VideoPathPhase::Disarmed, UnattributedVerdict::EffectMissing),
        ] {
            assert_eq!(
                judge_unattributed(VideoProbeCommandKind::Arm, Some(phase)),
                expected,
                "{phase:?}"
            );
        }
    }

    #[test]
    fn without_diagnostics_or_for_unjudgeable_commands_the_verdict_is_cannot_tell() {
        assert_eq!(
            judge_unattributed(VideoProbeCommandKind::AttachEncoder, None),
            UnattributedVerdict::CannotTell
        );
        assert_eq!(
            judge_unattributed(VideoProbeCommandKind::Pause, Some(VideoPathPhase::Recording)),
            UnattributedVerdict::CannotTell
        );
    }

    /// За очередью ходов срок ожидания идёт по часам водителя: настоящее время его не двигает.
    #[cfg(not(target_os = "android"))]
    #[test]
    fn in_stepped_mode_the_confirmation_deadline_follows_the_drivers_clock() {
        use std::sync::{Arc, Mutex};

        use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
        use shell_contract::time_source::fake::ManualTimeSource;
        use shell_contract::turns::table::{DismissOnDrop, TurnLimits, TurnTable};

        let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
        let table = TurnTable::new(
            time.clone(),
            TurnLimits {
                longest_turn: Duration::from_secs(20),
                most_rounds: 100,
            },
        );
        let _dismiss = DismissOnDrop(Arc::clone(&table));
        let outcome = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&outcome);
        table
            .spawn("waiter", move || {
                let source = FixedLogSource(render_loop::viewfinder::VideoProbeCommandLog::default());
                let mark = mark_command_log(&source);
                *seen.lock().expect("итог") = Some(await_command(
                    &source,
                    mark,
                    VideoProbeCommandKind::Arm,
                    Duration::from_millis(30),
                ));
            })
            .expect("поток");

        table.settle().expect("опрос успокаивается");
        std::thread::sleep(Duration::from_millis(60));
        table.settle().expect("часы стоят");
        assert_eq!(*outcome.lock().expect("итог"), None, "настоящее время срок не двигает");

        time.advance(Duration::from_millis(30));
        table.settle().expect("срок вышел");
        assert_eq!(
            *outcome.lock().expect("итог"),
            Some(RenderCommandConfirmation::TimedOut)
        );
    }
}
