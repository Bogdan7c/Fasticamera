//! Как читатель смотрит на запись-вход: подпись вида, привязка к кадру, причина записи, «действие человека ли».
//!
//! Все `match` здесь исчерпывающие и без `_ =>`: когда владелец входа добавит вид записи, этот crate не соберётся,
//! пока для нового вида не решено, к какому кадру он привязан (E133). Тихо отнести новый вид «к остальным» нельзя.

use frame_journal::input_reader::JournalInput;
use frame_journal::record::{FrameAnchor, InputAction, InputCause, InputKind};

/// Подпись вида входа, как он назван в журнале: подвид (`record_start`), а у видов без подвида — сам `k`.
pub fn kind_label(kind: InputKind) -> &'static str {
    let name = kind.wire_name();
    name.subkind.unwrap_or(name.kind)
}

/// Действие человека над записью, кадром, настройкой или видом картинки. Остальное — железо и окружение.
pub fn is_human_action(kind: InputKind) -> bool {
    match kind {
        InputKind::CameraFrame
        | InputKind::PowerSample
        | InputKind::BatteryCurrent
        | InputKind::ThermalChanged
        | InputKind::SensorDelivery => false,
        InputKind::RecordStart
        | InputKind::RecordPause
        | InputKind::RecordResume
        | InputKind::RecordStop
        | InputKind::PhotoInRecording
        | InputKind::MeteringPoint
        | InputKind::MeteringPointReset
        | InputKind::ExposureBias
        | InputKind::ManualExposure
        | InputKind::WhiteTake
        | InputKind::WhiteFollow
        | InputKind::WhiteHeld
        | InputKind::WhiteFollowPause
        | InputKind::WhiteManual
        | InputKind::WhiteAdjust
        | InputKind::Torch
        | InputKind::LensIntent
        | InputKind::ExposureTrackingPause
        | InputKind::SettingsChange
        | InputKind::SettingsState
        | InputKind::LookRecipe => true,
    }
}

/// Откуда у записи ключ кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKeySource {
    /// Кадр назвал владелец входа (`after`, E135): последний, который он обработал в момент приёма команды.
    OwnersAnchor,
    /// Запись сама про кадр (приход кадра, доставка датчиков на кадре).
    RecordItself,
    /// У записи ключа нет: её место — после последнего `camera_frame` с меньшим сквозным номером `n`.
    PrecedingCameraFrame { camera_frame_n: u64 },
}

/// Привязка записи к кадру до того, как кадр найден в сцене.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameBinding {
    /// У записи есть ключ кадра.
    Keyed { key: FrameAnchor, source: FrameKeySource },
    /// Ключа нет: место читается по сквозному номеру.
    ByOrder,
}

/// Привязка записи к кадру. Исчерпывающий `match` по всем видам входов.
pub(crate) fn frame_binding_of(input: &JournalInput) -> FrameBinding {
    match input {
        JournalInput::CameraFrame(frame) => FrameBinding::Keyed {
            key: FrameAnchor {
                sensor_ns: frame.sensor_ns,
                seq: Some(frame.seq),
                frame_number: frame.frame_number,
            },
            source: FrameKeySource::RecordItself,
        },
        JournalInput::SensorDelivery(delivery) => FrameBinding::Keyed {
            key: FrameAnchor {
                sensor_ns: delivery.sensor_ns,
                seq: Some(delivery.seq),
                frame_number: None,
            },
            source: FrameKeySource::RecordItself,
        },
        JournalInput::RecordStart(action)
        | JournalInput::RecordPause(action)
        | JournalInput::RecordResume(action)
        | JournalInput::RecordStop(action) => owners_anchor(action),
        JournalInput::PhotoInRecording(action) | JournalInput::MeteringPointReset(action) => owners_anchor(action),
        JournalInput::MeteringPoint(action) => owners_anchor(action),
        JournalInput::ExposureBias(action) => owners_anchor(action),
        JournalInput::ManualExposure(action) => owners_anchor(action),
        JournalInput::WhiteTake(action) => owners_anchor(action),
        JournalInput::WhiteFollow(action) => owners_anchor(action),
        JournalInput::WhiteHeld(action) => owners_anchor(action),
        JournalInput::WhiteFollowPause(action) => owners_anchor(action),
        JournalInput::WhiteManual(action) => owners_anchor(action),
        JournalInput::WhiteAdjust(action) => owners_anchor(action),
        JournalInput::Torch(action) => owners_anchor(action),
        JournalInput::LensIntent(action) => owners_anchor(action),
        JournalInput::ExposureTrackingPause(action) => owners_anchor(action),
        JournalInput::PowerSample(_)
        | JournalInput::BatteryCurrent(_)
        | JournalInput::ThermalChanged(_)
        | JournalInput::SettingsChange(_)
        | JournalInput::SettingsState(_)
        | JournalInput::LookRecipe(_) => FrameBinding::ByOrder,
    }
}

fn owners_anchor<Body>(action: &InputAction<Body>) -> FrameBinding {
    match action.context.after {
        Some(key) => FrameBinding::Keyed {
            key,
            source: FrameKeySource::OwnersAnchor,
        },
        None => FrameBinding::ByOrder,
    }
}

/// Почему запись в журнале: случилась сейчас или повторена в начале файла (E136). Исчерпывающий `match`.
pub fn cause_of(input: &JournalInput) -> InputCause {
    match input {
        JournalInput::RecordStart(action)
        | JournalInput::RecordPause(action)
        | JournalInput::RecordResume(action)
        | JournalInput::RecordStop(action) => action.context.cause,
        JournalInput::PhotoInRecording(action) | JournalInput::MeteringPointReset(action) => action.context.cause,
        JournalInput::MeteringPoint(action) => action.context.cause,
        JournalInput::ExposureBias(action) => action.context.cause,
        JournalInput::ManualExposure(action) => action.context.cause,
        JournalInput::WhiteTake(action) => action.context.cause,
        JournalInput::WhiteFollow(action) => action.context.cause,
        JournalInput::WhiteHeld(action) => action.context.cause,
        JournalInput::WhiteFollowPause(action) => action.context.cause,
        JournalInput::WhiteManual(action) => action.context.cause,
        JournalInput::WhiteAdjust(action) => action.context.cause,
        JournalInput::Torch(action) => action.context.cause,
        JournalInput::LensIntent(action) => action.context.cause,
        JournalInput::ExposureTrackingPause(action) => action.context.cause,
        JournalInput::SettingsState(state) => state.cause,
        JournalInput::LookRecipe(recipe) => recipe.cause,
        JournalInput::CameraFrame(_)
        | JournalInput::PowerSample(_)
        | JournalInput::BatteryCurrent(_)
        | JournalInput::ThermalChanged(_)
        | JournalInput::SensorDelivery(_)
        | JournalInput::SettingsChange(_) => InputCause::Command,
    }
}
