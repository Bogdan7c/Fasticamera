//! Действия (`k = "action"`): то, что сделал человек или система в записи; пишет владелец факта действия.

use serde::Serialize;

use super::label::StaticLabel;
use super::three_a::WhiteResumeRuleRecord;
use super::three_a::numbers;
use super::three_a::{
    FlickerProtectionMode, FollowPause, LockState, ManualValue, NormalizedRect, TorchModeRecord, TransitionKind,
    WhiteAxis,
};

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
    /// Приложение попросило собрать поток камеры заново при том же режиме (тумблер «RAW Scene» меняет способ чтения
    /// кадров), и движок просьбу принял: пауза в кадрах рядом с этой записью объяснена.
    CameraStreamRestart,
    FirstLiveFrame {
        facing: CameraFacing,
    },
    /// Тап: человек поставил точку замера и фокуса (сессия 05). `request` — номер тапа, по нему связаны записи слоёв
    /// `exposure` и `focus`; `rect` — область точки `[x, y, ширина, высота]` в долях кадра.
    MeteringPoint {
        request: u64,
        #[serde(serialize_with = "numbers::array::serialize")]
        rect: NormalizedRect,
        lock: LockState,
    },
    /// Точка замера сброшена человеком: замер и фокус снова по всему кадру.
    MeteringPointReset,
    /// Компенсация экспозиции, EV.
    ExposureBias {
        ev: f32,
    },
    /// Ручные ISO и выдержка (значение или «авто» у каждого). `focus` пишется, только если команда меняла и фокус.
    ManualExposure {
        iso: ManualValue<u32>,
        shutter_ns: ManualValue<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        focus: Option<ManualValue<f32>>,
    },
    /// Белое взято у источника (`phone`).
    WhiteTake {
        source: StaticLabel,
        transition: TransitionKind,
    },
    /// Включено слежение за белым по источнику.
    WhiteFollow {
        source: StaticLabel,
    },
    /// Выбрана скорость слежения за белым, мс.
    WhiteFollowSpeed {
        speed_ms: u32,
    },
    /// Слежение за белым поставлено на паузу или снято с неё.
    WhiteFollowPause {
        pause: FollowPause,
    },
    /// Белое задано руками (температура и оттенок).
    WhiteManual {
        kelvin: f64,
        duv: f64,
        transition: TransitionKind,
    },
    /// Белое поправлено по одной оси.
    WhiteAdjust {
        axis: WhiteAxis,
        value: f64,
        transition: TransitionKind,
    },
    /// Выбрано правило возобновления белого при возврате в приложение.
    WhiteResumeRule {
        rule: WhiteResumeRuleRecord,
    },
    /// Выбрана защита от мерцания.
    FlickerProtection {
        mode: FlickerProtectionMode,
    },
    /// Выбран период замера автоматики экспозиции: статистика раз в `frames` кадров.
    MeteringPeriod {
        frames: u32,
    },
    /// Выбран режим фонарика видео. Фонарик меняет свет сцены, поэтому скачок яркости рядом с этим действием —
    /// объяснённый (инструмент называет его причиной).
    Torch {
        mode: TorchModeRecord,
    },
    /// Фонарик в режиме «Auto» сам решил при старте записи, гореть ли ему (`lit`). Это решение системы, а не
    /// человека, но свет сцены оно меняет так же, поэтому пишется действием рядом с `torch`.
    TorchAutoLatched {
        lit: bool,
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
            Self::CameraStreamRestart => "camera_stream_restart",
            Self::FirstLiveFrame { .. } => "first_live_frame",
            Self::MeteringPoint { .. } => "metering_point",
            Self::MeteringPointReset => "metering_point_reset",
            Self::ExposureBias { .. } => "exposure_bias",
            Self::ManualExposure { .. } => "manual_exposure",
            Self::WhiteTake { .. } => "white_take",
            Self::WhiteFollow { .. } => "white_follow",
            Self::WhiteFollowSpeed { .. } => "white_follow_speed",
            Self::WhiteFollowPause { .. } => "white_follow_pause",
            Self::WhiteManual { .. } => "white_manual",
            Self::WhiteAdjust { .. } => "white_adjust",
            Self::WhiteResumeRule { .. } => "white_resume_rule",
            Self::FlickerProtection { .. } => "flicker_protection",
            Self::MeteringPeriod { .. } => "metering_period",
            Self::Torch { .. } => "torch",
            Self::TorchAutoLatched { .. } => "torch_auto_latched",
        }
    }
}
