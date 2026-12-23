//! Связь экрана камеры со службой видеозаписи [`VideoControlService`]: одна служба на приложение, экран
//! подключается к ней при каждой установке.
//!
//! Служба создаётся при первой установке экрана, когда в окружении есть служба записи платформы, и живёт,
//! пока живёт `CameraScreenService` (то есть до выключения маршрутизатора). Переустановка экрана (рендер снял
//! экран, сценарий) НЕ создаёт второй рекордер и НЕ обрывает запись: свежий экран подключается к той же службе.

use std::sync::Arc;

use shell_contract::still_media::ShutterSoundService;
use video_contract::{VideoDeviceLimits, VideoStopReason};

use crate::app_settings::SettingsWiring;
use crate::camera_screen_service::ScreenEnvironment;
use crate::camera_screen_video::{RecordedVideoJournal, VideoPortContext, VideoScreenPort};
use crate::scene_recording::{
    CameraWhiteSource, NoCameraWhiteSource, RenderStatusLink, SceneCleaner, SceneRecordingService,
    SceneRecordingWiring, SceneWhiteSource,
};
use crate::video_control::{AppPresence, VideoControlService, VideoControlTiming, VideoRecorderDriver};
use crate::video_recording::{ProductVideoRecorder, VideoInterruptSignal};

const LOG_TARGET: &str = "fasticamera::camera_screen";
const OWN_DSP_AUDIO_OFFSET_NS: i64 = 0;
const VENDOR_AUDIO_OFFSET_NS: i64 = -82_000_000;

/// Состояние службы видеозаписи в сервисе экрана.
enum VideoControlSlot {
    /// Служба ещё не создавалась (экран не ставился).
    NotStarted,
    /// Службы нет: в окружении нет записи видео или поток не запустился (причина — в журнале).
    Unavailable,
    /// Служба работает.
    Running(VideoControlService),
}

/// Видео-часть сервиса экрана: служба записи, сигнал автосохранения и журнал роликов.
pub(crate) struct ScreenVideoLink {
    control: VideoControlSlot,
    interrupt: VideoInterruptSignal,
    journal: RecordedVideoJournal,
    timing: VideoControlTiming,
    /// Ручка очистки RAW-сцен: берётся у драйвера при создании службы, переживает переустановку экрана.
    scene_cleaner: Option<SceneCleaner>,
}

impl ScreenVideoLink {
    #[cfg(not(target_os = "android"))]
    pub(crate) fn state_probe(&self) -> Option<crate::video_control::VideoStateProbe> {
        match &self.control {
            VideoControlSlot::Running(service) => Some(service.state_probe()),
            VideoControlSlot::NotStarted | VideoControlSlot::Unavailable => None,
        }
    }

    pub(crate) fn new() -> Self {
        Self {
            control: VideoControlSlot::NotStarted,
            interrupt: VideoInterruptSignal::new(),
            journal: RecordedVideoJournal::default(),
            timing: VideoControlTiming::default(),
            scene_cleaner: None,
        }
    }

    /// Очистка закрытых RAW-сцен (`None` — служба ещё не создана или сцены в сборке не снимаются).
    pub(crate) fn scene_cleaner(&self) -> Option<SceneCleaner> {
        self.scene_cleaner.clone()
    }

    pub(crate) fn interrupt(&self) -> VideoInterruptSignal {
        self.interrupt.clone()
    }

    pub(crate) fn journal(&self) -> &RecordedVideoJournal {
        &self.journal
    }

    /// Подключает свежий экран к службе (создавая её при первом вызове). `None` — видеозаписи в сборке нет.
    pub(crate) fn attach_screen(
        &mut self,
        env: &ScreenEnvironment<'_>,
        shutter_sound: Arc<dyn ShutterSoundService>,
        settings: Option<&SettingsWiring>,
        scene_wiring: Option<&SceneRecordingWiring>,
    ) -> Option<Box<dyn VideoScreenPort>> {
        let interrupt = self.interrupt.clone();
        let journal = self.journal.clone();
        // Журнал «чёрный ящик» для записи: ссылка идёт вместе с настройками; без настроек (сценарии) журнала нет.
        let recording_journal = settings
            .map(|wiring| wiring.flight_recorder.recording_journal())
            .unwrap_or_default();
        self.attach_screen_with(
            || build_driver(env, shutter_sound, interrupt, journal, recording_journal, scene_wiring),
            settings,
        )
    }

    /// Подключение экрана с явной сборкой драйвера: служба создаётся один раз, дальше — только новое подключение.
    fn attach_screen_with(
        &mut self,
        build_driver: impl FnOnce() -> Option<VideoRecorderDriver>,
        settings: Option<&SettingsWiring>,
    ) -> Option<Box<dyn VideoScreenPort>> {
        if matches!(self.control, VideoControlSlot::NotStarted) {
            let driver = build_driver();
            self.scene_cleaner = driver.as_ref().and_then(VideoRecorderDriver::scene_cleaner);
            self.control = self.start_control(driver, initial_context(settings));
        }
        match &self.control {
            VideoControlSlot::Running(service) => Some(Box::new(service.attach_screen())),
            VideoControlSlot::NotStarted | VideoControlSlot::Unavailable => None,
        }
    }

    /// Приложение свернули: активная запись сохраняется (`A2`), старт и опрос носителя запрещены.
    pub(crate) fn app_paused(&self) {
        self.interrupt.request_stop(VideoStopReason::LifecycleInterrupted);
        if let VideoControlSlot::Running(service) = &self.control {
            service.set_app_presence(AppPresence::Background);
        }
    }

    /// Приложение снова на экране: носитель перепроверяется.
    pub(crate) fn app_resumed(&self) {
        if let VideoControlSlot::Running(service) = &self.control {
            service.set_app_presence(AppPresence::Foreground);
        }
    }

    /// Состояние записи службы (`Idle`, если службы нет): для порядка паузы приложения — камеру отпускают,
    /// когда запись дописана.
    pub(crate) fn recording_state(&self) -> video_contract::RecordingState {
        match &self.control {
            VideoControlSlot::Running(service) => service.recording_state(),
            VideoControlSlot::NotStarted | VideoControlSlot::Unavailable => video_contract::RecordingState::Idle,
        }
    }

    /// Держит ли служба взвод превью видео (`Released`, если службы нет).
    pub(crate) fn preview_hold(&self) -> crate::video_control::PreviewHold {
        match &self.control {
            VideoControlSlot::Running(service) => service.preview_hold(),
            VideoControlSlot::NotStarted | VideoControlSlot::Unavailable => crate::video_control::PreviewHold::Released,
        }
    }

    /// Экран снят на время сценария: сценарий приносит свой рекордер, поэтому активная запись службы
    /// сохраняется штатным путём (тот же сигнал, что при сворачивании).
    pub(crate) fn screen_suspended(&self) {
        self.interrupt.request_stop(VideoStopReason::LifecycleInterrupted);
    }

    fn start_control(
        &self,
        driver: Option<VideoRecorderDriver>,
        initial_context: VideoPortContext,
    ) -> VideoControlSlot {
        let Some(driver) = driver else {
            return VideoControlSlot::Unavailable;
        };
        match VideoControlService::spawn(driver, initial_context, self.timing) {
            Ok(service) => VideoControlSlot::Running(service),
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, "служба видеозаписи не запустилась: видео недоступно");
                VideoControlSlot::Unavailable
            }
        }
    }
}

/// Начальный контекст службы: настройки видео и формат фото из хранилища (если оно есть).
fn initial_context(settings: Option<&SettingsWiring>) -> VideoPortContext {
    let Some(settings) = settings else {
        return VideoPortContext::default();
    };
    let snapshot = settings.store.snapshot();
    VideoPortContext {
        settings: snapshot.settings.video.clone(),
        photo_format: snapshot.settings.photo.format,
        // Действующее значение: закреп запуска (`--raw-scene`) поверх выбора человека, снимок его не содержит.
        raw_scene: settings
            .store
            .launch_pins()
            .raw_scene_over(snapshot.settings.debug.raw_scene),
        reference_frames: snapshot.settings.debug.reference_frames,
        ..VideoPortContext::default()
    }
}

/// Собирает исполнитель команд над продуктовым рекордером, если в окружении есть служба записи видео.
fn build_driver(
    env: &ScreenEnvironment<'_>,
    shutter_sound: Arc<dyn ShutterSoundService>,
    interrupt_signal: VideoInterruptSignal,
    journal: RecordedVideoJournal,
    recording_journal: crate::flight_recorder::RecordingJournal,
    scene_wiring: Option<&SceneRecordingWiring>,
) -> Option<VideoRecorderDriver> {
    let recorder_service = env.services.video_recorder.as_ref()?.clone();
    let mut recorder = ProductVideoRecorder::new(
        recorder_service,
        Arc::clone(&env.services.haptics),
        shutter_sound,
        env.gpu.render_control(),
        Arc::clone(env.time),
    )
    .with_video_pool_demand_control(env.camera.raw_stream().video_pool_demand_control())
    // Бюджеты задержки стабилизатора — из конфигурации запуска (`stab_budget_*`, сравнение A/B на телефоне).
    .with_video_pool_plan(env.camera.video_pool_plan())
    // Сколько записи ждать кадров замолчавшей камеры (`camera.video_recording`).
    .with_recording_config(env.camera.video_recording_config())
    // Взвод и подключение кодера подтверждаются итогом рендера, а не только доставкой в ящик (D1, P2).
    .with_render_status(Arc::clone(&env.gpu.render))
    .with_interrupt_signal(interrupt_signal)
    // Журнал записи («чёрный ящик»): начало при нажатии «Запись», конец после закрытия файла.
    .with_recording_journal(recording_journal.clone());

    if let Ok(running) = env.camera.running() {
        recorder = recorder.with_camera(running.handle().clone());
    }
    if let Some(audio) = &env.services.audio_capture {
        recorder = recorder.with_audio_capture(Arc::clone(audio));
    }
    // Потоки кадров сцены: взвод видео пересобирает поток под тумблер «RAW Scene» (см. `arming_scene`).
    if let Some(port) = scene_wiring.and_then(|wiring| wiring.stream_port.as_ref()) {
        recorder = recorder.with_scene_stream(Arc::clone(port));
    }
    if let Some(saf) = &env.services.saf_storage {
        recorder = recorder.with_saf_storage(Arc::clone(saf));
    }
    if let Some(still) = &env.services.video_still {
        recorder = recorder.with_still_services(still.clone());
    }
    recorder.set_audio_clock_offsets_ns(OWN_DSP_AUDIO_OFFSET_NS, VENDOR_AUDIO_OFFSET_NS);

    let mut driver = VideoRecorderDriver::new(
        recorder,
        Arc::clone(&env.gpu.render),
        VideoDeviceLimits::oneplus_cph2447(),
    )
    .with_journal(journal);
    // RAW-сцена (sim-04): служба появляется, только если сборка подключила платформу сцен.
    if let Some(wiring) = scene_wiring {
        let render_link = Arc::new(RenderStatusLink::new(
            env.gpu.render_control(),
            Arc::clone(&env.gpu.render),
        ));
        let white: Arc<dyn SceneWhiteSource> = match env.camera.running() {
            Ok(running) => Arc::new(CameraWhiteSource::new(running.handle().clone())),
            Err(_) => Arc::new(NoCameraWhiteSource),
        };
        driver = driver.with_scene_recording(SceneRecordingService::new(
            wiring.clone(),
            render_link,
            white,
            recording_journal,
        ));
    }
    Some(driver)
}

#[cfg(test)]
#[path = "camera_screen_service_video_tests.rs"]
mod tests;
