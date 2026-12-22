//! Действие человека, которое можно повторить на ПК, и исход его подачи.

use camera_contract::auto_exposure::ExposureTrackingPause;
use camera_contract::control::{Control, ExposureBias, ExposureTime, FocusDistance, Iso, WhiteBalanceSetting};
use camera_contract::flash::VideoTorchMode;
use camera_contract::white::{WhiteAdjustment, WhiteTransition};
use camera_contract::zoom::LensIntent;
use camera_core::white::WhiteFollowPause;
use frame_journal::record::{InputKind, LockState, NormalizedRect};
use look_contract::LookRecipe;

/// Действие человека над записью, кадром, настройкой или видом картинки. Один вариант — один вид записи-входа.
#[derive(Debug, Clone, PartialEq)]
pub enum HumanAction {
    RecordStart,
    RecordPause,
    RecordResume,
    RecordStop,
    PhotoInRecording,
    /// Тап по кадру. Прямоугольник уже в координатах сенсора (экран развернул искажение при записи), поэтому в камеру
    /// идёт мимо повторного разворота.
    MeteringPoint {
        rect: NormalizedRect,
        lock: LockState,
    },
    MeteringPointReset,
    ExposureBias {
        bias: ExposureBias,
    },
    ManualExposure {
        iso: Control<Iso>,
        shutter: Control<ExposureTime>,
        /// `None` — команда фокуса не меняла.
        focus: Option<Control<FocusDistance>>,
    },
    WhiteManual {
        setting: WhiteBalanceSetting,
        transition: WhiteTransition,
    },
    WhiteAdjust {
        adjustment: WhiteAdjustment,
        transition: WhiteTransition,
    },
    /// Источник назван так, как в журнале (`phone`).
    WhiteTake {
        source: String,
        transition: WhiteTransition,
    },
    WhiteFollow {
        source: String,
    },
    WhiteFollowPause {
        pause: WhiteFollowPause,
    },
    ExposureTrackingPause {
        pause: ExposureTrackingPause,
    },
    Torch {
        mode: VideoTorchMode,
    },
    LensIntent {
        intent: LensIntent,
    },
    /// Изменённые настройки: путь через точку и значение, как в записи `settings_change`.
    SettingsChange {
        changes: Vec<app_config::SettingsLeafChange>,
    },
    LookRecipe {
        recipe: Box<LookRecipe>,
    },
    /// Запись действия есть, но повторить её нельзя (значение не разобралось): причина названа, а не проглочена.
    Unreadable {
        kind: InputKind,
        reason: String,
    },
}

impl HumanAction {
    /// Вид записи-входа журнала.
    pub fn input_kind(&self) -> InputKind {
        match self {
            Self::RecordStart => InputKind::RecordStart,
            Self::RecordPause => InputKind::RecordPause,
            Self::RecordResume => InputKind::RecordResume,
            Self::RecordStop => InputKind::RecordStop,
            Self::PhotoInRecording => InputKind::PhotoInRecording,
            Self::MeteringPoint { .. } => InputKind::MeteringPoint,
            Self::MeteringPointReset => InputKind::MeteringPointReset,
            Self::ExposureBias { .. } => InputKind::ExposureBias,
            Self::ManualExposure { .. } => InputKind::ManualExposure,
            Self::WhiteManual { .. } => InputKind::WhiteManual,
            Self::WhiteAdjust { .. } => InputKind::WhiteAdjust,
            Self::WhiteTake { .. } => InputKind::WhiteTake,
            Self::WhiteFollow { .. } => InputKind::WhiteFollow,
            Self::WhiteFollowPause { .. } => InputKind::WhiteFollowPause,
            Self::ExposureTrackingPause { .. } => InputKind::ExposureTrackingPause,
            Self::Torch { .. } => InputKind::Torch,
            Self::LensIntent { .. } => InputKind::LensIntent,
            Self::SettingsChange { .. } => InputKind::SettingsChange,
            Self::LookRecipe { .. } => InputKind::LookRecipe,
            Self::Unreadable { kind, .. } => *kind,
        }
    }

    /// Имя вида, как в журнале (`metering_point`): по нему инструмент отключает действия.
    pub fn kind_name(&self) -> &'static str {
        scene_inputs::kind_label(self.input_kind())
    }
}

/// Чем кончилась подача действия. Не `bool`: «не принято сейчас» и «повторить нельзя вовсе» — разные ответы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionOutcome {
    /// Отдано владельцу. Владелец вправе не менять ничего (значение уже такое).
    Applied,
    /// Владелец сейчас не принимает (нет камеры или экрана, не тот режим, очередь полна, значение отвергнуто).
    Refused { reason: String },
    /// Это действие на ПК не повторяется.
    NotRepeatable { reason: String },
}

impl ActionOutcome {
    pub(super) fn refused(reason: impl Into<String>) -> Self {
        Self::Refused { reason: reason.into() }
    }
}
