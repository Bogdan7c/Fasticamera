//! Сверка затвора экрана с правдой службы видеозаписи: номера команд, их исходы, концы записи и снимки.
//!
//! Порядок важен и закреплён контрактом ([`crate::video::contract`]): сначала события по порядку, затем снимок.
//! Затвор двигает только «свежий» снимок — тот, что учёл последнюю отправленную экраном команду затвора
//! ([`SnapshotFreshness`]). Поэтому запоздалое «идёт запись» больше не отменяет только что нажатую паузу или
//! стоп, и никакой «заплатки» в редьюсере для этого не нужно.

use shell_contract::haptics::HapticPattern;
use video_contract::RecordingState;

use super::Ctx;
use crate::look_view::ProblemKind;
use crate::outcome::ActionOutcome;
use crate::shutter::ShutterState;
use crate::video::ledger::SnapshotFreshness;
use crate::video::{
    QuickTakePhase, RawSceneEndReason, RecordingEndCause, RecordingEndResult, VideoAlert, VideoCommandId,
    VideoCommandKind, VideoCommandOutcome, VideoCommandSubmission, VideoFacts, VideoFactsSnapshot, VideoRecorderEvent,
    VideoRecorderUpdate, VideoSubmitRejection,
};

/// Исполнитель вернул номер команды (или отказ постановки в очередь).
pub(super) fn on_command_submitted(
    ctx: &mut Ctx<'_>,
    kind: VideoCommandKind,
    submission: VideoCommandSubmission,
) -> ActionOutcome {
    match submission {
        VideoCommandSubmission::Submitted { id } => {
            ctx.state.video.commands.command_submitted(kind, id);
            super::video_sync_arming::on_arming_submitted(ctx, kind, id);
        }
        VideoCommandSubmission::Rejected { reason } => on_submission_rejected(ctx, kind, reason),
    }
    ActionOutcome::Applied
}

/// Команду не удалось даже поставить в очередь: оптимистичный затвор откатывается, баннер честно говорит, что
/// видео недоступно. Номер не выдан — ждать исхода нечего.
fn on_submission_rejected(ctx: &mut Ctx<'_>, kind: VideoCommandKind, reason: VideoSubmitRejection) {
    ctx.state.video.commands.command_rejected(kind);
    if !kind.drives_shutter() {
        return;
    }
    if matches!(kind, VideoCommandKind::StartRecording) {
        reset_shutter_to_idle(ctx);
    }
    // Чужой (заменённый) экран не показывает баннер: команды теперь принимает свежий экран.
    if reason != VideoSubmitRejection::ScreenDetached {
        raise_video_alert(ctx, VideoAlert::RecorderUnavailable);
    }
}

/// Порция обновлений службы за кадр.
pub(super) fn on_recorder_updated(ctx: &mut Ctx<'_>, update: VideoRecorderUpdate) -> ActionOutcome {
    for event in update.events {
        apply_event(ctx, event);
    }
    if let Some(snapshot) = update.snapshot {
        apply_snapshot(ctx, snapshot);
    }
    ActionOutcome::Applied
}

/// Снимок без номера от стенда или golden-кадра: верится целиком (служба видеозаписи не участвует).
pub(super) fn on_unsequenced_facts(ctx: &mut Ctx<'_>, facts: VideoFacts) -> ActionOutcome {
    reconcile_shutter_with(ctx, &facts);
    let now = ctx.state.last_time;
    ctx.state.video.accept_facts(facts, now);
    ActionOutcome::Applied
}

fn apply_event(ctx: &mut Ctx<'_>, event: VideoRecorderEvent) {
    match event {
        VideoRecorderEvent::CommandFinished { id, kind, outcome } => on_command_finished(ctx, id, kind, outcome),
        VideoRecorderEvent::RecordingEnded { cause, result } => on_recording_ended(ctx, &cause, &result),
        VideoRecorderEvent::RawSceneEnded { reason } => on_raw_scene_ended(ctx, reason),
        VideoRecorderEvent::ControlLost => {
            ctx.state.video.commands.forget_pending();
            super::video_sync_arming::on_control_lost(ctx);
            reset_shutter_to_idle(ctx);
            raise_video_alert(ctx, VideoAlert::RecorderUnavailable);
        }
    }
}

fn on_command_finished(ctx: &mut Ctx<'_>, id: VideoCommandId, kind: VideoCommandKind, outcome: VideoCommandOutcome) {
    let was_awaited_start = ctx.state.video.commands.resolve_start(id);
    super::video_sync_arming::on_arming_finished(ctx, kind, id, &outcome);
    match outcome {
        VideoCommandOutcome::Accepted => {
            // Таймер записи пускается только по подтверждению рекордера, а не по тапу. Если пользователь успел
            // нажать паузу, пока старт подтверждался, часы не пускаются: их пустит свежий снимок после «продолжить».
            let recording_now = matches!(
                ctx.state.shutter,
                ShutterState::Recording { .. } | ShutterState::RecordingLocked { .. }
            );
            if was_awaited_start && recording_now {
                ctx.state.video.start_local_timer(ctx.state.last_time);
            }
        }
        VideoCommandOutcome::Refused(problem) | VideoCommandOutcome::Failed(problem) => {
            if was_awaited_start {
                reset_shutter_to_idle(ctx);
            }
            // Взвод и снятие превью — автоматика экрана: пользователь ничего не нажимал, поэтому их исход НИКОГДА не
            // поднимает ни баннер, ни вибро, какой бы причина ни была (отказ взвода честно покажет кнопка записи).
            if super::video_sync_arming::is_arming_kind(kind) {
                return;
            }
            // Баннер — КАЖДЫЙ раз, даже если причина та же, что в прошлый раз (номер баннера растёт).
            match problem.alert() {
                Some(alert) => raise_video_alert(ctx, alert),
                // Стоп без записи — без вибро: пользователь ничего не нажимал.
                None if kind == VideoCommandKind::StopRecording => {}
                None => ctx.emit(crate::effect::Effect::Haptic(HapticPattern::Error)),
            }
        }
    }
}

fn on_recording_ended(ctx: &mut Ctx<'_>, cause: &RecordingEndCause, result: &RecordingEndResult) {
    if cause.is_automatic() {
        reset_shutter_to_idle(ctx);
    }
    let alert = match result {
        RecordingEndResult::Lost { .. } => Some(VideoAlert::RecordingLost),
        RecordingEndResult::Saved { .. } => cause.alert(),
    };
    if let Some(alert) = alert {
        raise_video_alert(ctx, alert);
    }
}

/// Сцена кончилась. Не по кнопке — затвор экрана возвращается в покой (человек стоп не нажимал); сцена, оборванная
/// на старте, откатывает оптимистичный затвор так же. Баннер даёт причина; нормальный конец (предел объёма) — без
/// вибро ошибки: сцена целая.
fn on_raw_scene_ended(ctx: &mut Ctx<'_>, reason: RawSceneEndReason) {
    // Сцена, не начавшись, не пришлёт подтверждения старта: ждать его больше нечего. Для остальных концов команды
    // затвора не трогаем: стоп человека ещё должен отсеивать запоздавшие снимки «идёт запись».
    if reason == RawSceneEndReason::StartFailed {
        ctx.state.video.commands.forget_pending();
    }
    if reason.is_automatic() {
        reset_shutter_to_idle(ctx);
    }
    let Some(alert) = reason.alert() else {
        return;
    };
    if reason.is_normal_end() {
        ctx.state.look.raise_local_problem(ProblemKind::Video(alert));
        ctx.emit(crate::effect::Effect::Haptic(HapticPattern::Warning));
    } else {
        raise_video_alert(ctx, alert);
    }
}

fn apply_snapshot(ctx: &mut Ctx<'_>, snapshot: VideoFactsSnapshot) {
    match ctx.state.video.commands.classify_snapshot(&snapshot) {
        SnapshotFreshness::Outdated => {}
        SnapshotFreshness::StaleForShutter => {
            // Носитель, фонарик и помощники — правда и в устаревшем для затвора снимке; состояние записи и
            // длительность — нет (они ещё не знают о нажатой паузе или стопе).
            let facts = &mut ctx.state.video.facts;
            facts.storage = snapshot.facts.storage;
            facts.space_estimate = snapshot.facts.space_estimate;
            facts.video_still_in_flight = snapshot.facts.video_still_in_flight;
            facts.active_torch = snapshot.facts.active_torch;
            facts.assistant_overlays = snapshot.facts.assistant_overlays;
            // Что снимет следующая запись — свойство покоя (как носитель), а не состояния затвора; факты идущей
            // сцены, наоборот, как состояние записи ждут свежего снимка.
            facts.raw_scene_readiness = snapshot.facts.raw_scene_readiness;
        }
        SnapshotFreshness::Fresh => {
            reconcile_shutter_with(ctx, &snapshot.facts);
            let now = ctx.state.last_time;
            ctx.state.video.accept_facts(snapshot.facts, now);
        }
    }
}

/// Приводит затвор к правде рекордера. Вызывается только для снимка, которому можно верить.
fn reconcile_shutter_with(ctx: &mut Ctx<'_>, facts: &VideoFacts) {
    let now = ctx.state.last_time;
    let locked = matches!(ctx.state.video.quicktake, QuickTakePhase::Locked { .. });
    match &facts.recording_state {
        RecordingState::Recording => match ctx.state.shutter {
            ShutterState::Paused { .. } => {
                ctx.state.video.resume_local_timer(now);
                ctx.state.shutter = recording_shutter(locked, now);
            }
            ShutterState::Recording { .. } | ShutterState::RecordingLocked { .. } => {
                // Запись идёт, а часы стоят: подтверждение старта пришло снимком раньше события — пускаем.
                if ctx.state.video.local_started_at.is_none() {
                    ctx.state.video.start_local_timer(now);
                }
            }
            ShutterState::Idle => {
                // Запись начата прежним экраном (переустановка) или стендом: экран подхватывает её. Уже записанное
                // показывает снимок (таймер — максимум из длительности рекордера и локальных часов).
                ctx.state.shutter = recording_shutter(locked, now);
                ctx.state.video.start_local_timer(now);
            }
            _ => {}
        },
        RecordingState::Paused => {
            if matches!(
                ctx.state.shutter,
                ShutterState::Idle | ShutterState::Recording { .. } | ShutterState::RecordingLocked { .. }
            ) {
                if ctx.state.video.local_started_at.is_none() {
                    ctx.state.video.start_local_timer(now);
                }
                ctx.state.video.pause_local_timer(now);
                ctx.state.shutter = ShutterState::Paused {
                    since: now,
                    elapsed_before_pause_us: ctx.state.video.local_accumulated_us,
                };
            }
        }
        RecordingState::Idle | RecordingState::Failed(_) => {
            if ctx.state.shutter.is_video_active() && !ctx.state.video.is_start_pending() {
                reset_shutter_to_idle(ctx);
            }
        }
        RecordingState::Stopping => {}
    }
}

fn recording_shutter(locked: bool, since: shell_contract::clock::MonotonicNanos) -> ShutterState {
    if locked {
        ShutterState::RecordingLocked { since }
    } else {
        ShutterState::Recording { since }
    }
}

/// Затвор в покой: запись не идёт (отказ старта, автостоп, потеря службы).
pub(super) fn reset_shutter_to_idle(ctx: &mut Ctx<'_>) {
    if ctx.state.shutter.is_video_active() {
        ctx.state.shutter = ShutterState::Idle;
    }
    ctx.state.video.quicktake = QuickTakePhase::Inactive;
    ctx.state.video.reset_local_timer();
}

/// Баннер видео с причиной + вибро ошибки.
pub(super) fn raise_video_alert(ctx: &mut Ctx<'_>, alert: VideoAlert) {
    ctx.state.look.raise_local_problem(ProblemKind::Video(alert));
    ctx.emit(crate::effect::Effect::Haptic(HapticPattern::Error));
}
