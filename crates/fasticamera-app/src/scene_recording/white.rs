//! Белое сцены (FR86): узкая запись того, что камера держит на старте, а не весь `WhiteStatus` со счётчиками.
//!
//! Белое — вход порта, а не память алгоритма: без него порт получил бы другое белое на всю сцену и цвета разошлись
//! бы с телефоном. Поэтому оно пишется в сцену частью конфигурации [`ConfigPart::White`] и в описи памяти стоит
//! строкой «сохранено» (`MemoryKept`), а не «сброшено».

use camera_contract::white::HeldWhite;
use camera_core::CameraHandle;
use camera_core::white::{WhiteFollowSpeed, WhiteResumeRule};
use camera_core::white::{WhiteFollowState, WhiteStatus};
use raw_series::scene::ConfigPart;
use raw_series_recorder::ConfigSnapshot;
use serde::Serialize;

use super::ports::SceneWhiteSource;

/// Белое на момент старта сцены.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SceneWhite {
    /// Действующее значение и кто его поставил (источник, человек, запасной свет).
    pub held: HeldWhite,
    /// Слеживание за источником: идёт ли («Auto») или белое стоит.
    pub follow_state: WhiteFollowState,
    /// Скорость слежения.
    pub follow_speed: WhiteFollowSpeed,
    /// Правило возврата белого при следующем открытии камеры.
    pub resume_rule: WhiteResumeRule,
}

impl SceneWhite {
    /// Узкая выжимка из статуса белого движка камеры.
    pub fn from_status(status: &WhiteStatus) -> Self {
        Self {
            held: status.held,
            follow_state: status.follow.state,
            follow_speed: status.follow.speed,
            resume_rule: status.resume_rule,
        }
    }

    /// Часть конфигурации сцены с JSON-текстом белого.
    pub fn to_snapshot(&self) -> Result<ConfigSnapshot, serde_json::Error> {
        Ok(ConfigSnapshot {
            part: ConfigPart::White,
            json_text: serde_json::to_string(self)?,
        })
    }
}

/// Источник белого по ручке камеры: читает последний снимок состояния движка (без команд и без ожидания).
pub struct CameraWhiteSource {
    handle: CameraHandle,
}

impl CameraWhiteSource {
    pub fn new(handle: CameraHandle) -> Self {
        Self { handle }
    }
}

impl SceneWhiteSource for CameraWhiteSource {
    fn current_white(&self) -> Option<SceneWhite> {
        Some(SceneWhite::from_status(&self.handle.status().three_a.white))
    }
}

/// Источник белого, когда камеры нет: сцена честно откажет старт, а не запишется без белого.
pub struct NoCameraWhiteSource;

impl SceneWhiteSource for NoCameraWhiteSource {
    fn current_white(&self) -> Option<SceneWhite> {
        None
    }
}
