//! Запись-вход журнала сцены → действие, которое можно подать.

use std::time::Duration;

use camera_contract::auto_exposure::ExposureTrackingPause;
use camera_contract::control::{
    ColorTemperature, Control, ExposureBias, ExposureTime, FocusDistance, InvalidControlValue, Iso, Tint,
    WhiteBalanceSetting,
};
use camera_contract::flash::VideoTorchMode;
use camera_contract::ids::LensFacing;
use camera_contract::white::{WhiteAdjustment, WhiteTransition};
use camera_contract::zoom::{LensIntent, StandbyDemand, ZoomGesture, ZoomRatio};
use camera_core::white::WhiteFollowPause;
use frame_journal::input_reader::JournalInput;
use frame_journal::record::{
    CameraFacing, ExposureTrackingPauseRecord, FollowPause, LensIntentGesture, LensIntentInput, LensStandbyDemand,
    ManualExposureInput, ManualValue, TorchModeRecord, TransitionKind, WhiteAxis,
};

use super::action::HumanAction;

/// Действие из записи-входа; `None` — запись не действие человека: железо, окружение или состояние
/// (`settings_state`, `white_held`). Повторы начала файла отсеивает вызывающий по причине записи.
pub(super) fn action_of(input: &JournalInput) -> Option<HumanAction> {
    let action = match input {
        JournalInput::CameraFrame(_)
        | JournalInput::PowerSample(_)
        | JournalInput::BatteryCurrent(_)
        | JournalInput::ThermalChanged(_)
        | JournalInput::SensorDelivery(_)
        | JournalInput::AnswersTaken(_)
        | JournalInput::WhiteExchange(_)
        | JournalInput::QueueOverflow(_)
        | JournalInput::ScreenColor(_)
        | JournalInput::SettingsState(_)
        | JournalInput::WhiteHeld(_) => return None,
        JournalInput::RecordStart(_) => HumanAction::RecordStart,
        JournalInput::RecordPause(_) => HumanAction::RecordPause,
        JournalInput::RecordResume(_) => HumanAction::RecordResume,
        JournalInput::RecordStop(_) => HumanAction::RecordStop,
        JournalInput::PhotoInRecording(_) => HumanAction::PhotoInRecording,
        JournalInput::MeteringPoint(action) => HumanAction::MeteringPoint {
            rect: action.body.rect,
            lock: action.body.lock,
        },
        JournalInput::MeteringPointReset(_) => HumanAction::MeteringPointReset,
        JournalInput::ExposureBias(action) => readable(input, ExposureBias::from_ev(action.body.ev))
            .map_or_else(|unreadable| unreadable, |bias| HumanAction::ExposureBias { bias }),
        JournalInput::ManualExposure(action) => {
            readable(input, manual_exposure(&action.body)).unwrap_or_else(|unreadable| unreadable)
        }
        JournalInput::WhiteManual(action) => readable(input, white_setting(action.body.kelvin, action.body.duv))
            .map_or_else(
                |unreadable| unreadable,
                |setting| HumanAction::WhiteManual {
                    setting,
                    transition: transition_of(action.body.transition),
                },
            ),
        JournalInput::WhiteAdjust(action) => {
            let adjustment = match action.body.axis {
                WhiteAxis::Temperature => {
                    ColorTemperature::from_kelvin(action.body.value).map(WhiteAdjustment::Temperature)
                }
                WhiteAxis::Tint => Tint::from_duv(action.body.value).map(WhiteAdjustment::Tint),
            };
            readable(input, adjustment).map_or_else(
                |unreadable| unreadable,
                |adjustment| HumanAction::WhiteAdjust {
                    adjustment,
                    transition: transition_of(action.body.transition),
                },
            )
        }
        JournalInput::WhiteTake(action) => HumanAction::WhiteTake {
            source: action.body.source.clone(),
            transition: transition_of(action.body.transition),
        },
        JournalInput::WhiteFollow(action) => HumanAction::WhiteFollow {
            source: action.body.source.clone(),
        },
        JournalInput::WhiteFollowPause(action) => HumanAction::WhiteFollowPause {
            pause: match action.body.pause {
                FollowPause::Running => WhiteFollowPause::Running,
                FollowPause::Paused => WhiteFollowPause::Paused,
            },
        },
        JournalInput::ExposureTrackingPause(action) => HumanAction::ExposureTrackingPause {
            pause: match action.body.pause {
                ExposureTrackingPauseRecord::Running => ExposureTrackingPause::Running,
                ExposureTrackingPauseRecord::Paused => ExposureTrackingPause::Paused,
            },
        },
        JournalInput::Torch(action) => HumanAction::Torch {
            mode: match action.body.mode {
                TorchModeRecord::Off => VideoTorchMode::Off,
                TorchModeRecord::On => VideoTorchMode::On,
                TorchModeRecord::Auto => VideoTorchMode::Auto,
            },
        },
        JournalInput::LensIntent(action) => readable(input, lens_intent(&action.body))
            .map_or_else(|unreadable| unreadable, |intent| HumanAction::LensIntent { intent }),
        JournalInput::SettingsChange(change) => HumanAction::SettingsChange {
            changes: change
                .changes
                .iter()
                .map(|entry| app_config::SettingsLeafChange {
                    path: entry.path.clone(),
                    value: entry.value.clone(),
                })
                .collect(),
        },
        JournalInput::LookRecipe(recipe) => readable(input, serde_json::from_value(recipe.recipe.clone())).map_or_else(
            |unreadable| unreadable,
            |recipe| HumanAction::LookRecipe {
                recipe: Box::new(recipe),
            },
        ),
    };
    Some(action)
}

/// Значение записи или действие «не прочиталось» с причиной.
fn readable<Value, Error: std::fmt::Display>(
    input: &JournalInput,
    value: Result<Value, Error>,
) -> Result<Value, HumanAction> {
    value.map_err(|error| HumanAction::Unreadable {
        kind: input.kind(),
        reason: error.to_string(),
    })
}

fn manual_exposure(body: &ManualExposureInput) -> Result<HumanAction, InvalidControlValue> {
    let iso = match body.iso {
        ManualValue::Auto => Control::Auto,
        ManualValue::Manual(iso) => Control::Manual(Iso::new(iso)?),
    };
    let shutter = match body.shutter_ns {
        ManualValue::Auto => Control::Auto,
        // Отрицательная длительность становится нулём и отвергается типом выдержки.
        ManualValue::Manual(nanos) => Control::Manual(ExposureTime::new(Duration::from_nanos(
            u64::try_from(nanos).unwrap_or(0),
        ))?),
    };
    let focus = match body.focus {
        None => None,
        Some(ManualValue::Auto) => Some(Control::Auto),
        Some(ManualValue::Manual(diopters)) => Some(Control::Manual(FocusDistance::from_diopters(diopters)?)),
    };
    Ok(HumanAction::ManualExposure { iso, shutter, focus })
}

fn white_setting(kelvin: f64, duv: f64) -> Result<WhiteBalanceSetting, InvalidControlValue> {
    Ok(WhiteBalanceSetting {
        temperature: ColorTemperature::from_kelvin(kelvin)?,
        tint: Tint::from_duv(duv)?,
    })
}

fn transition_of(transition: TransitionKind) -> WhiteTransition {
    match transition {
        TransitionKind::Immediate => WhiteTransition::Immediate,
        TransitionKind::Over { duration_ms } => WhiteTransition::Over(Duration::from_millis(u64::from(duration_ms))),
    }
}

fn lens_intent(body: &LensIntentInput) -> Result<LensIntent, camera_contract::zoom::InvalidZoomRatio> {
    let facing = match body.facing {
        CameraFacing::Back => LensFacing::Back,
        CameraFacing::Front => LensFacing::Front,
        CameraFacing::External => LensFacing::External,
    };
    let gesture = match body.gesture {
        LensIntentGesture::Discrete => ZoomGesture::Discrete,
        LensIntentGesture::Continuous => ZoomGesture::Continuous,
    };
    let standby = match body.standby {
        Some(LensStandbyDemand::KeepNeighbourWarm) => StandbyDemand::KeepNeighbourWarm,
        Some(LensStandbyDemand::NotNeeded) | None => StandbyDemand::NotNeeded,
    };
    Ok(LensIntent::without_standby(facing, ZoomRatio::new(body.ratio)?, gesture).with_standby(standby))
}
