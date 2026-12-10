//! Узкий порт настроек к движку камеры: четыре команды уровня, которые несут настройки пользователя.
//!
//! Исполнитель настроек не знает про `CameraHandle`: он зависит от этого контракта (как исполнитель эффектов
//! экрана зависит от `CameraIntentPort`). Порт различает «принято», «очередь полна» и «движка нет»: от этого
//! зависит повтор (см. [`super::delivery`]).

use camera_contract::control::ExposureTime;
use camera_contract::three_a::{FlickerProtectionSetting, LowLightPriority, MotionShutterCap, VideoAutoLowLightFps};
use camera_core::white::{WhiteFollowSpeed, WhiteResumeRule};
use camera_core::{CameraHandle, CommandId, CommandRejected, StreamingPause};

use super::delivery::Delivery;

/// Команды уровня движку. Все идемпотентны: повтор уже принятого значения безвреден (`AlreadyInState`).
pub trait EngineSettingsPort: Send {
    /// Защита от мерцания («Выкл / 50 Гц / 60 Гц»).
    fn set_flicker_protection(&self, setting: FlickerProtectionSetting) -> Delivery;
    /// Приоритет частоты кадров / выдержки в темноте.
    fn set_low_light_priority(&self, priority: LowLightPriority) -> Delivery;
    /// Потолок авто-выдержки в фото-режиме.
    fn set_photo_auto_max_shutter(&self, max_shutter: ExposureTime) -> Delivery;
    /// Правило возврата белого.
    fn set_white_resume_rule(&self, rule: WhiteResumeRule) -> Delivery;
    /// Скорость слежения за белым.
    fn set_white_follow_speed(&self, speed: WhiteFollowSpeed) -> Delivery;
    /// Тёплая пауза потока камеры (страница настроек открыта).
    fn set_streaming_pause(&self, pause: StreamingPause) -> Delivery;
    /// Снижение FPS в темноте при видеосъёмке.
    fn set_video_auto_low_light_fps(&self, mode: VideoAutoLowLightFps) -> Delivery;
    /// Потолок выдержки видео ради резкости при движении (`Action` / `Horizon`).
    fn set_video_motion_shutter_cap(&self, cap: MotionShutterCap) -> Delivery;
}

/// Порт на ручку настоящего движка.
pub struct HandleEnginePort {
    handle: CameraHandle,
}

impl HandleEnginePort {
    pub fn new(handle: CameraHandle) -> Self {
        Self { handle }
    }
}

/// Итог постановки команды в очередь движка → итог доставки.
fn delivery_of(sent: Result<CommandId, CommandRejected>) -> Delivery {
    match sent {
        Ok(_) => Delivery::Accepted,
        Err(CommandRejected::QueueFull) => Delivery::QueueFull,
        Err(CommandRejected::EngineStopped) => Delivery::Unavailable,
    }
}

impl EngineSettingsPort for HandleEnginePort {
    fn set_flicker_protection(&self, setting: FlickerProtectionSetting) -> Delivery {
        delivery_of(self.handle.set_flicker_protection(setting))
    }

    fn set_low_light_priority(&self, priority: LowLightPriority) -> Delivery {
        delivery_of(self.handle.set_low_light_priority(priority))
    }

    fn set_photo_auto_max_shutter(&self, max_shutter: ExposureTime) -> Delivery {
        delivery_of(self.handle.set_photo_auto_max_shutter(max_shutter))
    }

    fn set_white_resume_rule(&self, rule: WhiteResumeRule) -> Delivery {
        delivery_of(self.handle.set_white_resume_rule(rule))
    }

    fn set_white_follow_speed(&self, speed: WhiteFollowSpeed) -> Delivery {
        delivery_of(self.handle.set_white_follow_speed(speed))
    }

    fn set_streaming_pause(&self, pause: StreamingPause) -> Delivery {
        delivery_of(self.handle.set_streaming_pause(pause))
    }

    fn set_video_auto_low_light_fps(&self, mode: VideoAutoLowLightFps) -> Delivery {
        delivery_of(self.handle.set_video_auto_low_light_fps(mode))
    }

    fn set_video_motion_shutter_cap(&self, cap: MotionShutterCap) -> Delivery {
        delivery_of(self.handle.set_video_motion_shutter_cap(cap))
    }
}

/// Порт, когда движка в приложении нет (не поднялся): каждая команда — честное «получателя нет».
pub struct AbsentEnginePort;

impl EngineSettingsPort for AbsentEnginePort {
    fn set_flicker_protection(&self, _setting: FlickerProtectionSetting) -> Delivery {
        Delivery::Unavailable
    }

    fn set_low_light_priority(&self, _priority: LowLightPriority) -> Delivery {
        Delivery::Unavailable
    }

    fn set_photo_auto_max_shutter(&self, _max_shutter: ExposureTime) -> Delivery {
        Delivery::Unavailable
    }

    fn set_white_resume_rule(&self, _rule: WhiteResumeRule) -> Delivery {
        Delivery::Unavailable
    }

    fn set_white_follow_speed(&self, _speed: WhiteFollowSpeed) -> Delivery {
        Delivery::Unavailable
    }

    fn set_streaming_pause(&self, _pause: StreamingPause) -> Delivery {
        Delivery::Unavailable
    }

    fn set_video_auto_low_light_fps(&self, _mode: VideoAutoLowLightFps) -> Delivery {
        Delivery::Unavailable
    }

    fn set_video_motion_shutter_cap(&self, _cap: MotionShutterCap) -> Delivery {
        Delivery::Unavailable
    }
}

/// Порт к движку для нового экрана: ручка работающего движка или «движка нет».
pub fn settings_engine_port(camera: &crate::camera_service::CameraServices) -> Box<dyn EngineSettingsPort> {
    match camera.running() {
        Ok(running) => Box::new(HandleEnginePort::new(running.handle().clone())),
        Err(_) => Box::new(AbsentEnginePort),
    }
}
