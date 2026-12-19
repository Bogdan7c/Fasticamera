//! Желаемое состояние и команды: валидация, итог команды и побочные действия.
//!
//! Команда сначала решается чисто ([`CameraEngine::decide_command`]): меняет **только**
//! [`Desired`] (и ничего в железе), возвращает явный итог. Итог публикуется событием
//! `CommandHandled` **до** любых действий с бэкендом, и только потом
//! ([`CameraEngine::apply_command_effects`]) движок доводит реальное состояние до желаемого.
//! Поэтому паника в бэкенде не оставляет команду без ответа.

use std::sync::Arc;
use std::time::Instant;

use camera_contract::capabilities::CameraDescriptor;
use camera_contract::control::CaptureIntent;
use camera_contract::ids::{CameraId, CameraTarget, LensFacing, LensRole};
use camera_contract::stream::StreamMode;
use camera_contract::three_a::AeAfLock;

use super::CameraEngine;
use super::lens_switch::RetargetCause;
use crate::backend::UnsupportedStream;
use crate::command::{CameraCommand, CommandId, CommandOutcome, InvalidStateReason, UnsupportedCommand};
use crate::state::{CameraError, CameraState, ClosedReason, FatalCause};
use crate::status::AppPresence;
use crate::three_a_control::ThreeAIntent;

/// Желаемое состояние: что хочет продукт, независимо от того, получилось ли это пока.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Desired {
    pub(crate) target: Option<CameraTarget>,
    pub(crate) mode: Option<StreamMode>,
    pub(crate) streaming: Option<CaptureIntent>,
    /// Намерение автоматики 3A: точка, блокировка, профиль, ручные параметры.
    pub(crate) three_a: ThreeAIntent,
}

impl CameraEngine {
    /// ID желаемой камеры по каталогу.
    pub(super) fn desired_camera_id(&self) -> Option<CameraId> {
        let target = self.desired.target.as_ref()?;
        self.catalog
            .resolve(target)
            .ok()
            .map(|descriptor| descriptor.id.clone())
    }

    /// Направление желаемой камеры по каталогу.
    pub(super) fn desired_camera_facing(&self) -> Option<LensFacing> {
        let camera = self.desired_camera_id()?;
        self.catalog
            .camera(&camera)
            .map(|descriptor| descriptor.capabilities.facing)
    }

    /// Фатальная ошибка, из которой `EnterForeground` даёт свежую попытку.
    fn fatal_is_retryable_on_foreground(&self) -> bool {
        matches!(
            &self.state,
            CameraState::Error {
                error: CameraError::Fatal {
                    cause: FatalCause::RecoveryExhausted { .. } | FatalCause::CatalogUnavailable { .. }
                }
            }
        )
    }

    /// Решить команду: поменять желаемое (если можно) и вернуть итог.
    pub(super) fn decide_command(&mut self, id: CommandId, command: &CameraCommand, now: Instant) -> CommandOutcome {
        if self.poisoned {
            return CommandOutcome::InvalidState(InvalidStateReason::EngineFailed);
        }
        if self.is_fatal() && !self.fatal_allows(command) {
            return CommandOutcome::InvalidState(InvalidStateReason::EngineFailed);
        }
        match command {
            CameraCommand::Open { target } => self.decide_open(target, now),
            CameraCommand::Configure { mode } => self.decide_configure(*mode),
            CameraCommand::StartStreaming { intent } => self.decide_start_streaming(*intent),
            CameraCommand::StopStreaming => self.decide_stop_streaming(),
            CameraCommand::SwitchTo { role } => self.decide_switch_to(*role, RetargetCause::Command, now),
            CameraCommand::ApplyControls { controls } => self.decide_apply_controls(*controls),
            CameraCommand::AdjustExposure { adjustment } => self.decide_adjust_exposure(*adjustment),
            CameraCommand::FocusAndExposeAt { point } => self.decide_point_of_interest(id, *point, AeAfLock::Unlocked),
            CameraCommand::LockFocusAndExposureAt { point } => {
                self.decide_point_of_interest(id, *point, AeAfLock::Locked)
            }
            CameraCommand::ResetPointOfInterest => self.decide_reset_point_of_interest(),
            CameraCommand::SetExposureBias { bias } => self.decide_set_exposure_bias(*bias),
            CameraCommand::SetThreeAProfile { profile } => self.decide_set_three_a_profile(*profile),
            CameraCommand::CaptureBracket { bracket } => self.decide_capture_bracket(id, bracket),
            CameraCommand::CaptureFlashStill { .. } => self.decide_capture_flash_still(),
            CameraCommand::SetWhite { setting, transition } => self.decide_set_white(*setting, *transition),
            CameraCommand::AdjustWhite { adjustment, transition } => self.decide_adjust_white(*adjustment, *transition),
            CameraCommand::TakeWhite { source, transition } => self.decide_take_white(id, *source, *transition, now),
            CameraCommand::SetWhiteResumeRule { rule } => self.decide_set_white_resume_rule(*rule),
            CameraCommand::FollowWhite { source } => self.decide_follow_white(*source),
            CameraCommand::SetWhiteFollowSpeed { speed } => self.decide_set_white_follow_speed(*speed),
            CameraCommand::SetWhiteFollowPause { pause } => self.decide_set_white_follow_pause(*pause),
            CameraCommand::SetStreamingPause { pause } => self.decide_set_streaming_pause(*pause),
            CameraCommand::SetFlickerProtection { setting } => self.decide_set_flicker_protection(*setting),
            CameraCommand::SetLowLightPriority { priority } => self.decide_set_low_light_priority(*priority),
            CameraCommand::SetPhotoAutoMaxShutter { max_shutter } => {
                self.decide_set_photo_auto_max_shutter(*max_shutter)
            }
            CameraCommand::SetExposurePause { pause } => self.decide_set_exposure_pause(*pause),
            CameraCommand::SetVideoAutoLowLightFps { setting } => self.decide_set_video_auto_low_light_fps(*setting),
            CameraCommand::SetVideoMotionShutterCap { cap } => self.decide_set_video_motion_shutter_cap(*cap),
            CameraCommand::SetVideoTorchMode { mode } => self.decide_set_video_torch_mode(*mode),
            CameraCommand::SetVideoRecordingActivity { activity } => {
                self.decide_set_video_recording_activity(*activity)
            }
            CameraCommand::SetOpticalStabilization { control } => self.decide_set_optical_stabilization(*control),
            CameraCommand::SetVideoLensLock { policy } => self.decide_set_video_lens_lock(*policy),
            CameraCommand::SetStandbyPolicy { policy } => self.decide_set_standby_policy(*policy),
            CameraCommand::SetDualCam { request } => self.decide_set_dual_cam(*request),
            CameraCommand::Close => self.decide_close(),
            CameraCommand::EnterBackground => self.decide_enter_background(),
            CameraCommand::EnterForeground => self.decide_enter_foreground(),
            CameraCommand::RestartStream => self.decide_restart_stream(),
        }
    }

    /// В `Fatal` исполняются команды выхода и отпускания, а также «уровневые» настройки.
    ///
    /// Настройки (пауза потока, защита от мерцания, правило и скорость белой, пауза слежения) живут вне
    /// `Desired`, не требуют камеры и по контракту работают «без потока и в фоне»: они лишь запоминаются и
    /// действуют со следующего запроса. Отказ в `Fatal` разводил бы выбор человека и движок: приложение
    /// считает принятую в очередь команду доставленной и после восстановления (`EnterForeground`) камера
    /// стартовала бы с прежним значением. `poisoned` по-прежнему отклоняет всё до этой проверки.
    fn fatal_allows(&self, command: &CameraCommand) -> bool {
        match command {
            CameraCommand::Close
            | CameraCommand::EnterBackground
            | CameraCommand::SetStreamingPause { .. }
            | CameraCommand::SetFlickerProtection { .. }
            | CameraCommand::SetLowLightPriority { .. }
            | CameraCommand::SetPhotoAutoMaxShutter { .. }
            | CameraCommand::SetExposurePause { .. }
            | CameraCommand::SetVideoAutoLowLightFps { .. }
            | CameraCommand::SetVideoMotionShutterCap { .. }
            | CameraCommand::SetVideoTorchMode { .. }
            | CameraCommand::SetVideoRecordingActivity { .. }
            | CameraCommand::SetOpticalStabilization { .. }
            | CameraCommand::SetVideoLensLock { .. }
            | CameraCommand::SetStandbyPolicy { .. }
            | CameraCommand::SetDualCam { .. }
            | CameraCommand::SetWhiteResumeRule { .. }
            | CameraCommand::SetWhiteFollowSpeed { .. }
            | CameraCommand::SetWhiteFollowPause { .. } => true,
            CameraCommand::EnterForeground => self.fatal_is_retryable_on_foreground(),
            _ => false,
        }
    }

    fn decide_open(&mut self, target: &CameraTarget, now: Instant) -> CommandOutcome {
        let catalog = Arc::clone(&self.catalog);
        let descriptor = match catalog.resolve(target) {
            Ok(descriptor) => descriptor,
            Err(unavailable) => return CommandOutcome::Unsupported(UnsupportedCommand::Target(unavailable)),
        };
        if self.desired_camera_id().as_ref() == Some(&descriptor.id) {
            return CommandOutcome::AlreadyInState;
        }
        if let Some(rejection) = self.desired.mode.and_then(|mode| unsupported_mode(descriptor, &mode)) {
            return CommandOutcome::Unsupported(UnsupportedCommand::Stream(rejection));
        }
        self.desired.target = Some(target.clone());
        self.reset_point_for_camera_change();
        self.clamp_manual_exposure_for_camera_change();
        self.note_lens_target_changed(&descriptor.id, RetargetCause::Command, now);
        CommandOutcome::Accepted
    }

    fn decide_configure(&mut self, mode: StreamMode) -> CommandOutcome {
        let Some(target) = self.desired.target.clone() else {
            return CommandOutcome::InvalidState(InvalidStateReason::NoCameraRequested);
        };
        let catalog = Arc::clone(&self.catalog);
        let descriptor = match catalog.resolve(&target) {
            Ok(descriptor) => descriptor,
            Err(unavailable) => return CommandOutcome::Unsupported(UnsupportedCommand::Target(unavailable)),
        };
        if let Some(rejection) = unsupported_mode(descriptor, &mode) {
            return CommandOutcome::Unsupported(UnsupportedCommand::Stream(rejection));
        }
        if self.desired.mode == Some(mode) {
            return CommandOutcome::AlreadyInState;
        }
        self.desired.mode = Some(mode);
        // Новый запрос режима проверяется на каждой камере заново.
        self.frame_rate_limits.forget_all();
        CommandOutcome::Accepted
    }

    fn decide_start_streaming(&mut self, intent: CaptureIntent) -> CommandOutcome {
        if self.desired.mode.is_none() {
            return CommandOutcome::InvalidState(InvalidStateReason::NoStreamModeRequested);
        }
        if self.desired.streaming == Some(intent) {
            return CommandOutcome::AlreadyInState;
        }
        self.desired.streaming = Some(intent);
        CommandOutcome::Accepted
    }

    fn decide_stop_streaming(&mut self) -> CommandOutcome {
        if self.desired.streaming.take().is_none() {
            return CommandOutcome::AlreadyInState;
        }
        // Кадров не будет: показанного объектива нет, смена (если шла) не завершится.
        self.reset_lens_switch();
        CommandOutcome::Accepted
    }

    /// Смена цели на камеру роли `role`: общий путь команды `SwitchTo` и намерения экрана
    /// (`cause` решает, снимается ли блокировка роли).
    pub(super) fn decide_switch_to(&mut self, role: LensRole, cause: RetargetCause, now: Instant) -> CommandOutcome {
        if self.desired.target.is_none() {
            return CommandOutcome::InvalidState(InvalidStateReason::NoCameraRequested);
        }
        let catalog = Arc::clone(&self.catalog);
        let target = CameraTarget::Role(role);
        let descriptor = match catalog.resolve(&target) {
            Ok(descriptor) => descriptor,
            Err(unavailable) => return CommandOutcome::Unsupported(UnsupportedCommand::Target(unavailable)),
        };
        if self.desired_camera_id().as_ref() == Some(&descriptor.id) {
            return CommandOutcome::AlreadyInState;
        }
        // Политика Lock Camera (решение A3): во время активной записи блокируем только
        // смену задних объективов (0.6× ↔ 1×); переворот на фронт и возврат на заднюю доступны.
        if self.is_rear_lens_locked_now()
            && role != LensRole::Front
            && self.desired_camera_facing() == Some(LensFacing::Back)
        {
            self.note_lens_locked_rejection();
            return CommandOutcome::InvalidState(InvalidStateReason::RearLensLockedDuringRecording);
        }
        // Режим и поток переносятся на новую камеру; если формат там не предлагается,
        // желаемое остаётся прежним.
        if let Some(rejection) = self.desired.mode.and_then(|mode| unsupported_mode(descriptor, &mode)) {
            return CommandOutcome::Unsupported(UnsupportedCommand::Stream(rejection));
        }
        self.desired.target = Some(target);
        self.reset_point_for_camera_change();
        self.clamp_manual_exposure_for_camera_change();
        self.note_lens_target_changed(&descriptor.id, cause, now);
        CommandOutcome::Accepted
    }

    fn decide_close(&mut self) -> CommandOutcome {
        let nothing_wanted = self.desired == Desired::default();
        let already_closed = matches!(self.state, CameraState::Closed { .. });
        if nothing_wanted && already_closed {
            return CommandOutcome::AlreadyInState;
        }
        self.desired = Desired::default();
        self.frame_rate_limits.forget_all();
        self.reset_lens_switch();
        CommandOutcome::Accepted
    }

    fn decide_enter_background(&mut self) -> CommandOutcome {
        if self.presence == AppPresence::Background {
            return CommandOutcome::AlreadyInState;
        }
        CommandOutcome::Accepted
    }

    /// `EnterForeground` — ещё и сигнал повтора, поэтому «уже на переднем плане» значит
    /// «и повторять нечего».
    fn decide_enter_foreground(&mut self) -> CommandOutcome {
        let has_work = self.presence == AppPresence::Background
            || !self.catalog_loaded
            || self.is_fatal()
            || matches!(self.state, CameraState::Error { .. });
        if has_work {
            CommandOutcome::Accepted
        } else {
            CommandOutcome::AlreadyInState
        }
    }

    /// Действия над реальным состоянием после того, как итог команды уже опубликован.
    pub(super) fn apply_command_effects(&mut self, command: &CameraCommand, outcome: &CommandOutcome, now: Instant) {
        if *outcome != CommandOutcome::Accepted {
            return;
        }
        match command {
            // Новая камера отменяет ожидание восстановления прежней.
            CameraCommand::Open { .. } | CameraCommand::SwitchTo { .. } => {
                self.recovery.clear();
                self.reconcile(now);
            }
            CameraCommand::Configure { .. }
            | CameraCommand::StartStreaming { .. }
            | CameraCommand::StopStreaming
            | CameraCommand::ApplyControls { .. }
            | CameraCommand::AdjustExposure { .. }
            | CameraCommand::FocusAndExposeAt { .. }
            | CameraCommand::LockFocusAndExposureAt { .. }
            | CameraCommand::ResetPointOfInterest
            | CameraCommand::SetExposureBias { .. }
            | CameraCommand::SetThreeAProfile { .. } => self.reconcile(now),
            CameraCommand::CaptureBracket { .. } => self.submit_pending_bracket(now),
            // Белая живёт вне желаемого состояния: владелец уже всё сделал при решении, сводить нечего.
            CameraCommand::SetWhite { .. }
            | CameraCommand::AdjustWhite { .. }
            | CameraCommand::TakeWhite { .. }
            | CameraCommand::SetWhiteResumeRule { .. }
            | CameraCommand::FollowWhite { .. }
            | CameraCommand::SetWhiteFollowSpeed { .. }
            | CameraCommand::SetWhiteFollowPause { .. } => {}
            // Предвспышку запускает `settle_flash_command` сразу после ответа на команду.
            CameraCommand::CaptureFlashStill { .. } => {}
            // Пауза и защита от мерцания живут вне желаемого состояния; их эффект — сам `reconcile`.
            CameraCommand::SetStreamingPause { .. } => self.apply_streaming_pause(now),
            CameraCommand::SetFlickerProtection { .. } => self.apply_flicker_protection(now),
            CameraCommand::SetLowLightPriority { .. } => self.apply_low_light_priority(now),
            CameraCommand::SetPhotoAutoMaxShutter { .. } => self.apply_photo_auto_max_shutter(now),
            CameraCommand::SetExposurePause { .. } => self.apply_exposure_pause(now),
            CameraCommand::SetVideoAutoLowLightFps { .. } => self.apply_video_auto_low_light_fps(now),
            CameraCommand::SetVideoMotionShutterCap { .. } => self.apply_video_motion_shutter_cap(now),
            CameraCommand::SetVideoTorchMode { .. } | CameraCommand::SetOpticalStabilization { .. } => {
                self.reconcile(now)
            }
            CameraCommand::SetVideoRecordingActivity { .. } => self.apply_video_recording_activity(now),
            CameraCommand::SetVideoLensLock { .. } => self.apply_video_lens_lock(now),
            // Закрыть тёплые или поднять их снова решает сверка: правило у неё одно на все случаи.
            CameraCommand::SetStandbyPolicy { .. } => self.reconcile(now),
            CameraCommand::SetDualCam { .. } => self.apply_set_dual_cam(now),
            CameraCommand::Close => self.apply_close(),
            CameraCommand::EnterBackground => self.apply_enter_background(),
            CameraCommand::EnterForeground => self.apply_enter_foreground(now),
            CameraCommand::RestartStream => self.apply_restart_stream(now),
        }
    }

    fn apply_close(&mut self) {
        self.release_all_platform();
        self.standby.end_demand();
        self.reconfiguring = false;
        self.recovery.clear();
        if !self.is_fatal() {
            self.transition(CameraState::Closed {
                reason: ClosedReason::NotRequested,
            });
        }
    }

    /// В фоне камера отпущена, попыток открытия нет; желаемое сохранено.
    fn apply_enter_background(&mut self) {
        self.presence = AppPresence::Background;
        // Заявку снимаем до закрытия потока: иначе конец потока переиздал бы её, а мы её тут же отменили.
        self.white_entered_background();
        self.release_all_platform();
        self.standby.end_demand();
        self.reconfiguring = false;
        self.recovery.stop_waiting();
        if !self.is_fatal() {
            self.transition(CameraState::Closed {
                reason: ClosedReason::AppInBackground,
            });
        }
    }

    /// Возврат на передний план: счётчик попыток с нуля и довести до желаемого.
    fn apply_enter_foreground(&mut self, now: Instant) {
        // Белую берём заново только при настоящем возврате из фона (WB22): повторный `EnterForeground` на
        // переднем плане (повтор восстановления) новой заявки не заводит.
        let returned_from_background = self.presence == AppPresence::Background;
        self.presence = AppPresence::Foreground;
        if returned_from_background {
            self.white_entered_foreground();
            // Тап до ухода в фон к тому, что видно сейчас, не относится (решение 241); блокировка точку держит.
            self.release_point_on_return_to_app();
        }
        self.recovery.reset_attempts();
        if self.is_fatal() {
            self.transition(CameraState::Closed {
                reason: ClosedReason::NotRequested,
            });
        }
        if !self.catalog_loaded {
            self.load_catalog(now);
            if self.is_fatal() {
                return;
            }
        }
        if self.desired.target.is_some() && self.recovery.unresolved.is_some() {
            self.recovery.start_attempt(&mut self.counters);
        }
        self.recovery.stop_waiting();
        self.reconcile(now);
    }
}

/// Режим, которого камера не предлагает (формат RAW не в карте потоков), либо `None`.
fn unsupported_mode(descriptor: &CameraDescriptor, mode: &StreamMode) -> Option<UnsupportedStream> {
    descriptor
        .capabilities
        .largest_raw_stream(mode.raw_format)
        .is_none()
        .then_some(UnsupportedStream::FormatNotOffered {
            format: mode.raw_format,
        })
}
