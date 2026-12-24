//! Оболочка настольной сборки: пара к установке `android-shell`, но вместо JNI — заглушки ПК с журналом прогона.
//!
//! Сборка зовёт [`DesktopShellPlatform::install`] в той же точке запуска, что на телефоне. Оболочка отдаёт:
//! очередь событий (её наполняет управление настольной сборкой: окно, мышь, клавиши), службы под нейтральными
//! трейтами (заглушки `stubs`), такт экрана ([`crate::vsync::DesktopVsync`]), ввод текста окном инструмента и
//! файловый склад снимков в папке настольной сборки (E158).
//!
//! Чего на ПК нет, то честно отвечает «нет» и пишет строку в журнал прогона (E54, E156): вибрация, звук затвора,
//! галерея. Снимок настоящий: JPEG — кодом на Rust, HEIC — программой `heif-enc` ([`crate::still`]). Видео пишет кодер
//! `ffmpeg` (`sim-12`, модуль [`crate::recorder`]). Движение, нагрев и звук микрофона
//! даёт источник кадров ([`camera_source::SourceServices`]); чего у него нет, заменяет прежняя заглушка.

use std::path::PathBuf;
use std::sync::Arc;

use android_shell::config::ShellConfig;
use android_shell::still_orphan_sweep::OrphanSweepReport;
use camera_source::{NoticeBoard, SourceServices};
use fasticamera::app_assembly::{
    InstalledShell, PowerJournalSources, SceneShellPorts, ShellInstallFailure, ShellPlatform, StillShellPorts,
};
use fasticamera::scenario::observing::{PlatformFacts, ShellServices, ThermalListenerReport};
use fasticamera::still_runtime::OrphanSweepSource;
use fasticamera::video_recording::VideoStillPlatformServices;
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::event_queue::ShellEventReceiver;
use shell_contract::motion::MotionSource;
use shell_contract::thermal::ThermalSource;
use shell_contract::time_source::SharedTimeSource;

use crate::recorder::DesktopVideoRecorder;
use crate::run_journal::RunJournal;
use crate::still::heif_config::DesktopStillConfig;
use crate::stubs::commands::{DesktopShellCommands, PermissionPolicyHandle};
use crate::stubs::diagnostics::DesktopDiagnostics;
use crate::stubs::haptics::DesktopHaptics;
use crate::stubs::media_store::{DesktopMediaStore, sweep_orphan_drafts_recorded};
use crate::stubs::operator_prompt::DesktopOperatorPrompts;
use crate::stubs::refusal::CommandRefusals;
use crate::stubs::sensors::{DesktopMotion, DesktopSceneSensors};
use crate::stubs::silent_audio::SilentAudioCapture;
use crate::stubs::sound::DesktopShutterSound;
use crate::stubs::still_encoders::{DesktopHeifEncoder, DesktopJpegCompressor};
use crate::stubs::thermal_power::{DesktopPowerSources, DesktopThermal};
use crate::text_input::DesktopTextInput;
use crate::vsync::DesktopVsync;

/// Почему слушателя нагрева нет: нагрев телефона может дать только источник кадров.
const NO_THERMAL_LISTENER: &str = "на ПК нет датчика нагрева телефона, а источник кадров его не даёт";

/// Всё, из чего оболочка собирается при установке. Создаёт запуск: общие журнал, очередь и политика разрешений.
pub struct DesktopShellPlatform {
    /// Читающая половина очереди событий; пишущая — у управления настольной сборкой.
    pub events: ShellEventReceiver,
    /// Отказы команд: журнал прогона и событие `PlatformCommandFailed` в ту же очередь.
    pub refusals: CommandRefusals,
    /// Разрешение камеры по команде («выдано» по умолчанию).
    pub permission: PermissionPolicyHandle,
    /// Такт экрана ПК.
    pub vsync: Arc<DesktopVsync>,
    /// Ввод текста окном инструмента.
    pub text_input: Arc<DesktopTextInput>,
    /// Счётчики оболочки (очередь событий, отказы платформы).
    pub diagnostics: Arc<DesktopDiagnostics>,
    /// Папка снимков настольной сборки.
    pub photos_dir: PathBuf,
    /// Приёмник записи (его отчёты читает запуск).
    pub video_recorder: Arc<DesktopVideoRecorder>,
    /// Датчики и звук источника кадров; пусто — источника нет.
    pub source_services: SourceServices,
    /// Настройки снимка ПК (секция `still` конфига).
    pub still: DesktopStillConfig,
    /// Доска пометок: на неё службы пишут, чего не исполнили.
    pub notices: NoticeBoard,
    /// Часы приложения: по ним идёт тихий звук, когда своего звука у источника нет.
    pub time: SharedTimeSource,
}

impl ShellPlatform for DesktopShellPlatform {
    fn install(self: Box<Self>, config: &ShellConfig) -> Result<InstalledShell, ShellInstallFailure> {
        let validated = config
            .clone()
            .validate()
            .map_err(ShellInstallFailure::from_platform_error)?;
        let Self {
            events,
            refusals,
            permission,
            vsync,
            text_input,
            diagnostics,
            photos_dir,
            video_recorder,
            source_services,
            still,
            notices,
            time,
        } = *self;
        let journal = refusals.journal().clone();
        // Черновики прошлого запуска убираются при установке, как Kotlin убирает сирот MediaStore на старте.
        let orphan_sweep = Arc::new(DesktopOrphanSweep::run(&photos_dir, &journal));
        let power = Arc::new(DesktopPowerSources::new(journal.clone()));
        let still_store = Arc::new(DesktopMediaStore::new(photos_dir.clone(), journal.clone()));
        let heif = Arc::new(DesktopHeifEncoder::new(journal.clone(), still).with_notices(notices.clone()));
        let jpeg = Arc::new(DesktopJpegCompressor::new(journal.clone()));
        let shutter_sound = Arc::new(DesktopShutterSound::new(refusals.clone()));
        let SourceServices { motion, thermal, audio } = source_services;
        let facts = Arc::new(DesktopFacts {
            thermal: match &thermal {
                Some(_) => ThermalListenerReport::Registered,
                None => ThermalListenerReport::Failed {
                    reason: NO_THERMAL_LISTENER.to_owned(),
                },
            },
        });
        let motion: Arc<dyn MotionSource> = match motion {
            Some(motion) => motion,
            None => Arc::new(DesktopMotion::new(journal.clone())),
        };
        let thermal: Arc<dyn ThermalSource> = match thermal {
            Some(thermal) => thermal,
            None => Arc::new(DesktopThermal::new(journal.clone())),
        };
        let audio: Arc<dyn AudioCaptureService> = match audio {
            Some(audio) => audio,
            None => Arc::new(SilentAudioCapture::new(journal.clone(), notices, time)),
        };
        Ok(InstalledShell {
            events,
            services: ShellServices {
                commands: Arc::new(DesktopShellCommands::new(refusals.clone(), permission)),
                haptics: Arc::new(DesktopHaptics::new(journal.clone())),
                operator_prompt: Arc::new(DesktopOperatorPrompts::new(journal.clone())),
                motion,
                thermal,
                diagnostics,
                vsync,
                facts,
                power: power.clone(),
                video_probe: None,
                video_recorder: Some(video_recorder),
                audio_capture: Some(audio),
                shutter_sound: Some(shutter_sound.clone()),
                // Фото во время записи — свой экземпляр склада, как на телефоне (E150).
                video_still: Some(VideoStillPlatformServices {
                    media_store: Arc::new(DesktopMediaStore::new(photos_dir, journal.clone())),
                    heif: heif.clone(),
                    jpeg: jpeg.clone(),
                }),
                // Выбор папки USB/SAF на ПК не подключён: экран получит отказ платформы, а не тишину.
                saf_storage: None,
            },
            power_journal: PowerJournalSources {
                battery_state: power.clone(),
                battery_samples: power,
            },
            text_input,
            default_gyro_request: validated.default_gyro_request,
            scene: SceneShellPorts {
                sensors: Arc::new(DesktopSceneSensors::new(journal)),
                audio_capture: None,
            },
            still: StillShellPorts {
                store: still_store,
                heif,
                jpeg,
                shutter_sound,
                orphan_sweep,
            },
        })
    }
}

/// Факты платформы ПК: вибромотора нет; слушатель нагрева есть, только если нагрев даёт источник.
struct DesktopFacts {
    thermal: ThermalListenerReport,
}

impl PlatformFacts for DesktopFacts {
    fn thermal_listener(&self) -> ThermalListenerReport {
        self.thermal.clone()
    }

    fn has_vibrator(&self) -> bool {
        false
    }
}

/// Итог уборки черновиков склада, выполненной при установке оболочки.
struct DesktopOrphanSweep {
    report: OrphanSweepReport,
}

impl DesktopOrphanSweep {
    fn run(photos_dir: &std::path::Path, journal: &RunJournal) -> Self {
        let report = match sweep_orphan_drafts_recorded(photos_dir, journal) {
            Ok(count) => OrphanSweepReport::Removed {
                count: u32::try_from(count).unwrap_or(u32::MAX),
            },
            Err(error) => OrphanSweepReport::Failed {
                reason: error.to_string(),
            },
        };
        Self { report }
    }
}

impl OrphanSweepSource for DesktopOrphanSweep {
    fn orphan_sweep_report(&self) -> OrphanSweepReport {
        self.report.clone()
    }
}
