//! Общее состояние службы видеозаписи между потоком экрана (рендер) и её рабочим потоком.
//!
//! Одна блокировка на всё, и каждая операция — короткая (никаких вызовов рекордера под ней):
//! * очередь команд — неограниченная: остановка записи никогда не теряется из-за «очередь полна»;
//! * контекст экрана и присутствие приложения — слоты «последнее значение побеждает», а не сообщения очереди;
//! * события — упорядоченный список, который экран забирает целиком; не схлопывается и не теряется;
//! * снимок — последний опубликованный; публикуется вместе с событиями под той же блокировкой, поэтому экран
//!   никогда не увидит снимок раньше события об исходе уже учтённой в нём команды;
//! * к службе подключён ровно один экран ([`ScreenAttachment`]): прежний экран после переустановки молчит.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use camera_screen::{
    RecordingEndCause, RecordingEndResult, VideoCommandId, VideoCommandOrigin, VideoCommandSubmission,
    VideoCommandWatermark, VideoFacts, VideoFactsSnapshot, VideoRecorderEvent, VideoRecorderUpdate, VideoRecordingKind,
    VideoScreenIntent, VideoSnapshotSequence, VideoSubmitRejection,
};
use shell_contract::turns::{self, Wait};
use video_contract::RecordingState;

use super::config::AppPresence;
use crate::camera_screen_video::{ScreenVideoMode, VideoPortContext};

/// Номер подключения экрана к службе. Команды и обновления принимаются только от текущего.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ScreenAttachment(u64);

/// Здоровье рабочего потока службы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoControlHealth {
    /// Поток работает и принимает команды.
    Running,
    /// Поток штатно завершился (выключение).
    Exited,
    /// Поток упал паникой: команды больше не принимаются.
    Panicked,
}

/// Команда в очереди службы вместе с контекстом экрана на момент нажатия.
pub(super) struct QueuedCommand {
    pub(super) id: VideoCommandId,
    pub(super) intent: VideoScreenIntent,
    pub(super) context: VideoPortContext,
}

/// Что рабочий поток забрал за одно пробуждение.
pub(super) struct WorkerInbox {
    pub(super) commands: Vec<QueuedCommand>,
    /// Новый контекст, если он сменился с прошлого пробуждения.
    pub(super) context_change: Option<VideoPortContext>,
    pub(super) presence: AppPresence,
    /// Подключён ли экран: без экрана (сценарий снял его) взвод превью не нужен.
    pub(super) screen_attached: bool,
    pub(super) shutdown_requested: bool,
}

/// Какие поколения слотов рабочий поток уже видел.
#[derive(Debug, Default)]
pub(super) struct SeenGenerations {
    context: u64,
}

struct ControlState {
    last_issued_command: u64,
    commands: VecDeque<QueuedCommand>,
    context: VideoPortContext,
    context_generation: u64,
    presence: AppPresence,
    attachment: Option<ScreenAttachment>,
    attachments_issued: u64,
    shutdown_requested: bool,
    health: VideoControlHealth,
    events: Vec<VideoRecorderEvent>,
    undelivered_snapshot: Option<VideoFactsSnapshot>,
    last_snapshot: Option<VideoFactsSnapshot>,
    /// Держит ли рабочий поток взведённое превью видео (последняя публикация конца итерации).
    worker_holds_preview: bool,
    /// Рабочий поток исполняет забранную из очереди команду, способную взвести камеру (взвод идёт прямо сейчас).
    executing_arming_command: bool,
}

/// Держит ли служба камеру под взводом превью видео (для порядка паузы приложения).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewHold {
    /// Взвода нет: камера в базовом состоянии.
    #[default]
    Released,
    /// Взвод есть или исполняется: камеру отпускать рано.
    Held,
}

/// Сколько рабочему потоку спать без событий.
#[derive(Debug, Clone, Copy)]
pub(super) struct WorkSleep {
    /// Через сколько ближайший срок по часам приложения (им меряется ожидание в пошаговом режиме).
    pub(super) until_due: Duration,
    /// Сколько спать по настоящим часам до перепроверки (живой режим).
    pub(super) real: Duration,
}

impl WorkSleep {
    /// Только забрать накопленное, не засыпая.
    #[cfg(test)]
    pub(super) const NONE: Self = Self {
        until_due: Duration::ZERO,
        real: Duration::ZERO,
    };
}

/// Общее состояние службы.
pub(super) struct ControlShared {
    state: Mutex<ControlState>,
    wake: Condvar,
}

impl ControlShared {
    pub(super) fn new(initial_context: VideoPortContext) -> Self {
        Self {
            state: Mutex::new(ControlState {
                last_issued_command: 0,
                commands: VecDeque::new(),
                context: initial_context,
                // Поколение `1` при старте: рабочий поток применит начальный контекст первым пробуждением.
                context_generation: 1,
                presence: AppPresence::Foreground,
                attachment: None,
                attachments_issued: 0,
                shutdown_requested: false,
                health: VideoControlHealth::Running,
                events: Vec::new(),
                undelivered_snapshot: None,
                last_snapshot: None,
                worker_holds_preview: false,
                executing_arming_command: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ControlState> {
        // Под блокировкой нет вызовов, способных запаниковать посреди правки, поэтому отравление безопасно
        // игнорировать: данные целы.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ---- Сторона экрана ---------------------------------------------------------------------------------------

    /// Подключает свежий экран: прежний отключается, новый сразу получает последний снимок состояния
    /// (например, «идёт запись», начатая прежним экраном).
    pub(super) fn attach_screen(&self) -> ScreenAttachment {
        let mut state = self.lock();
        state.attachments_issued += 1;
        let attachment = ScreenAttachment(state.attachments_issued);
        state.attachment = Some(attachment);
        state.undelivered_snapshot = state.last_snapshot.clone();
        // Будим поток: подключение экрана — условие взвода превью.
        state.context_generation += 1;
        self.wake.notify_one();
        attachment
    }

    /// Экран ушёл. Если это текущий экран — службе больше некому показывать носитель: опрос выключается.
    pub(super) fn detach_screen(&self, attachment: ScreenAttachment) {
        let mut state = self.lock();
        if state.attachment == Some(attachment) {
            state.attachment = None;
            state.context.screen_mode = ScreenVideoMode::OtherMode;
            state.context_generation += 1;
            self.wake.notify_one();
        }
    }

    /// Ставит команду в очередь и выдаёт ей номер. Неограниченная очередь: команда не теряется.
    pub(super) fn submit(
        &self,
        attachment: ScreenAttachment,
        intent: VideoScreenIntent,
        context: &VideoPortContext,
    ) -> VideoCommandSubmission {
        let mut state = self.lock();
        if let Some(reason) = submit_blocker(&state, attachment) {
            return VideoCommandSubmission::Rejected { reason };
        }
        // Источник запоминаем до перемещения команды в очередь: автоматика («взвести превью» после поворота) не
        // доказывает, что приложение на экране, и не должна вернуть его из фона.
        let intent_origin = intent.origin();
        state.last_issued_command += 1;
        let id = VideoCommandId::from_raw(state.last_issued_command);
        state.commands.push_back(QueuedCommand {
            id,
            intent,
            context: context.clone(),
        });
        if intent_origin == VideoCommandOrigin::UserAction {
            mark_screen_activity(&mut state);
        }
        self.wake.notify_one();
        VideoCommandSubmission::Submitted { id }
    }

    /// Обновляет слот контекста (последнее значение побеждает). Присутствие приложения он НЕ меняет: поворот
    /// телефона в момент ухода в фон не должен снова включать опрос носителя.
    pub(super) fn update_context(&self, attachment: ScreenAttachment, context: &VideoPortContext) {
        let mut state = self.lock();
        if state.attachment != Some(attachment) || state.context == *context {
            return;
        }
        state.context = context.clone();
        state.context_generation += 1;
        self.wake.notify_one();
    }

    /// Забирает события и свежий снимок для текущего экрана.
    pub(super) fn take_updates(&self, attachment: ScreenAttachment) -> VideoRecorderUpdate {
        let mut state = self.lock();
        if state.attachment != Some(attachment) {
            return VideoRecorderUpdate::default();
        }
        VideoRecorderUpdate {
            events: std::mem::take(&mut state.events),
            snapshot: state.undelivered_snapshot.take(),
        }
    }

    // ---- Сторона владельца ------------------------------------------------------------------------------------

    pub(super) fn set_presence(&self, presence: AppPresence) {
        let mut state = self.lock();
        if state.presence != presence {
            state.presence = presence;
            // Возвращение на экран — событие для опроса носителя: будим поток, чтобы перепроверить.
            state.context_generation += 1;
            self.wake.notify_one();
        }
    }

    pub(super) fn request_shutdown(&self) {
        self.lock().shutdown_requested = true;
        self.wake.notify_one();
    }

    pub(super) fn health(&self) -> VideoControlHealth {
        self.lock().health
    }

    /// Состояние записи по последнему опубликованному снимку (`Idle`, пока снимков не было).
    pub(super) fn published_recording_state(&self) -> video_contract::RecordingState {
        self.lock()
            .last_snapshot
            .as_ref()
            .map_or(video_contract::RecordingState::Idle, |snapshot| {
                snapshot.facts.recording_state.clone()
            })
    }

    /// Держит ли служба камеру под взводом превью. Держит, пока верно хотя бы одно: превью взведено; рабочий поток
    /// исполняет команду, способную взвести камеру; такая команда уже стоит в очереди. Последнее нужно порядку
    /// паузы: пользователь вошёл в `VIDEO` и тут же свернул приложение — команда ещё не забрана, но камеру
    /// отпускать нельзя, иначе служба взведёт превью уже закрытой камере.
    pub(super) fn preview_hold(&self) -> PreviewHold {
        let state = self.lock();
        let holds = state.worker_holds_preview
            || state.executing_arming_command
            || state.commands.iter().any(|queued| may_arm_camera(&queued.intent));
        if holds {
            PreviewHold::Held
        } else {
            PreviewHold::Released
        }
    }

    /// Взведено ли превью прямо сейчас и никакая команда взвода не ждёт и не исполняется. Это не [`Self::preview_hold`]:
    /// тот «держит камеру» уже по одной заявке, а заявка может кончиться отказом.
    #[cfg(not(target_os = "android"))]
    pub(super) fn is_preview_settled_armed(&self) -> bool {
        let state = self.lock();
        state.worker_holds_preview
            && !state.executing_arming_command
            && !state.commands.iter().any(|queued| may_arm_camera(&queued.intent))
    }

    // ---- Сторона рабочего потока ------------------------------------------------------------------------------

    /// Рабочий поток закончил итерацию и публикует, держит ли он взвод. Команды, ещё стоящие в очереди, держат
    /// камеру сами (см. [`Self::preview_hold`]), поэтому «не взведено» здесь не стирает их заявку.
    pub(super) fn publish_preview_hold(&self, armed: bool) {
        let mut state = self.lock();
        state.worker_holds_preview = armed;
        state.executing_arming_command = false;
    }

    /// Ждёт работы не дольше `sleep` и забирает всё накопленное разом.
    pub(super) fn wait_for_work(&self, seen: &mut SeenGenerations, sleep: WorkSleep) -> WorkerInbox {
        let mut state = self.lock();
        let has_work = |state: &ControlState, seen: &SeenGenerations| {
            !state.commands.is_empty() || state.shutdown_requested || state.context_generation != seen.context
        };
        if !has_work(&state, seen) {
            state = if turns::driven_by_steps() {
                // Срок считается по часам водителя. Ход отдаётся хотя бы раз даже при нулевом сроке: не наступивший
                // на стоящих часах срок не должен держать очередь.
                let wait = Wait::begin_limited(sleep.until_due);
                loop {
                    state = wait.sleep(&self.state, &self.wake, state);
                    if has_work(&state, seen) || wait.expired() {
                        break state;
                    }
                }
            } else {
                self.wake
                    .wait_timeout_while(state, sleep.real, |state| !has_work(state, seen))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            };
        }
        let context_change = (state.context_generation != seen.context).then(|| state.context.clone());
        seen.context = state.context_generation;
        let commands: Vec<QueuedCommand> = state.commands.drain(..).collect();
        // Забранные команды переходят из «в очереди» в «исполняются» под той же блокировкой: заявка на камеру не
        // пропадает ни на миг между очередью и исполнением.
        state.executing_arming_command = commands.iter().any(|queued| may_arm_camera(&queued.intent));
        WorkerInbox {
            commands,
            context_change,
            presence: state.presence,
            screen_attached: state.attachment.is_some(),
            shutdown_requested: state.shutdown_requested,
        }
    }

    /// Публикует события и снимок одной операцией. Снимок получает новый номер, только если что-то изменилось.
    pub(super) fn publish(&self, events: Vec<VideoRecorderEvent>, facts: VideoFacts, watermark: VideoCommandWatermark) {
        let mut state = self.lock();
        state.events.extend(events);
        push_snapshot_if_changed(&mut state, facts, watermark);
    }

    /// Рабочий поток завершился штатно.
    pub(super) fn mark_exited(&self) {
        self.lock().health = VideoControlHealth::Exited;
    }

    /// Рабочий поток упал: экран узнаёт об этом событием, новые команды отклоняются. Если шла запись, она потеряна:
    /// экран получает конец записи с итогом «не сохранена», а опубликованное состояние становится `Idle` — иначе
    /// порядок паузы приложения ждал бы дописывания файла, которое уже никто не выполнит.
    pub(super) fn mark_panicked(&self, recording: RecordingAtPanic) {
        let mut state = self.lock();
        state.health = VideoControlHealth::Panicked;
        state.commands.clear();
        state.worker_holds_preview = false;
        state.executing_arming_command = false;
        let published = state.last_snapshot.clone();
        let was_recording = recording == RecordingAtPanic::Active
            || published.as_ref().is_some_and(|snapshot| {
                matches!(
                    snapshot.facts.recording_state,
                    RecordingState::Recording | RecordingState::Paused | RecordingState::Stopping
                )
            });
        // Сначала «служба пропала» (экран сбрасывает затвор), затем честный итог файла: плашка потери записи
        // остаётся последней и не затирается общей плашкой «рекордер недоступен».
        state.events.push(VideoRecorderEvent::ControlLost);
        if was_recording {
            state.events.push(VideoRecorderEvent::RecordingEnded {
                cause: RecordingEndCause::ControlLost,
                result: RecordingEndResult::Lost {
                    detail: "служба видеозаписи упала посреди записи".to_owned(),
                },
            });
            let (mut facts, watermark) = match published {
                Some(snapshot) => (snapshot.facts, snapshot.processed_through),
                None => (VideoFacts::default(), VideoCommandWatermark::NOTHING_PROCESSED),
            };
            facts.recording_state = RecordingState::Idle;
            push_snapshot_if_changed(&mut state, facts, watermark);
        }
    }
}

/// Шла ли запись в момент паники рабочего потока (по данным самого рекордера, а не только по последней публикации).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordingAtPanic {
    /// Рекордер был в записи, паузе или остановке.
    Active,
    /// Записи не было (или узнать не удалось: тогда верим последнему опубликованному снимку).
    NotActiveOrUnknown,
}

/// Кладёт новый снимок, если факты или водяной знак изменились; номер растёт только тогда.
fn push_snapshot_if_changed(state: &mut ControlState, facts: VideoFacts, watermark: VideoCommandWatermark) {
    let changed = state
        .last_snapshot
        .as_ref()
        .is_none_or(|last| last.facts != facts || last.processed_through != watermark);
    if !changed {
        return;
    }
    let sequence = state
        .last_snapshot
        .as_ref()
        .map_or(VideoSnapshotSequence::from_raw(1), |last| last.sequence.next());
    let snapshot = VideoFactsSnapshot {
        sequence,
        processed_through: watermark,
        facts,
    };
    state.undelivered_snapshot = Some(snapshot.clone());
    state.last_snapshot = Some(snapshot);
}

/// Может ли команда взвести камеру под видео (взвод превью или разовая запись QuickTake): пока она в очереди или
/// исполняется, камеру отпускать нельзя.
fn may_arm_camera(intent: &VideoScreenIntent) -> bool {
    matches!(
        intent,
        VideoScreenIntent::ArmPreview(_) | VideoScreenIntent::StartRecording(VideoRecordingKind::QuickTake)
    )
}

/// Почему команду нельзя принять (или `None` — можно).
fn submit_blocker(state: &ControlState, attachment: ScreenAttachment) -> Option<VideoSubmitRejection> {
    match state.health {
        VideoControlHealth::Panicked => return Some(VideoSubmitRejection::WorkerStopped),
        VideoControlHealth::Exited => return Some(VideoSubmitRejection::PortClosed),
        VideoControlHealth::Running => {}
    }
    if state.shutdown_requested {
        return Some(VideoSubmitRejection::PortClosed);
    }
    (state.attachment != Some(attachment)).then_some(VideoSubmitRejection::ScreenDetached)
}

/// Пользователь отдал команду с экрана — значит, приложение видно (запасной путь, если оболочка не сообщила
/// `app_resumed`). Только команда пользователя: кадры и смена контекста могут прийти и в момент ухода в фон.
fn mark_screen_activity(state: &mut ControlState) {
    if state.presence == AppPresence::Background {
        state.presence = AppPresence::Foreground;
        state.context_generation += 1;
    }
}

#[cfg(test)]
#[path = "shared_tests.rs"]
mod tests;
