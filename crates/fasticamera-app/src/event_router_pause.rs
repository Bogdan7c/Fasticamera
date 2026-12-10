//! Порядок действий маршрутизатора при уходе Activity с переднего плана (`ShellEvent::Paused`).
//!
//! Владеет одним решением — **когда** отпускать камеру, — и одним инвариантом: активная видеозапись сначала
//! получает просьбу остановиться и дописать файл, и только потом камера уходит в фон. Иначе движок закрывает
//! устройство, пока рекордер ещё финализирует ролик, и файл может оборваться.
//!
//! Модуль не знает, как устроены рекордер и движок камеры: он говорит с ними через два порта
//! ([`RecordingPausePort`], [`CameraPausePort`]). Это позволяет проверить порядок фейками.
//!
//! ## Камера под нашим же SAF-пикером: отпускаем (решение W5)
//!
//! Пикер `ACTION_OPEN_DOCUMENT_TREE` — полноэкранная Activity другого приложения (DocumentsUI). Она целиком
//! закрывает нашу, и система вызывает у нас `onPause`, а затем `onStop`
//! (developer.android.com/guide/components/activities/state-changes, «Activity or dialog appears in foreground»).
//! Держать камеру открытой «тёпло» в этом состоянии небезопасно:
//! * «Android 9 (API level 28) and higher don't allow for microphone or camera access when your app is in the
//!   background» (developer.android.com/privacy-and-security/about); разрешение `CAMERA` — «while-in-use»: оно действует,
//!   только пока приложение на переднем плане, а из фона камерой пользуется лишь служба переднего плана типа `camera`
//!   (developer.android.com/develop/background-work/services/fgs/service-types и .../fgs/restrictions-bg-start).
//!   Вывод (не цитата): остановленная Activity без такой службы права на камеру не имеет, и система отрежет камеру
//!   сама (`CameraDevice.StateCallback.onError`/`onDisconnected`) — вместо «тёплого» возврата будет авария с восстановлением;
//! * держать камеру, не будучи верхним приложением, документация допускает для приложения, которое остаётся **видимым**
//!   в многооконном режиме (developer.android.com/develop/ui/views/layout/support-multi-window-mode,
//!   «Exclusive resource access»), — не наш случай: под полноэкранным пикером нас не видно;
//! * Oplus замораживает фоновые процессы (`camera_lifecycle.rs`, итог foundation 04), а из пикера пользователь может уйти
//!   «Домой» — тогда нам не придёт больше ни одного события, и «тёплое» удержание стало бы фоновым.
//!
//! Поэтому причина паузы различается явно ([`PauseCause`]), но путь камеры для обеих причин один —
//! [`CameraOnPause::Release`]. Обещание спецификации «камера на паузе, сессия не теряется» под пикером **не выполнено**:
//! по возврату движок открывает камеру холодно (`enter_foreground`) и восстанавливает желаемое состояние; холодное
//! открытие сбрасывает точку фокуса и белую (`camera-core/src/streaming_pause.rs`). Смягчение одно: пикер открывается
//! только со страницы настроек, так что переоткрытие идёт, пока видоискатель закрыт страницей. Принять это или искать
//! другой путь (например, службу переднего плана) — решение владельца.

use std::time::{Duration, Instant};

use shell_contract::saf_storage::SafPickRequestId;
use video_contract::{RecordingState, VideoStopReason};

use crate::camera_service::CameraDispatch;
use crate::video_control::PreviewHold;
use crate::video_recording::VideoInterruptSignal;

const LOG_TARGET: &str = "fasticamera::router";

/// Почему Activity ушла с переднего плана.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PauseCause {
    /// Нашу Activity закрыл наш же системный SAF-пикер (запрос `request` ещё открыт).
    OwnSafPicker { request: SafPickRequestId },
    /// Любой другой уход: «Домой», другое приложение, блокировка экрана.
    LeftForeground,
}

/// Что делать с камерой на паузе. Вариант один намеренно: «держать тёплой» под нашим пикером запрещено
/// платформой (см. документацию модуля), а лишний вариант соблазнял бы его включить.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CameraOnPause {
    /// Камера уходит в фон (`enter_background`): устройство закрывается, желаемое состояние сохраняется.
    Release,
}

impl PauseCause {
    /// Путь камеры для этой причины паузы. Обе причины отпускают камеру — почему, см. документацию модуля.
    pub(crate) fn camera_on_pause(self) -> CameraOnPause {
        match self {
            PauseCause::OwnSafPicker { .. } | PauseCause::LeftForeground => CameraOnPause::Release,
        }
    }
}

/// Где видеозапись после просьбы остановиться.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordingSettle {
    /// Записи нет или файл уже дописан: камеру можно отпускать.
    Settled,
    /// Рекордер ещё пишет или дописывает файл: камеру держим до конца или до срока.
    Finalizing,
}

impl RecordingSettle {
    /// Состояние записи службы → можно ли отпускать камеру.
    ///
    /// Всё, кроме `Idle`, значит «файл ещё пишется»: `Recording`/`Paused` — просьба остановиться ещё не исполнена,
    /// `Stopping` — идёт финализация. `Failed` служба наружу не публикует (сбой сразу сворачивается в `Idle`),
    /// но если он встретится, файл уже не дописывается — ждать нечего.
    pub(crate) fn of_recording_state(state: &RecordingState) -> Self {
        match state {
            RecordingState::Idle | RecordingState::Failed(_) => Self::Settled,
            RecordingState::Recording | RecordingState::Paused | RecordingState::Stopping => Self::Finalizing,
        }
    }
}

/// Источник состояния видеозаписи для порядка паузы (в продукте — служба видеозаписи экрана камеры).
pub(crate) trait RecordingStateSource {
    /// Последнее опубликованное состояние записи.
    fn recording_state(&self) -> RecordingState;
    /// Держит ли служба камеру под взводом превью видео (D1, P2): камера под видео (4:3, частота, OIS, 3A)
    /// должна вернуться к базе ДО того, как её отпустят, иначе возврат уйдёт уже закрытому устройству.
    fn video_preview_hold(&self) -> PreviewHold;
    /// Собственный сигнал прерывания службы видеозаписи: запасной путь просьбы остановиться, когда у маршрутизатора
    /// своего сигнала нет. Без него запись под паузой тихо жила бы до конца льготного срока, а камеру отпустили бы
    /// из-под неё.
    fn own_stop_signal(&self) -> VideoInterruptSignal;
}

/// Порт записи для паузы: просьба остановиться — сигналом прерывания (`A2`), состояние — у службы видеозаписи.
pub(crate) struct ServiceRecordingPause<'source> {
    /// Сигнал аварийного сохранения маршрутизатора; `None` — своего сигнала нет, тогда просьба идёт сигналом самой
    /// службы ([`RecordingStateSource::own_stop_signal`]): запись всё равно останавливается через службу.
    pub(crate) signal: Option<&'source VideoInterruptSignal>,
    /// Откуда узнать, дописан ли файл.
    pub(crate) state: &'source dyn RecordingStateSource,
}

impl RecordingPausePort for ServiceRecordingPause<'_> {
    fn request_stop_for_pause(&self) {
        match self.signal {
            Some(signal) => signal.request_stop(VideoStopReason::LifecycleInterrupted),
            None => self
                .state
                .own_stop_signal()
                .request_stop(VideoStopReason::LifecycleInterrupted),
        }
    }

    fn settle(&self) -> RecordingSettle {
        // Порядок «стоп записи → снятие взвода → камера»: служба снимает взвод в фоне сама после стопа.
        match (
            RecordingSettle::of_recording_state(&self.state.recording_state()),
            self.state.video_preview_hold(),
        ) {
            (RecordingSettle::Settled, PreviewHold::Released) => RecordingSettle::Settled,
            (RecordingSettle::Settled, PreviewHold::Held) | (RecordingSettle::Finalizing, _) => {
                RecordingSettle::Finalizing
            }
        }
    }
}

/// Порт видеозаписи для паузы приложения.
pub(crate) trait RecordingPausePort {
    /// Просит активную запись остановиться и дописать файл (причина — уход с переднего плана).
    fn request_stop_for_pause(&self);
    /// Где запись сейчас.
    fn settle(&self) -> RecordingSettle;
}

/// Порт движка камеры для паузы приложения.
pub(crate) trait CameraPausePort {
    /// Отпускает камеру в фон (политика жизненного цикла может оставить её открытой — это решает сервис камеры).
    fn release_for_pause(&self) -> CameraDispatch;
}

/// Настройки порядка паузы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PauseSequenceConfig {
    /// Сколько ждать финализации записи, прежде чем отпустить камеру всё равно. Должно покрывать худший случай
    /// остановки службы видеозаписи: отцепка рендера (до 3 с) + финализация контейнера
    /// (`VideoControlTiming::stop_finalize_timeout`, 3 с) + снятие взвода превью (подтверждение рендера до 2 с,
    /// ожидание фазы `Disarmed` до 2,5 с и возврат режима камеры до 3 с, `ArmingTiming`) — иначе камера закроется
    /// раньше, чем служба сама сдастся.
    pub recording_finalize_grace: Duration,
}

impl Default for PauseSequenceConfig {
    fn default() -> Self {
        Self {
            // 3 с отцепки рендера + 3 с финализации (`VideoControlTiming`) + 2 с подтверждения снятия взвода + 2,5 с
            // ожидания фазы `Disarmed` + 3 с возврата режима камеры (`ArmingTiming`) + 1 с на публикацию итога
            // службой (с запасом до 15 с).
            recording_finalize_grace: Duration::from_secs(15),
        }
    }
}

/// Итог обработки паузы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PauseStep {
    /// Камера отпущена сразу (запись не шла или уже дописана).
    CameraReleased(CameraDispatch),
    /// Запись дописывается: камера будет отпущена по её окончании или по сроку ([`PauseSequencer::on_tick`]).
    ReleaseDeferredUntilRecordingSettles,
}

/// Почему отложенный выпуск камеры состоялся.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeferredRelease {
    /// Запись дописана — штатно.
    RecordingSettled(CameraDispatch),
    /// Срок вышел, а запись всё дописывается: камера отпущена всё равно (держать её в фоне нельзя).
    GraceExpired(CameraDispatch),
}

/// Счётчики порядка паузы (накопительные за процесс).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PauseSequenceCounters {
    pub pauses_own_picker: u64,
    pub pauses_left_foreground: u64,
    pub released_immediately: u64,
    pub released_after_recording_settled: u64,
    pub released_by_grace_expiry: u64,
    /// Приложение вернулось раньше, чем запись дописалась: камеру так и не отпускали.
    pub deferred_release_cancelled_by_resume: u64,
}

#[derive(Debug, Clone, Copy)]
struct PendingRelease {
    cause: PauseCause,
    deadline: Instant,
}

/// Владелец порядка «сначала запись, потом камера» и отложенного выпуска камеры.
#[derive(Debug, Default)]
pub(crate) struct PauseSequencer {
    config: PauseSequenceConfig,
    pending: Option<PendingRelease>,
    counters: PauseSequenceCounters,
}

impl PauseSequencer {
    pub(crate) fn new(config: PauseSequenceConfig) -> Self {
        Self {
            config,
            pending: None,
            counters: PauseSequenceCounters::default(),
        }
    }

    pub(crate) fn counters(&self) -> PauseSequenceCounters {
        self.counters
    }

    /// Activity ушла с переднего плана: запись просится остановиться **до** любых действий с камерой.
    pub(crate) fn on_paused(
        &mut self,
        cause: PauseCause,
        now: Instant,
        recording: &dyn RecordingPausePort,
        camera: &dyn CameraPausePort,
    ) -> PauseStep {
        match cause {
            PauseCause::OwnSafPicker { .. } => self.counters.pauses_own_picker += 1,
            PauseCause::LeftForeground => self.counters.pauses_left_foreground += 1,
        }
        // Сначала запись: просьба остановиться уходит раньше любой команды камере.
        recording.request_stop_for_pause();
        // Неопровержимый разбор: появись у решения другой путь, компилятор заставит обработать его здесь.
        let CameraOnPause::Release = cause.camera_on_pause();
        match recording.settle() {
            RecordingSettle::Settled => {
                self.counters.released_immediately += 1;
                // Камера отпущена сейчас: отложенный выпуск от прошлой паузы больше не нужен, иначе следующий тик
                // отпустил бы её второй раз и посчитал выпуск дважды.
                self.pending = None;
                PauseStep::CameraReleased(camera.release_for_pause())
            }
            RecordingSettle::Finalizing => {
                tracing::info!(target: LOG_TARGET, ?cause, "запись дописывается: камера отпустится после финализации");
                // Повторная пауза срок не продлевает: льготный срок отсчитан от ПЕРВОЙ паузы, пока запись дописывается.
                let deadline = self
                    .pending
                    .map_or(now + self.config.recording_finalize_grace, |earlier| earlier.deadline);
                self.pending = Some(PendingRelease { cause, deadline });
                PauseStep::ReleaseDeferredUntilRecordingSettles
            }
        }
    }

    /// Тик маршрутизатора: отпускает отложенную камеру, когда запись дописана или вышел срок.
    pub(crate) fn on_tick(
        &mut self,
        now: Instant,
        recording: &dyn RecordingPausePort,
        camera: &dyn CameraPausePort,
    ) -> Option<DeferredRelease> {
        let pending = self.pending?;
        let release = match recording.settle() {
            RecordingSettle::Settled => {
                self.counters.released_after_recording_settled += 1;
                DeferredRelease::RecordingSettled(camera.release_for_pause())
            }
            RecordingSettle::Finalizing if now >= pending.deadline => {
                self.counters.released_by_grace_expiry += 1;
                tracing::warn!(target: LOG_TARGET, cause = ?pending.cause, "запись не дописалась за срок: камера отпущена всё равно");
                DeferredRelease::GraceExpired(camera.release_for_pause())
            }
            RecordingSettle::Finalizing => return None,
        };
        self.pending = None;
        Some(release)
    }

    /// Activity вернулась. Если камеру ещё не отпустили (ждали запись), отпускать уже не нужно.
    /// Возвращает, был ли отменён отложенный выпуск.
    pub(crate) fn on_resumed(&mut self) -> ResumeAfterPause {
        match self.pending.take() {
            Some(_) => {
                self.counters.deferred_release_cancelled_by_resume += 1;
                ResumeAfterPause::DeferredReleaseCancelled
            }
            None => ResumeAfterPause::NothingPending,
        }
    }
}

/// Что изменило возвращение Activity в порядке паузы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResumeAfterPause {
    /// Отложенного выпуска не было.
    NothingPending,
    /// Камера ждала финализации записи и так и не была отпущена.
    DeferredReleaseCancelled,
}

#[cfg(test)]
#[path = "event_router_pause_tests.rs"]
mod tests;
