//! События оболочки: всё, что платформа сообщает Rust.
//!
//! Порядок событий в очереди — порядок, в котором их прислал Android. Про surface и
//! «на переднем плане» Android порядок **не гарантирует** (`surfaceCreated` может прийти и до,
//! и после `onResume`), поэтому потребители держат машину состояний, а не ждут жёсткой
//! последовательности.

use serde::Serialize;

use crate::commands::PlatformCommandFailure;
use crate::hardware_key::HardwareKeyEvent;
use crate::orientation::DeviceOrientation;
use crate::permission::{AudioPermission, CameraPermission};
use crate::saf_storage::SafPickResult;
use crate::safe_area::SafeAreaInsets;
use crate::surface::{NativeSurface, SurfaceGeneration, SurfaceReleaseRequest, SurfaceSize};
use crate::system_gesture::SystemGestureZones;
use crate::text_input::TextInputResult;
use crate::thermal::ThermalReading;
use crate::touch::TouchSample;

/// Событие оболочки.
#[derive(Debug)]
pub enum ShellEvent {
    /// Появилась surface экрана. Рисовать на ней можно, пока не придёт `SurfaceDestroyed`
    /// того же поколения.
    SurfaceCreated(NativeSurface),
    /// Surface сменила размер (приходит и сразу после создания).
    SurfaceChanged {
        generation: SurfaceGeneration,
        size: SurfaceSize,
    },
    /// Surface уходит. Владелец рендера обязан отпустить всё, что на ней рисует, и
    /// подтвердить квитанцию: Android ждёт оболочку, а оболочка — это подтверждение.
    SurfaceDestroyed(SurfaceReleaseRequest),
    /// Activity на переднем плане (`onResume`).
    Resumed,
    /// Activity ушла с переднего плана (`onPause`).
    Paused,
    /// Касание.
    Touch(TouchSample),
    /// В потоке касаний дыра: столько записей выброшено из-за переполнения очереди.
    /// Распознаватели жестов обязаны сбросить незавершённые жесты.
    TouchGap { dropped_samples: u64 },
    /// Аппаратная клавиша (громкость) нажата или отпущена. Редкое событие: относится к
    /// «критичным» очереди и не вытесняется касаниями (при полной очереди — потеря со счётчиком).
    HardwareKey(HardwareKeyEvent),
    /// Физическая ориентация телефона сменилась.
    DeviceOrientation(DeviceOrientation),
    /// Платформа сообщила (или изменила) полосы обязательных системных жестов по краям экрана.
    /// Касание, начатое в такой полосе, принадлежит системе. Редкое событие-СОСТОЯНИЕ: «критичное»
    /// в очереди (касания его не вытесняют); потеря при полной очереди считается, а зоны остаются
    /// прежними до следующего сообщения платформы.
    SystemGestureZones(SystemGestureZones),
    /// Платформа сообщила (или изменила) безопасную зону: вырез камеры, системные панели и полосы жестов одним
    /// объединением. Событие-СОСТОЯНИЕ, «критичное» в очереди, как [`ShellEvent::SystemGestureZones`].
    SafeArea(SafeAreaInsets),
    /// Новое тепловое показание (по смене статуса или по периодическому опросу запаса).
    ThermalStatus(ThermalReading),
    /// Ответ на запрос разрешения камеры.
    CameraPermission(CameraPermission),
    /// Ответ на запрос разрешения микрофона (только проба 06a).
    AudioPermission(AudioPermission),
    /// Платформа не смогла выполнить ранее принятую команду.
    PlatformCommandFailed(PlatformCommandFailure),
    /// Ответ на запрос текста (диалог ввода): введено, отмена или диалог недоступен. Редкое событие, «критичное»
    /// в очереди; потеря при полной очереди считается (запрос остаётся без ответа до нового запроса).
    TextInput(TextInputResult),
    /// Ответ системного пикера SAF-папки / USB OTG (`ACTION_OPEN_DOCUMENT_TREE`).
    SafDirectoryPicked(SafPickResult),
}

/// Вид события без данных — для логов, отчётов и машин состояний сценариев.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellEventKind {
    SurfaceCreated,
    SurfaceChanged,
    SurfaceDestroyed,
    Resumed,
    Paused,
    Touch,
    TouchGap,
    HardwareKey,
    DeviceOrientation,
    SystemGestureZones,
    SafeArea,
    ThermalStatus,
    CameraPermission,
    AudioPermission,
    PlatformCommandFailed,
    TextInput,
    SafDirectoryPicked,
}

impl ShellEventKind {
    /// Имя для логов и отчётов (совпадает с serde; контракт с `scripts/smoke_checks.py`).
    pub fn name(self) -> &'static str {
        match self {
            ShellEventKind::SurfaceCreated => "surface_created",
            ShellEventKind::SurfaceChanged => "surface_changed",
            ShellEventKind::SurfaceDestroyed => "surface_destroyed",
            ShellEventKind::Resumed => "resumed",
            ShellEventKind::Paused => "paused",
            ShellEventKind::Touch => "touch",
            ShellEventKind::TouchGap => "touch_gap",
            ShellEventKind::HardwareKey => "hardware_key",
            ShellEventKind::DeviceOrientation => "device_orientation",
            ShellEventKind::SystemGestureZones => "system_gesture_zones",
            ShellEventKind::SafeArea => "safe_area",
            ShellEventKind::ThermalStatus => "thermal_status",
            ShellEventKind::CameraPermission => "camera_permission",
            ShellEventKind::AudioPermission => "audio_permission",
            ShellEventKind::PlatformCommandFailed => "platform_command_failed",
            ShellEventKind::TextInput => "text_input",
            ShellEventKind::SafDirectoryPicked => "saf_directory_picked",
        }
    }
}

impl ShellEvent {
    pub fn kind(&self) -> ShellEventKind {
        match self {
            ShellEvent::SurfaceCreated(_) => ShellEventKind::SurfaceCreated,
            ShellEvent::SurfaceChanged { .. } => ShellEventKind::SurfaceChanged,
            ShellEvent::SurfaceDestroyed(_) => ShellEventKind::SurfaceDestroyed,
            ShellEvent::Resumed => ShellEventKind::Resumed,
            ShellEvent::Paused => ShellEventKind::Paused,
            ShellEvent::Touch(_) => ShellEventKind::Touch,
            ShellEvent::TouchGap { .. } => ShellEventKind::TouchGap,
            ShellEvent::HardwareKey(_) => ShellEventKind::HardwareKey,
            ShellEvent::DeviceOrientation(_) => ShellEventKind::DeviceOrientation,
            ShellEvent::SystemGestureZones(_) => ShellEventKind::SystemGestureZones,
            ShellEvent::SafeArea(_) => ShellEventKind::SafeArea,
            ShellEvent::ThermalStatus(_) => ShellEventKind::ThermalStatus,
            ShellEvent::CameraPermission(_) => ShellEventKind::CameraPermission,
            ShellEvent::AudioPermission(_) => ShellEventKind::AudioPermission,
            ShellEvent::PlatformCommandFailed(_) => ShellEventKind::PlatformCommandFailed,
            ShellEvent::TextInput(_) => ShellEventKind::TextInput,
            ShellEvent::SafDirectoryPicked(_) => ShellEventKind::SafDirectoryPicked,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_name_matches_serde() {
        for kind in [
            ShellEventKind::SurfaceCreated,
            ShellEventKind::SurfaceChanged,
            ShellEventKind::SurfaceDestroyed,
            ShellEventKind::Resumed,
            ShellEventKind::Paused,
            ShellEventKind::Touch,
            ShellEventKind::TouchGap,
            ShellEventKind::HardwareKey,
            ShellEventKind::DeviceOrientation,
            ShellEventKind::SystemGestureZones,
            ShellEventKind::SafeArea,
            ShellEventKind::ThermalStatus,
            ShellEventKind::CameraPermission,
            ShellEventKind::AudioPermission,
            ShellEventKind::PlatformCommandFailed,
            ShellEventKind::TextInput,
            ShellEventKind::SafDirectoryPicked,
        ] {
            assert_eq!(
                serde_json::to_value(kind).expect("json"),
                serde_json::json!(kind.name())
            );
        }
    }
}
