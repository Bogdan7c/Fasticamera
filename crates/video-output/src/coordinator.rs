//! Машина состояний координатора видеозаписи [`VideoRecordingCoordinator`].
//!
//! Отвечает за жизненный цикл `Idle → Starting → Recording ↔ Paused → Finalizing → Saved |
//! SavedWithReason | Failed`, гарантирует закрытие контейнера (`moov`) при сбоях/перегреве/
//! вытеснении и держит [`LifecycleGuardPort`] активным ровно до конца финализации.

use std::sync::Arc;
use std::time::Duration;

use shell_contract::clock::BoottimeNanos;
use shell_contract::surface::NativeSurface;
use shell_contract::thermal::ThermalStatus;
use shell_contract::time_source::SharedTimeSource;
use thiserror::Error;
use video_contract::{
    LowSpaceWarningThreshold, Mp4MuxerBackend, RecordingSpaceEstimate, RecordingState, ResolvedVideoProfile,
    SpaceStatus, StorageDestination, VideoRecordingTelemetry, VideoStopReason,
};

use crate::ports::{
    ActiveVideoEncoder, AudioGuardMode, EncoderHealth, EncoderPauseState, LifecycleGuardPort, StoragePortError,
    VideoEncoderPort, VideoEncoderPortError, VideoSessionOpenRequest,
};
use crate::storage::{RecordingSpaceBudget, StartRejected};
use crate::storage_preflight::{StoragePreflightSnapshot, StorageRefusal, evaluate_storage};
use crate::timeline::{PauseTimeline, TimelineError};

const SPACE_POLL_INTERVAL_NS: i64 = 1_000_000_000;

/// Метаданные успешно сохранённой видеозаписи.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedRecording {
    /// URI в MediaStore (если публикация прошла в галерею).
    pub media_uri: Option<String>,
    /// Прямой путь файла (если писалось в путь на ФС).
    pub file_path: Option<String>,
    /// Итоговая телеметрия записи.
    pub telemetry: VideoRecordingTelemetry,
}

/// Явная фаза машины состояний координатора.
#[derive(Debug, Clone, PartialEq)]
pub enum CoordinatorPhase {
    /// Запись не активна.
    Idle,
    /// Идёт запуск кодера и сервиса живучести.
    Starting,
    /// Активная запись кадров.
    Recording,
    /// Запись на паузе (`Pause / Resume`): видоискатель жив, кодер не получает кадры.
    Paused,
    /// Идёт финализация контейнера (`moov`/закрытие файла).
    Finalizing,
    /// Запись штатно сохранена пользователем.
    Saved(SavedRecording),
    /// Запись прервана по внешней причине (`VD2`, `A2`, нехватка места), но файл сохранён.
    SavedWithReason {
        saved: SavedRecording,
        reason: VideoStopReason,
    },
    /// Запись не удалась или контейнер не был финализирован.
    Failed(VideoStopReason),
}

/// Указание потоку рендера при паузе/возобновлении.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderPauseDirective {
    /// Поставить приёмник кодера на паузу.
    Pause,
    /// Возобновить приёмник кодера со сдвигом `paused_offset_ns`.
    Resume { paused_offset_ns: i64 },
}

/// Результат вызова `pause()` или `resume()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PauseOutcome {
    /// Указание для потока рендера.
    pub render: RenderPauseDirective,
    /// Суммарное накопленное смещение пауз в микросекундах (для аудио/таймера).
    pub total_paused_offset_us: u64,
}

/// Что должен сделать владелец конвейера на очередном тике опроса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinatorAction {
    /// Продолжать запись в обычном режиме.
    Continue,
    /// Нужно немедленно отцепить приёмник рендера и вызвать `finalize_after_render_detach`.
    NeedFinalize(VideoStopReason),
}

/// Ошибка команды координатору.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoordinatorError {
    /// Запись уже идёт или ещё не сброшена.
    #[error("координатор не находится в состоянии Idle")]
    NotIdle,
    /// Действие недопустимо в текущей фазе.
    #[error("недопустимое состояние координатора: {0}")]
    InvalidPhase(&'static str),
    /// Свободного места ≤ порога резерва — старт запрещён (`A4` / `A1` сессии `05`).
    #[error("недостаточно свободного места для старта записи (≤ порога резерва)")]
    InsufficientStorageSpace,
    /// Цель сохранения отклонена при префлайт-проверке (`VD15`).
    #[error(transparent)]
    StartRejected(#[from] StartRejected),
    /// Ошибка проверки временной шкалы.
    #[error(transparent)]
    Timeline(#[from] TimelineError),
    /// Ошибка порта хранилища (например, отключённый USB OTG).
    #[error(transparent)]
    Storage(#[from] StoragePortError),
    /// Ошибка запуска кодера.
    #[error(transparent)]
    Encoder(#[from] VideoEncoderPortError),
}

/// Координатор жизненного цикла видеозаписи.
pub struct VideoRecordingCoordinator {
    encoder_port: Arc<dyn VideoEncoderPort>,
    /// Часы приложения: шкала `BOOTTIME` для пауз, длительности записи и темпа опроса свободного места.
    time: SharedTimeSource,
    lifecycle_guard: Arc<dyn LifecycleGuardPort>,
    phase: CoordinatorPhase,
    timeline: PauseTimeline,
    telemetry: VideoRecordingTelemetry,
    warning_threshold: LowSpaceWarningThreshold,
    space_status: SpaceStatus,
    space_budget: Option<RecordingSpaceBudget>,
    last_space_poll_ns: Option<i64>,
    active_destination: Option<StorageDestination>,
    active_encoder: Option<Box<dyn ActiveVideoEncoder>>,
    guard_active: bool,
}

impl VideoRecordingCoordinator {
    /// Создаёт координатор в состоянии [`CoordinatorPhase::Idle`].
    pub fn new(
        encoder_port: Arc<dyn VideoEncoderPort>,
        time: SharedTimeSource,
        lifecycle_guard: Arc<dyn LifecycleGuardPort>,
    ) -> Self {
        Self {
            encoder_port,
            time,
            lifecycle_guard,
            phase: CoordinatorPhase::Idle,
            timeline: PauseTimeline::new(),
            telemetry: VideoRecordingTelemetry::default(),
            warning_threshold: LowSpaceWarningThreshold::default(),
            space_status: SpaceStatus::Ok,
            space_budget: None,
            last_space_poll_ns: None,
            active_destination: None,
            active_encoder: None,
            guard_active: false,
        }
    }

    /// Момент «сейчас» на шкале `BOOTTIME`. Часы не прочитались — ноль, как было всегда: запись не падает, а
    /// временная шкала сама отвергает «часы назад»; сбой виден в логе.
    fn now_boottime(&self) -> BoottimeNanos {
        self.time.boottime().unwrap_or_else(|error| {
            tracing::error!(%error, "часы CLOCK_BOOTTIME не прочитаны: время записи нулевое");
            BoottimeNanos::from_nanos(0)
        })
    }

    /// Текущая фаза координатора.
    pub fn phase(&self) -> &CoordinatorPhase {
        &self.phase
    }

    /// Контрактное состояние записи (для UI и настроек).
    pub fn recording_state(&self) -> RecordingState {
        match &self.phase {
            CoordinatorPhase::Idle | CoordinatorPhase::Saved(_) | CoordinatorPhase::SavedWithReason { .. } => {
                RecordingState::Idle
            }
            CoordinatorPhase::Starting | CoordinatorPhase::Recording => RecordingState::Recording,
            CoordinatorPhase::Paused => RecordingState::Paused,
            CoordinatorPhase::Finalizing => RecordingState::Stopping,
            CoordinatorPhase::Failed(reason) => RecordingState::Failed(reason.clone()),
        }
    }

    /// Текущая телеметрия записи.
    pub fn telemetry(&self) -> VideoRecordingTelemetry {
        let mut snapshot = self.telemetry;
        if matches!(self.phase, CoordinatorPhase::Recording | CoordinatorPhase::Paused) {
            snapshot.recorded_duration_us = self.timeline.active_duration_us(self.now_boottime());
        }
        snapshot
    }

    /// Последний статус свободного места.
    pub const fn space_status(&self) -> SpaceStatus {
        self.space_status
    }

    /// Живая оценка остатка места и оставшегося времени записи в секундах (`VD15`).
    pub fn space_estimate(&self) -> Option<RecordingSpaceEstimate> {
        self.space_budget.as_ref().map(RecordingSpaceBudget::current_estimate)
    }

    /// Ссылка на временную шкалу пауз.
    pub const fn timeline(&self) -> &PauseTimeline {
        &self.timeline
    }

    /// Сбрасывает завершённое состояние (`Saved*` / `Failed`) обратно в `Idle` перед новой записью.
    pub fn reset_to_idle(&mut self) -> Result<(), CoordinatorError> {
        match self.phase {
            CoordinatorPhase::Idle
            | CoordinatorPhase::Saved(_)
            | CoordinatorPhase::SavedWithReason { .. }
            | CoordinatorPhase::Failed(_) => {
                self.phase = CoordinatorPhase::Idle;
                self.telemetry = VideoRecordingTelemetry::default();
                self.timeline = PauseTimeline::new();
                self.active_destination = None;
                self.space_status = SpaceStatus::Ok;
                self.space_budget = None;
                self.last_space_poll_ns = None;
                Ok(())
            }
            CoordinatorPhase::Starting
            | CoordinatorPhase::Recording
            | CoordinatorPhase::Paused
            | CoordinatorPhase::Finalizing => Err(CoordinatorError::InvalidPhase("запись ещё активна")),
        }
    }

    /// Запускает запись: проверяет место и доступность носителя, включает охранник живучести и открывает кодер.
    ///
    /// Использует системный `MediaMuxer` по умолчанию для `.mp4` (`A3` сессии `05`).
    pub fn start(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        orientation_hint_degrees: u16,
        audio_config: video_contract::AudioRecordingConfig,
    ) -> Result<NativeSurface, CoordinatorError> {
        self.start_with_mp4_muxer(
            profile,
            destination,
            warning_threshold,
            orientation_hint_degrees,
            audio_config,
            Mp4MuxerBackend::SystemMediaMuxer,
        )
    }

    /// Запускает запись с явным выбором муксера для `.mp4` (`VD22`).
    pub fn start_with_mp4_muxer(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        orientation_hint_degrees: u16,
        audio_config: video_contract::AudioRecordingConfig,
        mp4_muxer: Mp4MuxerBackend,
    ) -> Result<NativeSurface, CoordinatorError> {
        let budget = self.preflight_start(profile, &destination, warning_threshold, &audio_config)?;
        self.start_preflighted(
            profile,
            destination,
            orientation_hint_degrees,
            audio_config,
            mp4_muxer,
            budget,
        )
    }

    /// Немутирующая фоновая проверка носителя и свободного места (только показ, без смены фазы).
    ///
    /// Решение то же, что у [`Self::preflight_start`] ([`evaluate_storage`]); фаза координатора не меняется.
    pub fn preflight_storage_readonly(
        &self,
        profile: &ResolvedVideoProfile,
        destination: &StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        audio_config: &video_contract::AudioRecordingConfig,
    ) -> StoragePreflightSnapshot {
        let evaluation = evaluate_storage(
            self.encoder_port.as_ref(),
            profile,
            destination,
            warning_threshold,
            audio_config,
        );
        StoragePreflightSnapshot::from_evaluation(destination, evaluation)
    }

    /// Проверяет носитель, разрешение SAF/USB OTG и резерв места (`A1`/`VD15`) до звука старта и открытия кодера.
    ///
    /// При отказе переводит координатор в `Failed` с точной причиной; при успехе оставляет фазу `Idle`.
    pub fn preflight_start(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: &StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        audio_config: &video_contract::AudioRecordingConfig,
    ) -> Result<RecordingSpaceBudget, CoordinatorError> {
        if !matches!(self.phase, CoordinatorPhase::Idle) {
            return Err(CoordinatorError::NotIdle);
        }
        // Инвариант VD15 + A1: тот же вердикт, что у фоновой проверки, ДО звука старта и кодера/камеры.
        let evaluation = evaluate_storage(
            self.encoder_port.as_ref(),
            profile,
            destination,
            warning_threshold,
            audio_config,
        );
        match evaluation {
            Ok(grant) => {
                self.warning_threshold = warning_threshold;
                self.space_status = grant.budget.current_estimate().status;
                Ok(grant.budget)
            }
            Err(refusal) => {
                let (reason, error) = commit_failure_for(refusal);
                if matches!(error, CoordinatorError::InsufficientStorageSpace) {
                    self.warning_threshold = warning_threshold;
                    self.space_status = SpaceStatus::BelowHardStop;
                }
                self.phase = CoordinatorPhase::Failed(reason);
                Err(error)
            }
        }
    }

    /// Открывает охранник живучести и кодер после успешного [`Self::preflight_start`].
    pub fn start_preflighted(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: StorageDestination,
        orientation_hint_degrees: u16,
        audio_config: video_contract::AudioRecordingConfig,
        mp4_muxer: Mp4MuxerBackend,
        budget: RecordingSpaceBudget,
    ) -> Result<NativeSurface, CoordinatorError> {
        if !matches!(self.phase, CoordinatorPhase::Idle) {
            return Err(CoordinatorError::NotIdle);
        }

        self.phase = CoordinatorPhase::Starting;
        let audio_guard = if profile.records_audio {
            AudioGuardMode::WithMicrophone
        } else {
            AudioGuardMode::CameraOnly
        };
        self.lifecycle_guard.begin_recording_guard(audio_guard);
        self.guard_active = true;

        let request = VideoSessionOpenRequest {
            resolution: profile.resolution,
            output_fps: profile.output_fps,
            codec: profile.codec,
            color: profile.color,
            bitrate_bps: profile.bitrate_kbps.as_bps(),
            i_frame_interval_s: 1,
            orientation_hint_degrees,
            records_audio: profile.records_audio,
            audio: audio_config,
            destination: destination.clone(),
            container: profile.container,
            mp4_muxer,
        };

        let mut encoder = match self.encoder_port.open(&request) {
            Ok(enc) => enc,
            Err(err) => {
                self.release_guard_if_active();
                let reason = match &err {
                    VideoEncoderPortError::UsbDisconnected => VideoStopReason::UsbOtgDisconnected,
                    _ => VideoStopReason::EncoderOrMuxerError {
                        detail: err.to_string(),
                    },
                };
                self.phase = CoordinatorPhase::Failed(reason);
                return Err(CoordinatorError::Encoder(err));
            }
        };

        let Some(surface) = encoder.take_input_surface() else {
            encoder.abort();
            self.release_guard_if_active();
            let err = VideoEncoderPortError::StartFailed {
                reason: "кодер не отдал входную поверхность".to_owned(),
            };
            self.phase = CoordinatorPhase::Failed(VideoStopReason::EncoderOrMuxerError {
                detail: err.to_string(),
            });
            return Err(CoordinatorError::Encoder(err));
        };

        let now = self.now_boottime();
        self.timeline.start(now);
        self.telemetry = VideoRecordingTelemetry {
            container: profile.container,
            ..VideoRecordingTelemetry::default()
        };
        self.space_budget = Some(budget);
        self.last_space_poll_ns = Some(now.as_nanos());
        self.active_destination = Some(destination);
        self.active_encoder = Some(encoder);
        self.phase = CoordinatorPhase::Recording;
        Ok(surface)
    }

    /// Ставит запись на паузу.
    pub fn pause(&mut self) -> Result<PauseOutcome, CoordinatorError> {
        if !matches!(self.phase, CoordinatorPhase::Recording) {
            return Err(CoordinatorError::InvalidPhase(
                "пауза возможна только во время Recording",
            ));
        }
        let now = self.now_boottime();
        self.timeline.pause(now)?;
        if let Some(encoder) = self.active_encoder.as_mut() {
            encoder.set_paused(EncoderPauseState::Paused);
        }
        self.phase = CoordinatorPhase::Paused;
        Ok(PauseOutcome {
            render: RenderPauseDirective::Pause,
            total_paused_offset_us: (self.timeline.total_paused_offset_ns().max(0) as u64) / 1_000,
        })
    }

    /// Возобновляет запись после паузы с непрерывным PTS.
    pub fn resume(&mut self) -> Result<PauseOutcome, CoordinatorError> {
        if !matches!(self.phase, CoordinatorPhase::Paused) {
            return Err(CoordinatorError::InvalidPhase(
                "возобновление возможно только из состояния Paused",
            ));
        }
        let now = self.now_boottime();
        let total_paused_offset_ns = self.timeline.resume(now)?;
        if let Some(encoder) = self.active_encoder.as_mut() {
            encoder.set_paused(EncoderPauseState::Recording { total_paused_offset_ns });
        }
        self.phase = CoordinatorPhase::Recording;
        Ok(PauseOutcome {
            render: RenderPauseDirective::Resume {
                paused_offset_ns: total_paused_offset_ns,
            },
            total_paused_offset_us: (total_paused_offset_ns.max(0) as u64) / 1_000,
        })
    }

    /// Обновляет счётчики кадров и потерь со стороны рендера.
    pub fn note_render_stats(
        &mut self,
        encoded_video_frames: u64,
        camera_lost_frames: u64,
        encoder_busy_drops: u64,
        cpu_video_frame_copies: u64,
    ) {
        self.telemetry.encoded_video_frames = encoded_video_frames;
        self.telemetry.camera_lost_frames = camera_lost_frames;
        self.telemetry.encoder_busy_drops = encoder_busy_drops;
        self.telemetry.cpu_video_frame_copies = cpu_video_frame_copies;
    }

    /// Фиксирует число дублей кадров фронтальной камеры в файле `50/60 fps` (D1: каждый кадр дважды).
    pub fn note_front_doubled_frames(&mut self, front_doubled_frames: u64) {
        self.telemetry.front_doubled_frames = front_doubled_frames;
    }

    /// Периодический опрос здоровья кодера, свободного места и теплового статуса (`VD2`).
    pub fn poll_tick(&mut self, thermal: ThermalStatus) -> CoordinatorAction {
        if !matches!(self.phase, CoordinatorPhase::Recording | CoordinatorPhase::Paused) {
            return CoordinatorAction::Continue;
        }
        if thermal >= ThermalStatus::Critical {
            return CoordinatorAction::NeedFinalize(VideoStopReason::ThermalCriticalFinalized);
        }
        let mut bytes_written = self.telemetry.bytes_written;
        if let Some(encoder) = self.active_encoder.as_ref() {
            match encoder.poll_health() {
                EncoderHealth::Running => {}
                EncoderHealth::Failed { detail } => {
                    return CoordinatorAction::NeedFinalize(VideoStopReason::EncoderOrMuxerError { detail });
                }
                EncoderHealth::UsbDisconnected => {
                    return CoordinatorAction::NeedFinalize(VideoStopReason::UsbOtgDisconnected);
                }
            }
            bytes_written = bytes_written.max(encoder.bytes_written());
            self.telemetry.bytes_written = bytes_written;
        }

        let now_ns = self.now_boottime().as_nanos();
        let should_poll_os = self
            .last_space_poll_ns
            .is_none_or(|prev| now_ns.saturating_sub(prev) >= SPACE_POLL_INTERVAL_NS);

        if should_poll_os && let Some(destination) = self.active_destination.as_ref() {
            self.last_space_poll_ns = Some(now_ns);
            match self.encoder_port.available_space_bytes(destination) {
                Ok(free_bytes) => {
                    if let Some(budget) = self.space_budget.as_mut() {
                        let estimate = budget.update_from_free_bytes(free_bytes, bytes_written);
                        self.space_status = estimate.status;
                        if estimate.status == SpaceStatus::BelowHardStop {
                            return CoordinatorAction::NeedFinalize(VideoStopReason::StorageFullHardStop);
                        }
                    }
                }
                Err(StoragePortError::UsbDisconnected) => {
                    return CoordinatorAction::NeedFinalize(VideoStopReason::UsbOtgDisconnected);
                }
                Err(StoragePortError::CustomFolderUnavailable { reason }) => {
                    return CoordinatorAction::NeedFinalize(VideoStopReason::EncoderOrMuxerError { detail: reason });
                }
                Err(StoragePortError::Unavailable { .. }) => {}
            }
        } else if let Some(budget) = self.space_budget.as_mut() {
            let estimate = budget.update_from_written_delta(bytes_written);
            self.space_status = estimate.status;
            if estimate.status == SpaceStatus::BelowHardStop {
                return CoordinatorAction::NeedFinalize(VideoStopReason::StorageFullHardStop);
            }
        }
        CoordinatorAction::Continue
    }

    /// Финализирует контейнер строго ПОСЛЕ того, как поток рендера отцепил swapchain кодера (`Detach`).
    ///
    /// Гарантирует запись `moov` при `UserStopped`, `LifecycleInterrupted` (`A2`),
    /// `ThermalCriticalFinalized` (`VD2`) и `StorageFullHardStop`. Охранник живучести (`ForegroundService`)
    /// снимается строго ПОСЛЕ завершения `finish()`.
    pub fn finalize_after_render_detach(
        &mut self,
        reason: VideoStopReason,
        timeout: Duration,
    ) -> Result<&CoordinatorPhase, CoordinatorError> {
        let Some(encoder) = self.active_encoder.take() else {
            self.release_guard_if_active();
            return Err(CoordinatorError::InvalidPhase("нет активного кодера для финализации"));
        };
        self.phase = CoordinatorPhase::Finalizing;
        let duration_us = self.timeline.active_duration_us(self.now_boottime());
        let finish_result = encoder.finish(timeout);
        // Охранник живучести снимается строго ПОСЛЕ финализации файла!
        self.release_guard_if_active();
        self.active_destination = None;
        self.space_budget = None;
        self.last_space_poll_ns = None;

        match finish_result {
            Ok(stats) => {
                self.telemetry.recorded_duration_us = duration_us;
                self.telemetry.encoded_video_frames =
                    self.telemetry.encoded_video_frames.max(stats.encoded_video_frames);
                self.telemetry.bytes_written = stats.file_size_bytes;
                if !stats.container_finalized {
                    self.phase = CoordinatorPhase::Failed(VideoStopReason::EncoderOrMuxerError {
                        detail: "контейнер не финализировал moov".to_owned(),
                    });
                    return Ok(&self.phase);
                }
                let saved = SavedRecording {
                    media_uri: stats.media_uri,
                    file_path: stats.file_path,
                    telemetry: self.telemetry,
                };
                self.phase = match reason {
                    VideoStopReason::UserStopped => CoordinatorPhase::Saved(saved),
                    other_reason => CoordinatorPhase::SavedWithReason {
                        saved,
                        reason: other_reason,
                    },
                };
            }
            Err(err) => {
                let fail_reason = match err {
                    VideoEncoderPortError::UsbDisconnected => VideoStopReason::UsbOtgDisconnected,
                    other => VideoStopReason::EncoderOrMuxerError {
                        detail: other.to_string(),
                    },
                };
                self.phase = CoordinatorPhase::Failed(fail_reason);
            }
        }
        Ok(&self.phase)
    }

    fn release_guard_if_active(&mut self) {
        if self.guard_active {
            self.lifecycle_guard.end_recording_guard();
            self.guard_active = false;
        }
    }
}

impl Drop for VideoRecordingCoordinator {
    fn drop(&mut self) {
        if let Some(encoder) = self.active_encoder.take() {
            encoder.abort();
        }
        self.release_guard_if_active();
    }
}

/// Как отказ проверки носителя фиксируется при настоящем старте: причина фазы `Failed` и ошибка команды.
///
/// Соответствие прежнее (сценарии и тесты опираются на него): USB → `UsbOtgDisconnected`, папка →
/// `StartRejected::CustomFolderUnavailable`, порог автостопа → `InsufficientStorageSpace`.
fn commit_failure_for(refusal: StorageRefusal) -> (VideoStopReason, CoordinatorError) {
    match refusal {
        StorageRefusal::UsbDriveUnavailable { .. } => (
            VideoStopReason::UsbOtgDisconnected,
            CoordinatorError::Storage(StoragePortError::UsbDisconnected),
        ),
        StorageRefusal::FolderUnavailable { reason } => (
            VideoStopReason::EncoderOrMuxerError { detail: reason.clone() },
            CoordinatorError::StartRejected(StartRejected::CustomFolderUnavailable { reason }),
        ),
        StorageRefusal::BelowHardStop { .. } => (
            VideoStopReason::StorageFullHardStop,
            CoordinatorError::InsufficientStorageSpace,
        ),
        StorageRefusal::CheckFailed { reason } => {
            let error = StoragePortError::Unavailable { reason };
            (
                VideoStopReason::EncoderOrMuxerError {
                    detail: error.to_string(),
                },
                CoordinatorError::Storage(error),
            )
        }
    }
}
