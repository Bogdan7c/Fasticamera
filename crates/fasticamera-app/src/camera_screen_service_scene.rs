//! Вопросы сценариев к RAW-сцене через границу [`CameraScreenService`] (sim-04): включена ли сцена и где лежит каталог.
//!
//! Сценарий `video-budget` снимает сцену ТЕМ ЖЕ нажатием `Record`, что и видео, поэтому ему нужно знать только две
//! вещи: какое значение тумблера «RAW Scene» ДЕЙСТВУЕТ сейчас (то же, что читают остальные потребители) и где сцены
//! лежат на накопителе. Сервис отвечает намерениями, а не отдаёт хранилище и каталог целиком.

use std::path::Path;

use settings_contract::RawSceneSwitch;

use super::CameraScreenService;
use crate::scene_recording::RawSceneSection;
use crate::scene_recording::SceneClosingReport;

impl CameraScreenService {
    /// ДЕЙСТВУЮЩЕЕ значение тумблера «RAW Scene»: закреп запуска (`--raw-scene` приёмки) сильнее выбора человека, как у
    /// остальных потребителей (драйвер видео, журнал, потоки кадров). Без подключённых настроек сцена выключена: такая
    /// сборка не может ни хранить выбор, ни снимать сцену.
    pub fn effective_raw_scene_switch(&self) -> RawSceneSwitch {
        let Some(settings) = &self.settings else {
            return RawSceneSwitch::Off;
        };
        settings
            .store
            .launch_pins()
            .raw_scene_over(settings.store.snapshot().settings.debug.raw_scene)
    }

    /// Действующие настройки сцены (секция `raw_scene` запуска); `None` — платформа сцен не подключена.
    pub fn raw_scene_section(&self) -> Option<&RawSceneSection> {
        self.scene_recording.as_ref().map(|wiring| &wiring.config)
    }

    /// Корень каталога сцен на накопителе; `None` — платформа сцен не подключена (сцену снять нечем).
    pub fn raw_scene_directory(&self) -> Option<&Path> {
        self.scene_recording.as_ref().map(|wiring| wiring.catalog.root())
    }

    /// Итог закрытия сцены с этим номером (он же имя её каталога): причина конца, последний снимок рекордера, цена
    /// стадий и счёт датчиков. `None` — службу сцен не подключали или такую сцену она не закрывала (не началась,
    /// приложение убито): тогда цена «не измерена», а не нули.
    pub fn raw_scene_closing(&self, scene_id: &str) -> Option<SceneClosingReport> {
        self.scene_recording.as_ref()?.closings.report_for(scene_id)
    }
}

#[cfg(test)]
mod tests {
    use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
    use settings_contract::SettingChange;

    use super::*;
    use crate::app_settings::SettingsWiring;
    use crate::camera_screen_config::CameraScreenConfig;
    use crate::still_plan_settings::StillPlanSettingsSource;

    /// Сервис с настройками в памяти; `pin` — закреп запуска `--raw-scene` (`None` — запуск без флага).
    fn service_with_pin(pin: Option<RawSceneSwitch>) -> (CameraScreenService, SettingsStore) {
        let config = StoreConfig {
            mode: StoreMode::InMemory,
            launch_pins: LaunchPins {
                raw_scene: pin,
                ..LaunchPins::default()
            },
            ..StoreConfig::default()
        };
        let store = SettingsStore::open(&std::env::temp_dir(), &config, LegacyWhiteSource::UnavailableThisRun)
            .expect("настройки в памяти открываются")
            .store;
        let wiring = SettingsWiring {
            store: store.clone(),
            still_plan: StillPlanSettingsSource::default(),
            flight_recorder: crate::flight_recorder::FlightRecorderLink::unavailable("в тесте журнал не подключён"),
            scene_stream: None,
        };
        (
            CameraScreenService::new(CameraScreenConfig::default()).with_settings(wiring),
            store,
        )
    }

    #[test]
    fn a_service_without_settings_reports_the_scene_off_and_no_directory() {
        let service = CameraScreenService::new(CameraScreenConfig::default());

        assert_eq!(service.effective_raw_scene_switch(), RawSceneSwitch::Off);
        assert_eq!(service.raw_scene_directory(), None);
    }

    #[test]
    fn the_effective_switch_is_the_launch_pin_over_the_owner_choice_and_does_not_touch_the_stored_choice() {
        let cases = [
            (None, RawSceneSwitch::Off, RawSceneSwitch::Off),
            (None, RawSceneSwitch::On, RawSceneSwitch::On),
            (Some(RawSceneSwitch::On), RawSceneSwitch::Off, RawSceneSwitch::On),
            (Some(RawSceneSwitch::Off), RawSceneSwitch::On, RawSceneSwitch::Off),
        ];
        for (pin, chosen, effective) in cases {
            let (service, store) = service_with_pin(pin);
            if chosen.is_on() {
                store.apply(SettingChange::DebugRawScene(chosen));
            }

            assert_eq!(
                service.effective_raw_scene_switch(),
                effective,
                "закреп {pin:?} / выбор {chosen:?}"
            );
            assert_eq!(
                store.snapshot().settings.debug.raw_scene,
                chosen,
                "закреп не должен попасть в сохранённый выбор"
            );
        }
    }
}
