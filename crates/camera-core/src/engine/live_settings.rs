//! Настройки, которые человек меняет на лету и которые живут вне [`super::commands::Desired`]:
//! тёплая пауза потока (решение 350) и защита от мерцания ламп (решения 67, 77).
//!
//! Обе — выбор экрана, а не желаемое состояние камеры: `Close` и смена камеры их не сбрасывают.
//! Команды решаются чисто (меняют только своё поле), а эффект на железо — `reconcile`, который
//! читает эти поля при построении повторяющегося запроса.

use std::time::{Duration, Instant};

use camera_contract::auto_exposure::ExposureTrackingPause;
use camera_contract::control::{ExposureTime, OpticalStabilizationControl};
use camera_contract::flash::{FlashUnit, VideoRecordingActivity, VideoTorchMode};
use camera_contract::three_a::{FlickerProtectionSetting, LowLightPriority, MotionShutterCap, VideoAutoLowLightFps};
use camera_contract::zoom::{StandbyPolicy, VideoLensLockPolicy};

use super::CameraEngine;
use crate::command::CommandOutcome;
use crate::streaming_pause::StreamingPause;
use crate::three_a_control::PlanRefresh;
use crate::three_a_own::OwnExposureConfig;

impl CameraEngine {
    /// Команда `SetStreamingPause`: запомнить паузу. Работает без потока, без камеры и в фоне.
    pub(super) fn decide_set_streaming_pause(&mut self, pause: StreamingPause) -> CommandOutcome {
        if self.streaming_pause == pause {
            return CommandOutcome::AlreadyInState;
        }
        self.streaming_pause = pause;
        CommandOutcome::Accepted
    }

    /// Эффект принятой паузы: довести запрос до нового значения и согласовать тёплых соседей.
    pub(super) fn apply_streaming_pause(&mut self, now: Instant) {
        match self.streaming_pause {
            StreamingPause::Paused => {
                // Поток встанет, а соседям рядом с неработающей основной делать нечего: закрыть и завершить
                // спрос (как при закрытии камеры). Закрываем здесь явно: `reconcile` может быть заперт.
                self.close_standby_resources();
                self.standby.end_demand();
            }
            StreamingPause::Running => {
                // Спрос закончился на паузе; экран шлёт новое намерение только при жесте, поэтому возвращаем
                // тот спрос, который был в последнем прочитанном намерении (`NotNeeded` оставляет «нет спроса»).
                if let Some(demand) = self.lens.last_standby_demand() {
                    let delay = self.config.standby.release_delay();
                    self.standby.set_demand(demand, now, delay);
                }
            }
        }
        self.reconcile(now);
    }

    /// Команда `SetFlickerProtection`: запомнить выбор. Желаемое состояние камеры не меняется.
    pub(super) fn decide_set_flicker_protection(&mut self, setting: FlickerProtectionSetting) -> CommandOutcome {
        if self.flicker == setting {
            return CommandOutcome::AlreadyInState;
        }
        self.flicker = setting;
        CommandOutcome::Accepted
    }

    /// Эффект принятой защиты: сообщить нашему AE и перестроить запрос.
    ///
    /// Вендорский AE защиту не хранит: её несёт режим ANTIBANDING, который бэкенд получает от движка перед
    /// каждым запросом (`start_repeating`), а запрос уходит заново, потому что `flicker` входит в
    /// `RepeatingRequest`. Для нашего AE `PlanRefresh::Changed` значит другую кратность выдержки в плане;
    /// дальше всё делает тот же `reconcile`, поэтому результат исполнителя отдельно не разбираем.
    pub(super) fn apply_flicker_protection(&mut self, now: Instant) {
        let _refresh: PlanRefresh = self.three_a.set_flicker_protection(self.flicker);
        self.reconcile(now);
    }

    /// Команда `SetLowLightPriority`: запомнить политику частоты в темноте.
    pub(super) fn decide_set_low_light_priority(&mut self, priority: LowLightPriority) -> CommandOutcome {
        if self.low_light_priority == priority {
            return CommandOutcome::AlreadyInState;
        }
        self.low_light_priority = priority;
        CommandOutcome::Accepted
    }

    /// Эффект принятой политики темноты: сообщить нашему AE и перестроить запрос.
    pub(super) fn apply_low_light_priority(&mut self, now: Instant) {
        let _refresh: PlanRefresh = self.three_a.set_low_light_priority(self.low_light_priority);
        self.reconcile(now);
    }

    /// Команда `SetPhotoAutoMaxShutter`: запомнить потолок авто-выдержки фото (с ограничением сверху конфигом).
    pub(super) fn decide_set_photo_auto_max_shutter(&mut self, max_shutter: ExposureTime) -> CommandOutcome {
        let capped = max_shutter
            .duration()
            .min(Duration::from_millis(OwnExposureConfig::MAX_PHOTO_AUTO_SHUTTER_MS));
        if self.photo_auto_max_shutter == capped {
            return CommandOutcome::AlreadyInState;
        }
        self.photo_auto_max_shutter = capped;
        CommandOutcome::Accepted
    }

    /// Эффект принятого потолка авто-выдержки: сообщить нашему AE и перестроить запрос.
    pub(super) fn apply_photo_auto_max_shutter(&mut self, now: Instant) {
        let _refresh: PlanRefresh = self.three_a.set_photo_auto_max_shutter(self.photo_auto_max_shutter);
        self.reconcile(now);
    }

    /// Команда `SetExposurePause`: запомнить паузу слежения нашего AE (раздел CALIBRATE).
    pub(super) fn decide_set_exposure_pause(&mut self, pause: ExposureTrackingPause) -> CommandOutcome {
        if self.exposure_pause == pause {
            return CommandOutcome::AlreadyInState;
        }
        self.exposure_pause = pause;
        CommandOutcome::Accepted
    }

    /// Эффект принятой паузы экспозиции: сообщить рендеру/AE (запрос не перестраиваем — цель остаётся).
    pub(super) fn apply_exposure_pause(&mut self, _now: Instant) {
        let _refresh: PlanRefresh = self.three_a.set_exposure_pause(self.exposure_pause);
    }

    /// Команда `SetVideoAutoLowLightFps`: разрешить или запретить снижение FPS видео в темноте.
    pub(super) fn decide_set_video_auto_low_light_fps(&mut self, setting: VideoAutoLowLightFps) -> CommandOutcome {
        if self.video_auto_low_light_fps == setting {
            return CommandOutcome::AlreadyInState;
        }
        self.video_auto_low_light_fps = setting;
        CommandOutcome::Accepted
    }

    /// Эффект `SetVideoAutoLowLightFps`: сообщить нашему AE и перестроить запрос.
    pub(super) fn apply_video_auto_low_light_fps(&mut self, now: Instant) {
        let _refresh: PlanRefresh = self.three_a.set_video_auto_low_light_fps(self.video_auto_low_light_fps);
        self.reconcile(now);
    }

    /// Команда `SetVideoMotionShutterCap`: задать потолок авто-выдержки видео ради резкости при движении.
    pub(super) fn decide_set_video_motion_shutter_cap(&mut self, cap: MotionShutterCap) -> CommandOutcome {
        if self.video_motion_shutter_cap == cap {
            return CommandOutcome::AlreadyInState;
        }
        self.video_motion_shutter_cap = cap;
        CommandOutcome::Accepted
    }

    /// Эффект `SetVideoMotionShutterCap`: сообщить нашему AE и перестроить запрос.
    pub(super) fn apply_video_motion_shutter_cap(&mut self, now: Instant) {
        let _refresh: PlanRefresh = self.three_a.set_video_motion_shutter_cap(self.video_motion_shutter_cap);
        self.reconcile(now);
    }

    /// Команда `SetVideoTorchMode`: выбрать режим фонарика видеозаписи (`Off` / `On` / `Auto`).
    pub(super) fn decide_set_video_torch_mode(&mut self, mode: VideoTorchMode) -> CommandOutcome {
        let prev = self.video_torch;
        let flash_unit = self.planning_capabilities().map_or(FlashUnit::Absent, |c| c.flash);
        let scene = self.three_a.scene_for_flash();
        let threshold = self.config.three_a.flash.auto_fire_min_mid_gray_log2_seconds_iso;
        let (_, decision) = self.video_torch.set_mode_reporting(mode, scene, flash_unit, threshold);
        if let Some(decision) = decision {
            self.journal.torch_auto_latched(decision);
        }
        if self.video_torch == prev {
            CommandOutcome::AlreadyInState
        } else {
            CommandOutcome::Accepted
        }
    }

    /// Команда `SetVideoRecordingActivity`: отметить старт/остановку записи (для защёлки `Auto` и `Lock Camera`).
    pub(super) fn decide_set_video_recording_activity(&mut self, activity: VideoRecordingActivity) -> CommandOutcome {
        let prev_torch = self.video_torch;
        let prev_activity = self.video_recording_activity;
        self.video_recording_activity = activity;
        let flash_unit = self.planning_capabilities().map_or(FlashUnit::Absent, |c| c.flash);
        let scene = self.three_a.scene_for_flash();
        let threshold = self.config.three_a.flash.auto_fire_min_mid_gray_log2_seconds_iso;
        let (_, decision) = self
            .video_torch
            .set_recording_activity_reporting(activity, scene, flash_unit, threshold);
        // Решение «Auto» принято здесь, один раз: журнал получает его вместе с фактическим итогом.
        if let Some(decision) = decision {
            self.journal.torch_auto_latched(decision);
        }
        if self.video_torch == prev_torch && self.video_recording_activity == prev_activity {
            CommandOutcome::AlreadyInState
        } else {
            CommandOutcome::Accepted
        }
    }

    /// Эффект `SetVideoRecordingActivity`: при активном `LockRearLens` сразу гасим тёплые, иначе сверяем `reconcile`.
    pub(super) fn apply_video_recording_activity(&mut self, now: Instant) {
        if self.is_rear_lens_locked_now() {
            self.close_standby_resources();
        }
        self.reconcile(now);
    }

    /// Команда `SetOpticalStabilization`: выбрать режим OIS объектива (`VendorDefault` / `Off` / `On`).
    pub(super) fn decide_set_optical_stabilization(&mut self, control: OpticalStabilizationControl) -> CommandOutcome {
        if self.optical_stabilization == control {
            return CommandOutcome::AlreadyInState;
        }
        self.optical_stabilization = control;
        CommandOutcome::Accepted
    }

    /// Команда `SetVideoLensLock`: разрешить или запретить смену задних объективов во время видеозаписи.
    pub(super) fn decide_set_video_lens_lock(&mut self, policy: VideoLensLockPolicy) -> CommandOutcome {
        if self.video_lens_lock == policy {
            return CommandOutcome::AlreadyInState;
        }
        self.video_lens_lock = policy;
        CommandOutcome::Accepted
    }

    /// Команда `SetStandbyPolicy`: когда соседнюю камеру можно держать тёплой.
    pub(super) fn decide_set_standby_policy(&mut self, policy: StandbyPolicy) -> CommandOutcome {
        if self.standby_policy == policy {
            return CommandOutcome::AlreadyInState;
        }
        self.standby_policy = policy;
        CommandOutcome::Accepted
    }

    /// Эффект `SetVideoLensLock`: при блокировке сразу закрываем тёплые, при снятии — сверяем с текущим спросом.
    pub(super) fn apply_video_lens_lock(&mut self, now: Instant) {
        if self.is_rear_lens_locked_now() {
            self.close_standby_resources();
        }
        self.reconcile(now);
    }
}
