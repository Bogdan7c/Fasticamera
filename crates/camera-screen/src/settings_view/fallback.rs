//! Перевод слов словаря настроек в числа экрана и запасные значения до первого снимка.

use crate::shutter::PrimaryFormat;
use settings_contract::{EvRange, EvStep, ExposureSettings, PhotoFormat, ThumbSide, TimerSlots};

use crate::config::ScreenConfig;
use crate::exposure::ExposureConfig;
use crate::shutter::TimerConfig;
use crate::white_config::WhiteButtonSide;

/// Шаг EV «треть» `[spec]` (слово словаря `EvStep::Third`).
const STEP_THIRD_EV: f32 = 1.0 / 3.0;
/// Шаг EV «половина» `[spec]`.
const STEP_HALF_EV: f32 = 0.5;
/// Шаг EV «целый» `[spec]`.
const STEP_WHOLE_EV: f32 = 1.0;
/// Предел «±2 стопа» `[spec]`.
const RANGE_TWO_STOPS_EV: f32 = 2.0;
/// Предел «±3 стопа» `[spec]`.
const RANGE_THREE_STOPS_EV: f32 = 3.0;

/// Значения конфига экрана, действующие до первого снимка настроек.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FallbackValues {
    pub(super) exposure: ExposureConfig,
    pub(super) timer: TimerConfig,
    pub(super) white_button_side: WhiteButtonSide,
    pub(super) primary_format: PrimaryFormat,
}

impl FallbackValues {
    pub(super) fn of(config: &ScreenConfig) -> Self {
        Self {
            exposure: config.exposure,
            timer: config.timer,
            white_button_side: config.white.button_side,
            primary_format: config.capture.primary_format,
        }
    }
}

/// Шаг и пределы EV по настройкам экспозиции.
pub(super) fn exposure_config_of(settings: &ExposureSettings) -> ExposureConfig {
    let step_ev = match settings.ev_step {
        EvStep::Third => STEP_THIRD_EV,
        EvStep::Half => STEP_HALF_EV,
        EvStep::Whole => STEP_WHOLE_EV,
    };
    let limit_ev = match settings.ev_range {
        EvRange::TwoStops => RANGE_TWO_STOPS_EV,
        EvRange::ThreeStops => RANGE_THREE_STOPS_EV,
    };
    ExposureConfig {
        step_ev,
        min_ev: -limit_ev,
        max_ev: limit_ev,
    }
}

pub(super) fn timer_config_of(slots: TimerSlots) -> TimerConfig {
    TimerConfig {
        short_seconds: u32::from(slots.short().seconds()),
        medium_seconds: u32::from(slots.medium().seconds()),
        long_seconds: u32::from(slots.long().seconds()),
    }
}

pub(super) fn white_side_of(side: ThumbSide) -> WhiteButtonSide {
    match side {
        ThumbSide::Right => WhiteButtonSide::Right,
        ThumbSide::Left => WhiteButtonSide::Left,
    }
}

pub(super) fn primary_format_of(format: PhotoFormat) -> PrimaryFormat {
    match format {
        PhotoFormat::Heif => PrimaryFormat::Heif,
        PhotoFormat::Jpeg => PrimaryFormat::Jpeg,
    }
}
