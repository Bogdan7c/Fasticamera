//! Запуск настроек: порядок открытия и стартовые значения получателей. Всё доставляется при СБОРКЕ приложения,
//! до первого кадра: получатель стартует уже с выбором человека, а не получает его командой после.
//!
//! # Порядок (его держит `shell_wiring::ensure_installed`, а решения — здесь)
//! 1. память белой (`white.json`) — ПЕРВОЙ: её правило и скорость слежения переносятся в настройки один раз;
//! 2. хранилище настроек (`settings.json`) — с переносом, только если память белой в этом запуске есть и прочиталась
//!    ([`LegacyWhiteSource`]); запуск без памяти (приёмка, `white_memory = none`) НЕ сжигает перенос навсегда;
//! 3. пресет при запуске ([`super::startup_preset`]) — до рендера, чтобы вид действовал с первого кадра;
//! 4. рендер получает коррекцию виньетирования и частоту замера автоматики из настроек, камера — защиту от мерцания, исполнителя экспозиции,
//!    правило возврата и скорость слежения (через стартовые части памяти белой), снимок — план из настроек.
//!
//! Приоритет исполнителя экспозиции: параметр запуска `exposure_controller` (если дан) сильнее настройки
//! `advanced.metering`: приёмка и замеры сравнивают оба исполнителя независимо от выбора владельца.

use std::sync::Arc;

use app_config::{LaunchPins, LegacyWhiteChoices, LegacyWhiteSource, LoadOutcome, SettingsStore, StoreConfig};
use camera_core::white::{NoWhiteMemory, WhiteMemoryLoad};
use settings_contract::{DebugSettings, RawSceneSwitch, SettingsSnapshot, SettingsWarning};

use super::translate::{
    denoise_config_of, exposure_controller_of, flicker_policy_of, follow_speed_of, lens_shading_config_of,
    low_light_priority_of, on_return_of, resume_rule_of, statistics_period_of,
};
use super::white_adapter::SettingsOwnedWhiteMemory;
use crate::app_directory::AppDirectory;
use crate::runtime_config::RuntimeConfig;
use crate::white_memory::{WhiteMemoryHandoff, WhiteMemoryMode, WhiteMemoryParts, open_white_memory};

const LOG_TARGET: &str = "fasticamera::settings";

/// Всё, что запуск настроек даёт composition root.
pub struct AppSettingsStartup {
    /// Владелец значений (дёшево клонируется).
    pub store: SettingsStore,
    /// Как прошла загрузка `settings.json`.
    pub load_outcome: LoadOutcome,
    /// Снимок на момент открытия: по нему собраны стартовые значения получателей.
    pub snapshot: Arc<SettingsSnapshot>,
    /// Память белой для движка: правило и скорость уже из настроек, запись правила отобрана (см. адаптер).
    pub white_memory: WhiteMemoryHandoff,
    /// Конфиг приложения с наложенными настройками: рендер, камера и снимок читают его вместо исходного.
    pub config: RuntimeConfig,
}

impl AppSettingsStartup {
    /// Группа «Debug» с ДЕЙСТВУЮЩИМ тумблером «RAW Scene»: закреп запуска поверх выбора человека. Её надо отдавать
    /// журналу и остальным потребителям на старте вместо `snapshot.settings.debug`: снимок закреп не содержит.
    pub fn effective_debug(&self) -> DebugSettings {
        self.store.launch_pins().debug_over(self.snapshot.settings.debug)
    }

    /// Действующий тумблер «RAW Scene» на старте (закреп запуска сильнее выбора человека).
    pub fn effective_raw_scene_switch(&self) -> RawSceneSwitch {
        self.effective_debug().raw_scene
    }
}

/// Открывает настройки и собирает стартовые значения получателей (шаги 1, 2 и 4 порядка; шаг 3 — отдельно).
pub fn open_app_settings(
    directory: &AppDirectory,
    config: &RuntimeConfig,
) -> Result<AppSettingsStartup, app_config::ConfigError> {
    // 1. Память белой первой: перенос читает её правило и скорость до того, как мы их перезапишем настройками.
    let mut white = open_white_memory(directory, &config.camera().white_memory);
    let legacy = legacy_white_source(config.camera().white_memory.mode, &white.parts);

    // 2. Хранилище настроек.
    let opened = SettingsStore::open(directory.path(), config.app_config(), legacy)?;
    let snapshot = opened.store.snapshot();
    log_startup(&opened.outcome, &snapshot, legacy, config.app_config());

    // 4а. Память белой для движка: правило и скорость — из настроек; правило в white.json больше не пишется.
    hand_white_choices_to_engine(&mut white.parts, &snapshot);

    // 4б. Конфиг с наложенным выбором человека.
    let mut effective = config.clone();
    overlay_user_settings(&mut effective, &snapshot, opened.store.launch_pins());

    Ok(AppSettingsStartup {
        store: opened.store,
        load_outcome: opened.outcome,
        snapshot,
        white_memory: WhiteMemoryHandoff::holding(white),
        config: effective,
    })
}

/// Что взять из памяти белой для разового переноса. «Есть» — только когда режим памяти `file` и она прочиталась:
/// режим `none` отдаёт пустые части, по которым «нет памяти» от «человек ничего не выбирал» не отличить.
fn legacy_white_source(mode: WhiteMemoryMode, parts: &WhiteMemoryParts) -> LegacyWhiteSource {
    let readable = match (&mode, &parts.load) {
        (WhiteMemoryMode::None, _) => false,
        (WhiteMemoryMode::File, WhiteMemoryLoad::Unreadable { .. }) => false,
        (WhiteMemoryMode::File, WhiteMemoryLoad::NothingRemembered | WhiteMemoryLoad::Remembered(_)) => true,
    };
    if !readable {
        return LegacyWhiteSource::UnavailableThisRun;
    }
    LegacyWhiteSource::Available(LegacyWhiteChoices {
        on_return: parts.resume_rule.map(on_return_of),
        // Скорость в `white.json` — миллисекунды движка; настройки сами округлят до ближайшей ступени.
        follow_transition_ms: parts.follow.speed.and_then(|speed| u32::try_from(speed.millis()).ok()),
    })
}

/// Кладёт выбор человека в стартовые части памяти белой и отбирает у памяти запись правила. Режим слежения («Auto»)
/// и последняя белая остаются как были: это память камеры, а не настройки.
fn hand_white_choices_to_engine(parts: &mut WhiteMemoryParts, snapshot: &SettingsSnapshot) {
    let white = snapshot.settings.white;
    parts.resume_rule = Some(resume_rule_of(white.on_return));
    parts.follow.speed = Some(follow_speed_of(white.follow_speed));
    let original = std::mem::replace(&mut parts.memory, Box::new(NoWhiteMemory));
    parts.memory = Box::new(SettingsOwnedWhiteMemory::new(original));
}

/// Накладывает настройки на конфиг: коррекция виньетирования видоискателя, защита от мерцания (политика нашего AE и
/// частота сети — её читают оба исполнителя экспозиции), исполнитель экспозиции (параметр запуска сильнее) и частота
/// замера автоматики (закрепление запуска `pins` сильнее настройки).
fn overlay_user_settings(config: &mut RuntimeConfig, snapshot: &SettingsSnapshot, pins: LaunchPins) {
    let settings = &snapshot.settings;
    let (render, camera) = config.sections_for_user_settings();
    render.viewfinder.lens_shading =
        lens_shading_config_of(settings.advanced.lens_shading, render.viewfinder.lens_shading);
    render.viewfinder.denoise = denoise_config_of(settings.denoise);
    // Частота замера: на старте рендер получает действующее значение (закрепление запуска или выбор человека), а на
    // ходу то же значение держит исполнитель настроек экрана (`SettingsRuntime`), спрашивая то же `LaunchPins`.
    render.viewfinder.auto_exposure.statistics_every_n_frames =
        statistics_period_of(pins.metering_period_over(settings.advanced.metering_period)).get();
    let (policy, mains) = flicker_policy_of(settings.exposure.flicker, camera.android.mains_frequency);
    camera.engine.three_a.exposure.flicker = policy;
    camera.engine.three_a.exposure.low_light_priority = low_light_priority_of(
        settings.exposure.low_light_priority,
        settings.exposure.low_light_iso_threshold,
    );
    camera.engine.three_a.exposure.photo_auto_max_shutter_ms = settings.exposure.low_light_max_shutter.duration_ms();
    camera.android.mains_frequency = mains;
    // Параметр запуска (если дан) остаётся; иначе решает настройка «Экспонометрия».
    let controller = camera
        .exposure_controller
        .unwrap_or_else(|| exposure_controller_of(settings.advanced.metering));
    camera.exposure_controller = Some(controller);
}

/// Исход загрузки и предупреждения — в журнал (владелец должен узнать, что с его файлом).
fn log_startup(outcome: &LoadOutcome, snapshot: &SettingsSnapshot, legacy: LegacyWhiteSource, store: &StoreConfig) {
    tracing::info!(
        target: LOG_TARGET,
        ?outcome,
        mode = ?store.mode,
        legacy_white = ?legacy,
        persistence = ?snapshot.persistence,
        "настройки открыты"
    );
    for warning in &snapshot.warnings {
        match warning {
            SettingsWarning::LegacyWhiteImported {
                on_return,
                follow_speed,
            } => {
                tracing::info!(target: LOG_TARGET, ?on_return, ?follow_speed, "выбор белого перенесён из white.json в настройки");
            }
            other => tracing::warn!(target: LOG_TARGET, warning = ?other, "предупреждение настроек при запуске"),
        }
    }
}
