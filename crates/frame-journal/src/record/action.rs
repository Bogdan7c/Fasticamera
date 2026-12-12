//! Действия (`k = "action"`): то, что сделал человек или система в записи; пишет владелец факта действия.

use serde::Serialize;

use super::label::StaticLabel;

/// Сторона камеры (`first_live_frame.facing`); имена совпадают с `LensFacing` проекта.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraFacing {
    Back,
    Front,
    External,
}

/// Действия. Вложенный тег — поле `action`. `boundary_ns` — граница действия на шкале времени сенсора, если известна.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ActionRecord {
    RecordStart {
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary_ns: Option<i64>,
    },
    RecordPause {
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary_ns: Option<i64>,
    },
    RecordResume {
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary_ns: Option<i64>,
    },
    RecordStop {
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary_ns: Option<i64>,
    },
    PhotoInRecording,
    /// Новый коэффициент зума; значение обязано быть конечным числом (иначе JSON запишет `null`).
    Zoom {
        ratio: f32,
    },
    /// Смена объектива: метка роли или идентификатора камеры, которую задаёт продюсер.
    LensSwitched {
        camera: StaticLabel,
    },
    CameraStreamInactive,
    FirstLiveFrame {
        facing: CameraFacing,
    },
}

impl ActionRecord {
    /// Имя действия, как оно записано в поле `action`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::RecordStart { .. } => "record_start",
            Self::RecordPause { .. } => "record_pause",
            Self::RecordResume { .. } => "record_resume",
            Self::RecordStop { .. } => "record_stop",
            Self::PhotoInRecording => "photo_in_recording",
            Self::Zoom { .. } => "zoom",
            Self::LensSwitched { .. } => "lens_switched",
            Self::CameraStreamInactive => "camera_stream_inactive",
            Self::FirstLiveFrame { .. } => "first_live_frame",
        }
    }
}
