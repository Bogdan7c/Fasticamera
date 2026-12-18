//! Нужен ли значок «Debug» на экране камеры: факт, который присылает приложение (FR18, FR70).
//!
//! Значок спрашивает ДЕЙСТВУЮЩИЕ тумблеры, а не выбор человека в снимке: закреп запуска (`--raw-scene on`,
//! `settings_memory none`) сильнее выбора, а закреп снимок не содержит. Решение «показать» принимает приложение
//! (владелец закрепов), экран его только хранит и рисует. Так закреп «выкл» скрывает значок и при включённом
//! выборе человека, чего не дал бы запасной вариант «снимок ИЛИ закреп».

/// Действующее состояние значка «Debug».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugBadgeVisibility {
    /// Журнал или запись RAW-сцены действуют: значок показан.
    Shown,
    /// Оба выключены (по умолчанию, пока приложение ничего не сообщило).
    #[default]
    Hidden,
}

impl DebugBadgeVisibility {
    /// Показан ли значок.
    pub const fn is_shown(self) -> bool {
        matches!(self, Self::Shown)
    }

    /// Значок по действующей группе «Debug» (с закрепом запуска поверх выбора человека).
    pub const fn of_effective(debug: settings_contract::DebugSettings) -> Self {
        if debug.shows_debug_badge() {
            Self::Shown
        } else {
            Self::Hidden
        }
    }
}

#[cfg(test)]
mod tests {
    use settings_contract::{DebugSettings, FlightRecorderSwitch, RawSceneSwitch};

    use super::*;

    #[test]
    fn the_badge_follows_the_effective_journal_and_scene_switches() {
        let cases = [
            (
                FlightRecorderSwitch::Off,
                RawSceneSwitch::Off,
                DebugBadgeVisibility::Hidden,
            ),
            (
                FlightRecorderSwitch::On,
                RawSceneSwitch::Off,
                DebugBadgeVisibility::Shown,
            ),
            (
                FlightRecorderSwitch::Off,
                RawSceneSwitch::On,
                DebugBadgeVisibility::Shown,
            ),
            (
                FlightRecorderSwitch::On,
                RawSceneSwitch::On,
                DebugBadgeVisibility::Shown,
            ),
        ];
        for (journal, scene, expected) in cases {
            let debug = DebugSettings {
                flight_recorder: journal,
                raw_scene: scene,
                ..DebugSettings::default()
            };

            assert_eq!(
                DebugBadgeVisibility::of_effective(debug),
                expected,
                "{journal:?} / {scene:?}"
            );
        }
    }

    #[test]
    fn until_the_app_says_otherwise_the_badge_is_hidden() {
        assert!(!DebugBadgeVisibility::default().is_shown());
    }
}
