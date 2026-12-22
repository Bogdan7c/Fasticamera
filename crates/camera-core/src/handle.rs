//! Внешняя ручка движка: команды наружу-внутрь, снимок и события обратно.
//!
//! [`CameraHandle`] дёшево клонируется и безопасен между потоками. Он **ничего не ждёт**:
//! команда кладётся в ограниченную очередь, итоги приходят событиями
//! ([`crate::CameraEvent::CommandHandled`]), а [`CameraHandle::status`] читает уже
//! опубликованный потоком камеры снимок под коротким замком.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use shell_contract::turns::Wait;

use camera_contract::auto_exposure::ExposureTrackingPause;
use camera_contract::catalog::CameraCatalog;
use camera_contract::control::{
    CaptureIntent, ExposureBias, ExposureTime, ManualControl, ManualExposureAdjustment, OpticalStabilizationControl,
    WhiteBalanceSetting,
};
use camera_contract::flash::{FlashShotId, VideoRecordingActivity, VideoTorchMode};
use camera_contract::ids::{CameraTarget, LensRole};
use camera_contract::stream::StreamMode;
use camera_contract::three_a::{
    ExposureBracket, FlickerProtectionSetting, LowLightPriority, MotionShutterCap, SensorPoint, ThreeAProfile,
    VideoAutoLowLightFps,
};
use camera_contract::white::{WhiteAdjustment, WhiteSourceId, WhiteTransition};

use crate::command::{CameraCommand, CommandId, CommandRejected};
use crate::event::CameraEvent;
use crate::inbox::{CameraInbox, ThreeAWaker};
use crate::lens_status::LensStatus;
use crate::state::{CameraState, ClosedReason};
use crate::status::{AppPresence, CameraCounters, CameraStatus, StreamStats};
use crate::streaming_pause::StreamingPause;
use crate::three_a_status::ThreeAStatus;
use crate::white::{WhiteFollowPause, WhiteFollowSpeed, WhiteResumeRule, WhiteStatus};

struct OutputState {
    status: CameraStatus,
    events: VecDeque<CameraEvent>,
    dropped_events: u64,
}

/// Исходящая сторона: последний снимок и ограниченная очередь событий.
///
/// Снимок и события меняются под одним замком, поэтому наблюдатель, увидевший событие,
/// увидит и снимок не старее него.
pub(crate) struct EngineOutput {
    event_capacity: usize,
    state: Mutex<OutputState>,
    /// Будит ожидающих [`CameraHandle::wait_until_status`] при каждой публикации.
    published: Condvar,
}

impl EngineOutput {
    /// `white` — белая и пределы, какими их увидит экран ДО первой публикации движка (запомненная, а не запасной
    /// свет: снимок не должен врать, пока поток камеры поднимается).
    pub(crate) fn new(presence: AppPresence, event_capacity: usize, white: WhiteStatus) -> Self {
        let reason = match presence {
            AppPresence::Foreground => ClosedReason::NotRequested,
            AppPresence::Background => ClosedReason::AppInBackground,
        };
        let mut three_a = ThreeAStatus::initial();
        three_a.white = white;
        Self {
            event_capacity,
            state: Mutex::new(OutputState {
                status: CameraStatus {
                    state: CameraState::Closed { reason },
                    presence,
                    catalog: Arc::new(CameraCatalog::empty()),
                    configured: None,
                    stream: StreamStats::empty(),
                    last_unavailable: None,
                    counters: CameraCounters::default(),
                    three_a,
                    lens: LensStatus::initial(),
                    streaming_pause: StreamingPause::Running,
                    dual_cam: Default::default(),
                },
                events: VecDeque::new(),
                dropped_events: 0,
            }),
            published: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, OutputState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Опубликовать события и снимок вместе. При переполнении вытесняются старые события
    /// (со счётчиком в `counters.dropped_outward_events`): правду о камере хранит снимок.
    pub(crate) fn publish(&self, mut status: CameraStatus, events: Vec<CameraEvent>) {
        let mut state = self.lock();
        for event in events {
            if state.events.len() >= self.event_capacity {
                state.events.pop_front();
                state.dropped_events += 1;
            }
            state.events.push_back(event);
        }
        status.counters.dropped_outward_events = state.dropped_events;
        state.status = status;
        drop(state);
        self.published.notify_all();
    }

    /// Ждёт снимок, подходящий под условие, но не дольше `timeout`.
    fn wait_for(&self, timeout: Duration, matches: &dyn Fn(&CameraStatus) -> bool) -> Option<CameraStatus> {
        let mut wait = None;
        let mut state = self.lock();
        loop {
            if matches(&state.status) {
                return Some(state.status.clone());
            }
            // Нулевой предел — проверка без сна: ожидание не начинается.
            if timeout.is_zero() {
                return None;
            }
            let wait = wait.get_or_insert_with(|| Wait::begin_limited(timeout));
            let remaining = wait.remaining();
            if remaining.is_some_and(|left| left.is_zero()) {
                return None;
            }
            state = wait.sleep_at_most(&self.state, &self.published, state, remaining);
        }
    }

    fn snapshot(&self) -> CameraStatus {
        self.lock().status.clone()
    }

    fn drain(&self, max: usize) -> Vec<CameraEvent> {
        let mut state = self.lock();
        let take = max.min(state.events.len());
        state.events.drain(..take).collect()
    }
}

/// Ручка к движку камеры (клонируется).
#[derive(Clone)]
pub struct CameraHandle {
    inbox: Arc<CameraInbox>,
    output: Arc<EngineOutput>,
}

impl CameraHandle {
    pub(crate) fn new(inbox: Arc<CameraInbox>, output: Arc<EngineOutput>) -> Self {
        Self { inbox, output }
    }

    /// Ручка «пересмотри план экспозиции» для внешнего исполнителя (08a); в 08 её зовут только тесты.
    pub fn three_a_waker(&self) -> ThreeAWaker {
        ThreeAWaker::new(Arc::clone(&self.inbox))
    }

    fn send(&self, command: CameraCommand) -> Result<CommandId, CommandRejected> {
        self.inbox.submit_command(command)
    }

    /// Хотим эту камеру открытой.
    pub fn open(&self, target: CameraTarget) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::Open { target })
    }

    /// Хотим этот режим потока на желаемой камере.
    pub fn configure(&self, mode: StreamMode) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::Configure { mode })
    }

    pub fn start_streaming(&self, intent: CaptureIntent) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::StartStreaming { intent })
    }

    pub fn stop_streaming(&self) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::StopStreaming)
    }

    /// Перейти на камеру другой роли, сохранив режим и поток.
    pub fn switch_to(&self, role: LensRole) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SwitchTo { role })
    }

    /// Ручные параметры целиком; поправки под камеру — в снимке и событии `ControlsAdjusted`.
    pub fn apply_controls(&self, controls: ManualControl) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::ApplyControls { controls })
    }

    /// Точечная правка выдержки или ISO (сессия 08e) без перезаписи фокуса, EV и второй оси.
    pub fn adjust_exposure(&self, adjustment: ManualExposureAdjustment) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::AdjustExposure { adjustment })
    }

    /// Тап: фокус и замер в точке. Номер команды — номер тапа в `FocusSettled`.
    pub fn focus_and_expose_at(&self, point: SensorPoint) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::FocusAndExposeAt { point })
    }

    /// Долгий тап: фокус и замер в точке с блокировкой AE/AF.
    pub fn lock_focus_and_exposure_at(&self, point: SensorPoint) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::LockFocusAndExposureAt { point })
    }

    /// Снять точку и блокировку: непрерывный фокус и замер по кадру.
    pub fn reset_point_of_interest(&self) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::ResetPointOfInterest)
    }

    pub fn set_exposure_bias(&self, bias: ExposureBias) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetExposureBias { bias })
    }

    pub fn set_three_a_profile(&self, profile: ThreeAProfile) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetThreeAProfile { profile })
    }

    /// Серия с брекетингом поверх потока (V10); итог — событие `BracketCaptured`.
    pub fn capture_bracket(&self, bracket: ExposureBracket) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::CaptureBracket { bracket })
    }

    /// Снимок со вспышкой `shot` (14d); итог — событие `FlashStillFinished`.
    pub fn capture_flash_still(&self, shot: FlashShotId) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::CaptureFlashStill { shot })
    }

    /// Белая рукой; прижим к пределам — в событии `ControlsAdjusted` и в `three_a.white.limits`.
    pub fn set_white(
        &self,
        setting: WhiteBalanceSetting,
        transition: WhiteTransition,
    ) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetWhite { setting, transition })
    }

    /// Правка одной оси белой рукой: вторая остаётся ровно той, что держит движок.
    pub fn adjust_white(
        &self,
        adjustment: WhiteAdjustment,
        transition: WhiteTransition,
    ) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::AdjustWhite { adjustment, transition })
    }

    /// Взять белую у источника; итог — событие `WhiteRequestFinished`, а для
    /// экрана ещё и `three_a.white.last_take` с номером этой команды.
    pub fn take_white(&self, source: WhiteSourceId, transition: WhiteTransition) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::TakeWhite { source, transition })
    }

    /// Выбрать правило возобновления белого; действует со следующего возобновления и запоминается. Итог команды —
    /// `Accepted` / `AlreadyInState`, событие — `WhiteResumeRuleChanged`.
    pub fn set_white_resume_rule(&self, rule: WhiteResumeRule) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetWhiteResumeRule { rule })
    }

    /// Следить за белым источника; состояние — `three_a.white.follow`, событие — `WhiteFollowChanged`.
    pub fn follow_white(&self, source: WhiteSourceId) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::FollowWhite { source })
    }

    /// Выбрать скорость слежения за белым; запоминается, режим не включает.
    pub fn set_white_follow_speed(&self, speed: WhiteFollowSpeed) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetWhiteFollowSpeed { speed })
    }

    /// Поставить слежение за белым на паузу или снять её (секция CALIBRATE открыта/закрыта). Итог команды —
    /// `Accepted` / `AlreadyInState`; состояние — `three_a.white.follow.state` (`Paused`).
    pub fn set_white_follow_pause(&self, pause: WhiteFollowPause) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetWhiteFollowPause { pause })
    }

    /// Поставить поток камеры на тёплую паузу или снять её (страница настроек открыта/закрыта, решение 350).
    /// Итог команды — `Accepted` / `AlreadyInState`; состояние — `CameraStatus::streaming_pause`.
    pub fn set_streaming_pause(&self, pause: StreamingPause) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetStreamingPause { pause })
    }

    /// Выбрать защиту от мерцания ламп на лету («Выкл / 50 Гц / 60 Гц»). Итог команды — `Accepted` /
    /// `AlreadyInState`; следующий запрос камеры строится по новому выбору.
    pub fn set_flicker_protection(&self, setting: FlickerProtectionSetting) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetFlickerProtection { setting })
    }

    /// Выбрать политику частоты в темноте на лету (сессия 08d).
    pub fn set_low_light_priority(&self, priority: LowLightPriority) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetLowLightPriority { priority })
    }

    /// Задать потолок авто-выдержки фото на лету (сессия 08d; видео-режим не затрагивает).
    pub fn set_photo_auto_max_shutter(&self, max_shutter: ExposureTime) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetPhotoAutoMaxShutter { max_shutter })
    }

    /// Поставить слежение нашего AE на паузу или возобновить (раздел CALIBRATE).
    pub fn set_exposure_pause(&self, pause: ExposureTrackingPause) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetExposurePause { pause })
    }

    /// Управлять автоснижением FPS видео в темноте (по умолчанию `Off`).
    pub fn set_video_auto_low_light_fps(&self, setting: VideoAutoLowLightFps) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetVideoAutoLowLightFps { setting })
    }

    /// Задать потолок авто-выдержки видео ради резкости при движении (по умолчанию потолка нет).
    pub fn set_video_motion_shutter_cap(&self, cap: MotionShutterCap) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetVideoMotionShutterCap { cap })
    }

    /// Выбрать режим фонарика видеозаписи (`Off` / `On` / `Auto`).
    pub fn set_video_torch_mode(&self, mode: VideoTorchMode) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetVideoTorchMode { mode })
    }

    /// Сообщить движку, активна ли сейчас видеозапись (для защёлки `VideoTorchMode::Auto` на старте).
    pub fn set_video_recording_activity(&self, activity: VideoRecordingActivity) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetVideoRecordingActivity { activity })
    }

    /// Установить режим оптической стабилизации объектива (`VendorDefault` / `Off` / `On`).
    pub fn set_optical_stabilization(
        &self,
        control: OpticalStabilizationControl,
    ) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetOpticalStabilization { control })
    }

    /// Установить политику блокировки смены заднего объектива во время видеозаписи (`Lock Camera`).
    pub fn set_video_lens_lock(
        &self,
        policy: camera_contract::zoom::VideoLensLockPolicy,
    ) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetVideoLensLock { policy })
    }

    /// Когда соседнюю камеру можно держать тёплой.
    pub fn set_standby_policy(
        &self,
        policy: camera_contract::zoom::StandbyPolicy,
    ) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetStandbyPolicy { policy })
    }

    /// Включить или выключить одновременную вторичную камеру для `Dual-Cam` (`VD17`).
    pub fn set_dual_cam(
        &self,
        request: camera_contract::dual_cam::DualCamCommandRequest,
    ) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::SetDualCam { request })
    }

    /// Камера не нужна: закрыть и забыть желаемое.
    pub fn close(&self) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::Close)
    }

    /// Приложение ушло с переднего плана.
    pub fn enter_background(&self) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::EnterBackground)
    }

    /// Приложение вернулось на передний план.
    pub fn enter_foreground(&self) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::EnterForeground)
    }

    /// Пересоздать сессию потока при неизменном желаемом (решение о CPU-чтении кадров принимается при
    /// создании потока). Во время видеозаписи отклоняется; итог команды — в событии `CommandHandled`.
    pub fn restart_stream(&self) -> Result<CommandId, CommandRejected> {
        self.send(CameraCommand::RestartStream)
    }

    /// Последний опубликованный снимок; движок не ждёт.
    ///
    /// Счётчик вытесненных частых событий читается из ящика «вживую»: он растёт даже тогда,
    /// когда поток камеры занят и новый снимок ещё не опубликован.
    pub fn status(&self) -> CameraStatus {
        let mut status = self.output.snapshot();
        status.counters.dropped_capture_events = self.inbox.dropped_capture_events();
        status
    }

    /// Блокирует **вызывающего** (не поток камеры) до снимка, подходящего под условие,
    /// но не дольше `timeout`; `None` — не дождались. Для тестов и smoke: UI так не ждёт.
    pub fn wait_until_status(
        &self,
        timeout: Duration,
        matches: impl Fn(&CameraStatus) -> bool,
    ) -> Option<CameraStatus> {
        let mut status = self.output.wait_for(timeout, &matches)?;
        status.counters.dropped_capture_events = self.inbox.dropped_capture_events();
        Some(status)
    }

    /// Забрать до `max` событий в порядке появления.
    pub fn drain_events(&self, max: usize) -> Vec<CameraEvent> {
        self.output.drain(max)
    }
}
