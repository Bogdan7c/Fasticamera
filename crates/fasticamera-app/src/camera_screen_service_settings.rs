//! Смена настроек со стороны сценария через границу [`CameraScreenService`].
//!
//! Обычный путь с экрана (`ScreenAction::SettingChangeRequested`) намеренно отклоняется
//! редьюсером, когда страница настроек закрыта: в живом UI пользователь не может менять
//! пункты настроек с закрытой страницей. Сценарию `capture` нужно задать `--dng-mode` и
//! `--denoise-mode` до съёмки на закрытом экране, не открывая страницу настроек и не
//! ломая инвариант редьюсера. Поэтому изменение уходит прямо в хранилище через метод
//! границы [`CameraScreenService::apply_setting_for_scenario`], а исполнитель настроек на
//! ближайших тиках доносит новый снимок до `StillPlanSettingsSource`, видоискателя и экрана.

use app_config::ChangeOutcome;
use settings_contract::{SettingChange, SettingRejected};

use super::CameraScreenService;

/// Итог применения настройки со стороны сценария через границу сервиса экрана.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScenarioSettingOutcome {
    /// Новое значение принято хранилищем настроек.
    Applied,
    /// В хранилище уже было установлено это значение (повторный вызов идемпотентен).
    AlreadyInState,
    /// Хранилище отклонило изменение по доменному ограничению.
    Rejected(SettingRejected),
    /// Хранилище настроек не подключено к сервису экрана.
    SettingsUnavailable,
}

impl CameraScreenService {
    /// Применяет изменение настройки напрямую в хранилище от имени сценария.
    pub fn apply_setting_for_scenario(&self, change: SettingChange) -> ScenarioSettingOutcome {
        let Some(settings) = &self.settings else {
            return ScenarioSettingOutcome::SettingsUnavailable;
        };
        match settings.store.apply(change) {
            ChangeOutcome::Applied(_) => ScenarioSettingOutcome::Applied,
            ChangeOutcome::AlreadyInState => ScenarioSettingOutcome::AlreadyInState,
            ChangeOutcome::Rejected(reason) => ScenarioSettingOutcome::Rejected(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
    use settings_contract::{DenoiseModeSetting, DngModeSetting, SettingChange};

    use super::*;
    use crate::app_settings::SettingsWiring;
    use crate::camera_screen_config::CameraScreenConfig;
    use crate::still_plan_settings::StillPlanSettingsSource;

    fn service_with_in_memory_settings() -> (CameraScreenService, SettingsStore) {
        let config = StoreConfig {
            mode: StoreMode::InMemory,
            ..StoreConfig::default()
        };
        let store = SettingsStore::open(&std::env::temp_dir(), &config, LegacyWhiteSource::UnavailableThisRun)
            .expect("in-memory настройки открываются")
            .store;
        let wiring = SettingsWiring {
            store: store.clone(),
            still_plan: StillPlanSettingsSource::default(),
            flight_recorder: crate::flight_recorder::FlightRecorderLink::unavailable("в тесте журнал не подключён"),
            scene_stream: None,
        };
        let service = CameraScreenService::new(CameraScreenConfig::default()).with_settings(wiring);
        (service, store)
    }

    #[test]
    fn absent_settings_reports_settings_unavailable() {
        let service = CameraScreenService::new(CameraScreenConfig::default());
        assert_eq!(
            service.apply_setting_for_scenario(SettingChange::DngMode(DngModeSetting::Cleaned)),
            ScenarioSettingOutcome::SettingsUnavailable
        );
    }

    #[test]
    fn applies_dng_and_denoise_settings_and_keeps_neighboring_fields_intact() {
        let (service, store) = service_with_in_memory_settings();
        let before = store.snapshot().settings.clone();

        assert_eq!(
            service.apply_setting_for_scenario(SettingChange::DngMode(DngModeSetting::Cleaned)),
            ScenarioSettingOutcome::Applied
        );
        assert_eq!(
            service.apply_setting_for_scenario(SettingChange::DngMode(DngModeSetting::Cleaned)),
            ScenarioSettingOutcome::AlreadyInState
        );
        assert_eq!(
            service.apply_setting_for_scenario(SettingChange::DenoisePhotoMode(DenoiseModeSetting::Off)),
            ScenarioSettingOutcome::Applied
        );
        assert_eq!(
            service.apply_setting_for_scenario(SettingChange::DenoisePreviewMode(DenoiseModeSetting::Bilateral3x3)),
            ScenarioSettingOutcome::Applied
        );

        let after = &store.snapshot().settings;
        assert_eq!(after.photo.dng_mode, DngModeSetting::Cleaned);
        assert_eq!(after.denoise.photo_mode, DenoiseModeSetting::Off);
        assert_eq!(after.denoise.preview_mode, DenoiseModeSetting::Bilateral3x3);
        // Соседние настройки не должны сдвигаться.
        assert_eq!(after.photo.format, before.photo.format);
        assert_eq!(after.photo.heif_quality, before.photo.heif_quality);
        assert_eq!(after.denoise.image_alignment, before.denoise.image_alignment);
    }
}
