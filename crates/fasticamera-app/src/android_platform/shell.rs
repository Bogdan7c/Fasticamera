//! Оболочка Android как часть платформы (sim-06): `android-shell` ставится и раздаёт свои службы под нейтральными
//! трейтами. Один объект оболочки (`AndroidShellServices`) стоит за большинством трейтов; отдельные обёртки (видео,
//! звук, снимок) — тонкие и без своего состояния, кроме хранилища снимков (у него свой реестр черновиков).

use std::sync::Arc;

use android_shell::android::{
    AndroidAudioCaptureService, AndroidHeifEncoderService, AndroidJpegCompressor, AndroidMediaStoreService,
    AndroidShellServices, AndroidVideoProbeRecorderService, AndroidVideoRecorderService, ThermalListenerState,
};
use android_shell::config::ShellConfig;
use android_shell::encoder_experiment::EncoderExperiment;
use android_shell::encoder_operating_rate::EncoderOperatingRate;
use android_shell::package_name::PackageName;
use android_shell::still_orphan_sweep::OrphanSweepReport;
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::power::{BatterySampleSource, BatteryStateSource};
use shell_contract::raw_sensor::SceneSensorSource;
use shell_contract::still_media::{MediaStoreService, ShutterSoundService};
use shell_contract::text_input::TextInputService;

use crate::app_assembly::{
    InstalledShell, PowerJournalSources, SceneShellPorts, ShellInstallFailure, ShellPlatform, StillShellPorts,
};
use crate::scenario::observing::{PlatformFacts, ShellServices, ThermalListenerReport};
use crate::still_runtime::OrphanSweepSource;
use crate::video_recording::VideoStillPlatformServices;

/// Оболочка Android: ставится по имени пакета процесса (решение 106: датчики включаются, не дожидаясь Activity).
pub(super) struct AndroidShellPlatform {
    pub package_name: PackageName,
}

impl ShellPlatform for AndroidShellPlatform {
    fn install(self: Box<Self>, config: &ShellConfig) -> Result<InstalledShell, ShellInstallFailure> {
        let handles = android_shell::android::install(config, self.package_name)
            .map_err(ShellInstallFailure::from_platform_error)?;
        let services = handles.services;
        Ok(InstalledShell {
            events: handles.events,
            services: router_services(&services),
            power_journal: PowerJournalSources {
                battery_state: Arc::clone(&services) as Arc<dyn BatteryStateSource>,
                battery_samples: Arc::clone(&services) as Arc<dyn BatterySampleSource>,
            },
            text_input: Arc::clone(&services) as Arc<dyn TextInputService>,
            default_gyro_request: services.default_gyro_request(),
            scene: SceneShellPorts {
                sensors: Arc::clone(&services) as Arc<dyn SceneSensorSource>,
                // Свой экземпляр захвата звука, как и до общей сборки (у видеозаписи — свой).
                audio_capture: Some(
                    Arc::new(AndroidAudioCaptureService::new(&services)) as Arc<dyn AudioCaptureService>
                ),
            },
            still: still_shell_ports(&services),
        })
    }
}

/// Один объект оболочки под всеми нейтральными трейтами маршрутизатора и сценариев.
fn router_services(services: &Arc<AndroidShellServices>) -> ShellServices {
    ShellServices {
        commands: services.clone(),
        haptics: services.clone(),
        operator_prompt: services.clone(),
        motion: services.clone(),
        thermal: services.clone(),
        diagnostics: services.clone(),
        vsync: services.clone(),
        facts: Arc::new(AndroidFacts(Arc::clone(services))),
        power: services.clone(),
        video_probe: Some(Arc::new(AndroidVideoProbeRecorderService::new(services))),
        video_recorder: Some(Arc::new(AndroidVideoRecorderService::new(services))),
        audio_capture: Some(Arc::new(AndroidAudioCaptureService::new(services))),
        shutter_sound: Some(Arc::clone(services) as Arc<dyn ShutterSoundService>),
        // Фото во время записи — своё хранилище (свой реестр черновиков), не то, что у службы снимков.
        video_still: Some(VideoStillPlatformServices {
            media_store: Arc::new(AndroidMediaStoreService::new(services)),
            heif: Arc::new(AndroidHeifEncoderService::new(services)),
            jpeg: Arc::new(AndroidJpegCompressor::new(services)),
        }),
        saf_storage: Some(services.clone()),
    }
}

/// Службы снимка: своё хранилище MediaStore, кодеры, звук затвора и итог уборки сирот того же хранилища.
fn still_shell_ports(services: &Arc<AndroidShellServices>) -> StillShellPorts {
    let store = Arc::new(AndroidMediaStoreService::new(services));
    StillShellPorts {
        store: Arc::clone(&store) as Arc<dyn MediaStoreService>,
        heif: Arc::new(AndroidHeifEncoderService::new(services)),
        jpeg: Arc::new(AndroidJpegCompressor::new(services)),
        shutter_sound: Arc::clone(services) as Arc<dyn ShutterSoundService>,
        orphan_sweep: Arc::new(AndroidOrphanSweep(store)),
    }
}

/// Итог уборки сирот берётся из MediaStore-сервиса оболочки.
struct AndroidOrphanSweep(Arc<AndroidMediaStoreService>);

impl OrphanSweepSource for AndroidOrphanSweep {
    fn orphan_sweep_report(&self) -> OrphanSweepReport {
        self.0.orphan_sweep_report()
    }
}

/// Факты Android-оболочки для отчётов сценариев.
struct AndroidFacts(Arc<AndroidShellServices>);

impl PlatformFacts for AndroidFacts {
    fn thermal_listener(&self) -> ThermalListenerReport {
        match self.0.thermal_listener_state() {
            ThermalListenerState::Registered => ThermalListenerReport::Registered,
            ThermalListenerState::RegistrationFailed { status } => ThermalListenerReport::Failed {
                reason: format!("регистрация отвергнута, код {status}"),
            },
            ThermalListenerState::ManagerUnavailable { reason } => ThermalListenerReport::Failed { reason },
            ThermalListenerState::MonitorThreadFailed { reason } => ThermalListenerReport::Failed {
                reason: format!("поток монитора не создан: {reason}"),
            },
        }
    }

    fn has_vibrator(&self) -> bool {
        self.0
            .haptic_capabilities()
            .is_some_and(|capabilities| capabilities.has_vibrator)
    }

    fn encoder_operating_rate(&self) -> EncoderOperatingRate {
        self.0.encoder_operating_rate()
    }

    fn encoder_experiment(&self) -> EncoderExperiment {
        self.0.encoder_experiment()
    }
}
