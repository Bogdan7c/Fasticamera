//! Разбор состояния автоматики 3A из результата кадра (сессия 08).
//!
//! Правило результата то же, что у остальных ключей: HAL ключ не отдал — `None`; отдал, но
//! значение непригодно (не тот тип, незнакомый код перечисления, отрицательная дистанция) —
//! тоже `None`, и ключ **отдельно** попадает в список непригодных, чтобы не путать с отсутствием.
//! В сессии из одного RAW-потока `AF_STATE` не приходит вовсе (факт зонда 08) — это штатное `None`.

use camera_contract::flash::{FlashModeEcho, FlashResult, FlashState};
use camera_contract::lens_echo::{FocalLengthMm, LensResultEcho, OpticalStabilizationEcho};
use camera_contract::three_a::{AeState, AfState, LensState, SceneFlicker, ThreeAResultState};
use serde::Serialize;

use crate::entry::{MetadataSource, Read, read_byte, read_float};
use crate::result_meta::RequestIdentity;
use crate::tags;

/// Ключи состояния 3A, по которым ведётся учёт непригодных записей.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreeAResultKey {
    AfState,
    AeState,
    LensState,
    FocusDistance,
    SceneFlicker,
    /// Эхо `FLASH_MODE` (14d).
    FlashMode,
    /// `FLASH_STATE` (14d).
    FlashState,
    /// Режим OIS из ответа камеры (журнал полёта, E30).
    OpticalStabilizationMode,
    /// Фокусное расстояние из ответа камеры (журнал полёта, E30).
    FocalLength,
}

/// Состояние 3A кадра и ключи, которые были, но не прочитались (в порядке [`ThreeAResultKey`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedThreeA {
    pub state: ThreeAResultState,
    pub unreadable_keys: Vec<ThreeAResultKey>,
}

/// Разбирает состояние 3A. `origin` приходит снаружи: его знает слой колбэков (опознание запроса).
pub fn parse_three_a_result(source: &dyn MetadataSource, request: RequestIdentity) -> ParsedThreeA {
    let mut unreadable_keys = Vec::new();
    let af_state = enum_value(
        &mut unreadable_keys,
        ThreeAResultKey::AfState,
        read_byte(source, tags::AF_STATE),
        af_state_from_code,
    );
    let ae_state = enum_value(
        &mut unreadable_keys,
        ThreeAResultKey::AeState,
        read_byte(source, tags::AE_STATE),
        ae_state_from_code,
    );
    let lens_state = enum_value(
        &mut unreadable_keys,
        ThreeAResultKey::LensState,
        read_byte(source, tags::LENS_STATE),
        lens_state_from_code,
    );
    let scene_flicker = enum_value(
        &mut unreadable_keys,
        ThreeAResultKey::SceneFlicker,
        read_byte(source, tags::SCENE_FLICKER),
        scene_flicker_from_code,
    );
    let flash = FlashResult {
        mode: enum_value(
            &mut unreadable_keys,
            ThreeAResultKey::FlashMode,
            read_byte(source, tags::FLASH_MODE),
            flash_mode_from_code,
        ),
        state: enum_value(
            &mut unreadable_keys,
            ThreeAResultKey::FlashState,
            read_byte(source, tags::FLASH_STATE),
            flash_state_from_code,
        ),
    };
    let focus_distance_diopters = focus_distance(&mut unreadable_keys, read_float(source, tags::LENS_FOCUS_DISTANCE));
    let lens_echo = parse_lens_echo(&mut unreadable_keys, source);
    ParsedThreeA {
        state: ThreeAResultState {
            af_state,
            ae_state,
            lens_state,
            focus_distance_diopters,
            scene_flicker,
            flash,
            origin: request.origin,
            exposure_stamp: request.exposure_stamp,
            request_ticket: request.request_ticket,
            lens_echo,
        },
        unreadable_keys,
    }
}

/// Эхо объектива: режим OIS и фокусное расстояние из ответа. Ключи только читаются — запрос ради них
/// не меняется (решение E30): нет ключа — `None` без заметки, непригодное значение — `None` и заметка.
fn parse_lens_echo(unreadable: &mut Vec<ThreeAResultKey>, source: &dyn MetadataSource) -> LensResultEcho {
    LensResultEcho {
        optical_stabilization: enum_value(
            unreadable,
            ThreeAResultKey::OpticalStabilizationMode,
            read_byte(source, tags::LENS_OPTICAL_STABILIZATION_MODE),
            optical_stabilization_from_code,
        ),
        focal_length: focal_length(unreadable, read_float(source, tags::LENS_FOCAL_LENGTH)),
    }
}

/// Фокусное расстояние: конечное и строго положительное (мм); иное — непригодная запись.
fn focal_length(unreadable: &mut Vec<ThreeAResultKey>, read: Read<f32>) -> Option<FocalLengthMm> {
    match read {
        Ok(None) => None,
        Ok(Some(millimeters)) => {
            let focal_length = FocalLengthMm::new(millimeters);
            if focal_length.is_none() {
                unreadable.push(ThreeAResultKey::FocalLength);
            }
            focal_length
        }
        Err(_) => {
            unreadable.push(ThreeAResultKey::FocalLength);
            None
        }
    }
}

/// Режим OIS по коду HAL. Неизвестный код — не ошибка, а `Other(код)`: журнал сохраняет факт как есть.
fn optical_stabilization_from_code(code: u8) -> Option<OpticalStabilizationEcho> {
    Some(match code {
        tags::LENS_OPTICAL_STABILIZATION_MODE_OFF => OpticalStabilizationEcho::Off,
        tags::LENS_OPTICAL_STABILIZATION_MODE_ON => OpticalStabilizationEcho::On,
        other => OpticalStabilizationEcho::Other(other),
    })
}

/// Значение перечисления: ключ с незнакомым кодом или нечитаемый — `None` и запись в непригодные.
fn enum_value<T>(
    unreadable: &mut Vec<ThreeAResultKey>,
    key: ThreeAResultKey,
    read: Read<u8>,
    convert: fn(u8) -> Option<T>,
) -> Option<T> {
    match read {
        Ok(None) => None,
        Ok(Some(code)) => {
            let value = convert(code);
            if value.is_none() {
                unreadable.push(key);
            }
            value
        }
        Err(_) => {
            unreadable.push(key);
            None
        }
    }
}

/// Дистанция фокуса: конечная и неотрицательная (диоптрии); иное — непригодная запись.
fn focus_distance(unreadable: &mut Vec<ThreeAResultKey>, read: Read<f32>) -> Option<f32> {
    match read {
        Ok(None) => None,
        Ok(Some(diopters)) if diopters.is_finite() && diopters >= 0.0 => Some(diopters),
        Ok(Some(_)) | Err(_) => {
            unreadable.push(ThreeAResultKey::FocusDistance);
            None
        }
    }
}

fn af_state_from_code(code: u8) -> Option<AfState> {
    Some(match code {
        tags::AF_STATE_INACTIVE => AfState::Inactive,
        tags::AF_STATE_PASSIVE_SCAN => AfState::PassiveScan,
        tags::AF_STATE_PASSIVE_FOCUSED => AfState::PassiveFocused,
        tags::AF_STATE_PASSIVE_UNFOCUSED => AfState::PassiveUnfocused,
        tags::AF_STATE_ACTIVE_SCAN => AfState::ActiveScan,
        tags::AF_STATE_FOCUSED_LOCKED => AfState::FocusedLocked,
        tags::AF_STATE_NOT_FOCUSED_LOCKED => AfState::NotFocusedLocked,
        _ => return None,
    })
}

fn ae_state_from_code(code: u8) -> Option<AeState> {
    Some(match code {
        tags::AE_STATE_INACTIVE => AeState::Inactive,
        tags::AE_STATE_SEARCHING => AeState::Searching,
        tags::AE_STATE_CONVERGED => AeState::Converged,
        tags::AE_STATE_LOCKED => AeState::Locked,
        tags::AE_STATE_FLASH_REQUIRED => AeState::FlashRequired,
        tags::AE_STATE_PRECAPTURE => AeState::Precapture,
        _ => return None,
    })
}

fn lens_state_from_code(code: u8) -> Option<LensState> {
    Some(match code {
        tags::LENS_STATE_STATIONARY => LensState::Stationary,
        tags::LENS_STATE_MOVING => LensState::Moving,
        _ => return None,
    })
}

fn scene_flicker_from_code(code: u8) -> Option<SceneFlicker> {
    Some(match code {
        tags::SCENE_FLICKER_NONE => SceneFlicker::None,
        tags::SCENE_FLICKER_50HZ => SceneFlicker::Mains50Hz,
        tags::SCENE_FLICKER_60HZ => SceneFlicker::Mains60Hz,
        _ => return None,
    })
}

fn flash_mode_from_code(code: u8) -> Option<FlashModeEcho> {
    Some(match code {
        tags::FLASH_MODE_OFF => FlashModeEcho::Off,
        tags::FLASH_MODE_SINGLE => FlashModeEcho::Single,
        tags::FLASH_MODE_TORCH => FlashModeEcho::Torch,
        _ => return None,
    })
}

fn flash_state_from_code(code: u8) -> Option<FlashState> {
    Some(match code {
        tags::FLASH_STATE_UNAVAILABLE => FlashState::Unavailable,
        tags::FLASH_STATE_CHARGING => FlashState::Charging,
        tags::FLASH_STATE_READY => FlashState::Ready,
        tags::FLASH_STATE_FIRED => FlashState::Fired,
        tags::FLASH_STATE_PARTIAL => FlashState::Partial,
        _ => return None,
    })
}

#[cfg(test)]
#[path = "three_a_result_tests.rs"]
mod tests;
