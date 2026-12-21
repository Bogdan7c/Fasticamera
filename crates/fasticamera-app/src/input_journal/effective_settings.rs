//! Действующие настройки: выбор человека с применёнными закрепами запуска (E137).
//!
//! `settings.json` хранит ВЫБОР человека; закрепы запуска (`--raw-scene`, `--metering-period`, `--pause-preview`)
//! сильнее выбора, но в файл не попадают (`app_config::LaunchPins`). Действует же именно значение с закрепом, поэтому
//! в сцену и в журнал уходит оно, а список закрепов называет, какие значения не из файла настроек. Одна функция на
//! все места, чтобы запись в журнал, снимок сцены и проверка на телефоне не разошлись.

use app_config::LaunchPins;
use settings_contract::AppSettings;

/// Имя закрепа «частота замера автоматики»: так же называется поле конфига запуска `launch_pins`.
pub const PIN_METERING_PERIOD: &str = "metering_period";
/// Имя закрепа «тумблер RAW Scene».
pub const PIN_RAW_SCENE: &str = "raw_scene";
/// Имя закрепа «тумблер Pause Preview».
pub const PIN_PAUSE_PREVIEW: &str = "pause_preview";

/// Действующие настройки и имена закрепов, которые их определили.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveSettings {
    /// Настройки, какими они действуют: закрепленные пункты уже подменены.
    pub settings: AppSettings,
    /// Имена закрепленных пунктов (порядок стабильный).
    pub pinned: Vec<String>,
}

impl EffectiveSettings {
    /// Применяет закрепы запуска к выбору человека.
    pub fn of(chosen: &AppSettings, pins: &LaunchPins) -> Self {
        let mut settings = chosen.clone();
        settings.advanced.metering_period = pins.metering_period_over(chosen.advanced.metering_period);
        settings.debug = pins.debug_over(chosen.debug);
        Self {
            settings,
            pinned: pinned_names(pins),
        }
    }
}

/// Имена закрепов, заданных запуском. Закреп `Off` тоже закреп (он прячет включённый человеком тумблер).
pub fn pinned_names(pins: &LaunchPins) -> Vec<String> {
    // Деструктуризация без `..`: новый закреп в `LaunchPins` не соберётся, пока ему не придумали имя.
    let LaunchPins {
        metering_period,
        raw_scene,
        pause_preview,
    } = pins;
    let mut names = Vec::new();
    if metering_period.is_some() {
        names.push(PIN_METERING_PERIOD.to_owned());
    }
    if raw_scene.is_some() {
        names.push(PIN_RAW_SCENE.to_owned());
    }
    if pause_preview.is_some() {
        names.push(PIN_PAUSE_PREVIEW.to_owned());
    }
    names
}
