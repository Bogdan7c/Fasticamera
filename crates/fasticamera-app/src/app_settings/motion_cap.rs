//! Потолок выдержки видео ради резкости при движении: какой потолок отдать движку по настройке пользователя
//! (`Settings → Video`) и режиму стабилизации (решение владельца: в `Action` и `Horizon` выдержка не длиннее
//! 1/120 с, пока хватает света; переключатель — `VideoSettings::motion_shutter_cap`).

use camera_contract::three_a::MotionShutterCap;
use settings_contract::MotionShutterCapSetting;
use video_contract::StabilizationMode;

/// Потолок для движка по настройке и ДЕЙСТВУЮЩЕМУ режиму стабилизации.
pub const fn motion_shutter_cap_of(setting: MotionShutterCapSetting, mode: StabilizationMode) -> MotionShutterCap {
    match (setting, mode) {
        (MotionShutterCapSetting::OnForActionAndHorizon, StabilizationMode::Action | StabilizationMode::Horizon) => {
            MotionShutterCap::ACTION_AND_HORIZON
        }
        (MotionShutterCapSetting::OnForActionAndHorizon, StabilizationMode::Off | StabilizationMode::Standard)
        | (MotionShutterCapSetting::Off, _) => MotionShutterCap::Off,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_setting_caps_only_action_and_horizon() {
        let setting = MotionShutterCapSetting::default();
        assert_eq!(setting, MotionShutterCapSetting::OnForActionAndHorizon);
        for (mode, expected) in [
            (StabilizationMode::Off, MotionShutterCap::Off),
            (StabilizationMode::Standard, MotionShutterCap::Off),
            (StabilizationMode::Action, MotionShutterCap::ACTION_AND_HORIZON),
            (StabilizationMode::Horizon, MotionShutterCap::ACTION_AND_HORIZON),
        ] {
            assert_eq!(motion_shutter_cap_of(setting, mode), expected, "{mode:?}");
        }
    }

    #[test]
    fn off_setting_never_caps() {
        for mode in StabilizationMode::ALL {
            assert_eq!(
                motion_shutter_cap_of(MotionShutterCapSetting::Off, mode),
                MotionShutterCap::Off,
                "{mode:?}"
            );
        }
    }
}
