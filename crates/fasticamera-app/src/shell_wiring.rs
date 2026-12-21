//! Сборка оболочки и маршрутизатора (только Android).
//!
//! Composition root: ставит `android-shell`, раздаёт его сервисы через нейтральные трейты
//! запускает поток рендера (решение 31: маршрутизатор отдаёт ему surface), поток камеры и поток маршрутизатора.
//! Решений фич здесь нет.
//!
//! Схема потока кадров (сессия 05): ОДИН `RawFrameStream` создаётся до рендера и камеры.
//! ```text
//! camera-android ──producer()──▶ RawFrameStream ──viewfinder()──▶ render-loop (камера на экране)
//!                                      │
//!                                      └── RawStreamServices ──▶ сценарии (счётчики, проба CPU, часы)
//! ```
//! Рендер на Android всегда в режиме показа камеры: пока потока нет, он рисует чёрное.
//!
//! Если GPU или vsync не поднялись, приложение не падает и не зависает: рендер помечается
//! недоступным (причина видна сценариям), а маршрутизатор подтверждает освобождение surface сразу.
//! Если не поднялась камера, приложение тоже живёт: сервис камеры хранит причину (`CameraServices::unavailable`).

use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use android_shell::android::{
    AndroidAudioCaptureService, AndroidHeifEncoderService, AndroidJpegCompressor, AndroidMediaStoreService,
    AndroidPerformanceHints, AndroidShellServices, AndroidVideoProbeRecorderService, AndroidVideoRecorderService,
    ShellInstallError, ThermalListenerState,
};
use camera_contract::lens_shading::LensShadingCalibrations;
use frame_journal::JournalSink;
use gpu_vulkan::validation::ValidationMode;
use look_contract::LookRecipe;
use raw_frame_stream::RawFrameStream;
use render_loop::config::RenderLoopConfig;
use render_loop::thread::{RenderLoopParts, VsyncFrameClock};
use render_loop::viewfinder::AutoExposureLinks;
use render_loop::vulkan_backend::{VulkanBackendConfig, VulkanDisplayBackend};
use shell_contract::text_input::TextInputService;
use shell_contract::thermal_policy::{ThermalPolicy, ThermalPolicyConfigError};
use shell_contract::vsync::VsyncSource;

use android_shell::encoder_experiment::EncoderExperiment;
use android_shell::encoder_operating_rate::EncoderOperatingRate;
use android_shell::package_name::PackageName;

use crate::app_directory::AppDirectory;
use crate::app_settings::startup_preset::apply_startup_preset;
use crate::app_settings::translate::still_plan_settings_of;
use crate::app_settings::{SettingsWiring, open_app_settings};
use crate::auto_exposure_link::RenderAutoExposure;
use crate::camera_config::CameraConfig;
use crate::camera_service::CameraServices;
use crate::camera_wiring::{CameraBackendParts, CameraLinks, RenderLinks, start_camera_with_links};
use crate::denoise_profiles::{DenoiseProfileError, embedded_denoise_runtime};
use crate::event_router::{EventRouter, LogcatScenarioOutput, RouterParts, ScenarioStarter};
use crate::flash_still_relay::FlashStillRelay;
use crate::flight_recorder::{DeviceCurrentConvention, FlightRecorderLink};
use crate::gpu_services::{GpuDiagnostics, GpuServices, ValidationState};
use crate::jni_boundary::run_guarded;
use crate::lan_sharing::assemble_scene_sharing;
use crate::lens_shading_profile::{LensShadingProfileError, embedded_lens_shading};
use crate::look_startup::{catalog_environment, open_look_service};
use crate::pipeline_cache_file::PipelineCacheFile;
use crate::raw_stream_wiring::{RawStreamCreation, create_journaled_raw_stream, create_raw_stream, observe_stream};
use crate::render_wiring::RenderRuntime;
use crate::runtime::process_runtime;
use crate::runtime_config::RuntimeConfig;
use crate::saturation_bench::services::SaturationServices;
use crate::scenario::observing::{ObservingScenario, PlatformFacts, ShellServices, ThermalListenerReport};
use crate::scene_platform::{RawSceneStreamPort, SharedGyroSource, create_stream_control};
use crate::scene_wiring::{SceneCameraParts, SceneWiringInputs, assemble_scene_wiring};
use crate::still_android_wiring::assemble_still;
use crate::text_input_broker::TextInputBroker;
use crate::video_recording::provision_photo_stream_baseline;
use crate::video_recording::{VideoPoolPlan, VideoStillPlatformServices};
use crate::vulkan_diagnostics::VulkanGpuDiagnostics;
use crate::white_sources::product_white_sources;
use render_loop::pipeline_cache_store::SharedPipelineCacheStore;

/// Что остаётся у composition root после сборки: вход для наблюдающих сценариев.
struct ShellWiring {
    starter: ScenarioStarter,
    /// Служба записи снимков живёт столько же, сколько процесс: она лежит в статике `SHELL_WIRING`, а `Drop`
    /// статика в Rust не вызывается НИКОГДА, поэтому корректной остановки с ожиданием рабочего потока здесь нет
    /// и обещать её нельзя. Точки остановки платформы тоже нет: `MainActivity.onDestroy` отключает только
    /// платформу, а Activity пересоздаётся при смене конфигурации, и служба обязана пережить это (рендер и
    /// камера живут так же). Что бывает при смерти процесса: рабочий поток обрывается вместе с ним, черновики
    /// (`IS_PENDING = 1`) остаются в хранилище, а незавершённые снимки итога не получают — их убирает уборка
    /// сирот при следующем старте (`still_orphan_sweep`). `None` — работает запасной фейк.
    /// Под `Mutex` ради `Sync` статика (внутри приёмник канала); замок не берётся: служба только держится живой.
    _still_service: Mutex<Option<photo_output::service::StillService>>,
}

static SHELL_WIRING: OnceLock<ShellWiring> = OnceLock::new();

/// Почему оболочка не собрана.
#[derive(Debug, thiserror::Error)]
pub enum ShellWiringError {
    #[error("{0}")]
    Install(#[from] ShellInstallError),
    #[error("тепловая политика: {0}")]
    ThermalPolicy(#[from] ThermalPolicyConfigError),
    #[error("поток маршрутизатора не создан: {0}")]
    RouterThread(std::io::Error),
    /// Профиль калибровки виньетирования: {0}
    #[error("профиль калибровки виньетирования: {0}")]
    LensShadingProfile(#[from] LensShadingProfileError),
    #[error("профили шумодава видоискателя: {0}")]
    DenoiseProfile(#[from] DenoiseProfileError),
    /// Конфиг хранилища пресетов вида не годится (его проверяет и `RuntimeConfig::from_json`: сюда доходит только в обход).
    #[error("хранилище пресетов вида: {0}")]
    LookPresets(#[from] look_presets::ConfigError),
    /// Конфиг хранилища настроек не годится (его проверяет и `RuntimeConfig::from_json`: сюда доходит только в обход).
    #[error("хранилище настроек: {0}")]
    AppConfig(#[from] app_config::ConfigError),
}

/// Ставит оболочку один раз на процесс; повторный вызов — no-op. `package_name` — имя пакета процесса
/// (решение 106): по нему оболочка включает датчики, не дожидаясь подключения Activity. `app_directory` — папка
/// приложения (`filesDir`): там лежит файл пресетов вида (решение 99).
pub fn ensure_installed(
    config: &RuntimeConfig,
    package_name: PackageName,
    app_directory: &AppDirectory,
) -> Result<(), ShellWiringError> {
    if SHELL_WIRING.get().is_some() {
        return Ok(());
    }
    // Настройки пользователя открываются ПЕРВЫМИ (сессия 16): память белой → `settings.json` (с разовым переносом
    // выбора белого) → стартовые значения получателей. Дальше по сборке живёт конфиг С НАЛОЖЕННЫМИ настройками:
    // рендер, камера и снимок читают его, а не исходный, поэтому стартуют сразу с выбором человека.
    let settings = open_app_settings(app_directory, config)?;
    let config = &settings.config;
    // Журнал «чёрный ящик» создан при `initialize` (один на процесс). Тумблер из настроек (с учётом `launch_override`)
    // уходит ему сразу, до первого экрана: журнал включённым пережил перезапуск (FR18). Просьба идёт в ящик
    // управляющего потока — здесь служба не вызывается. Журнала нет — работаем без него (причина уже в логе).
    let flight_recorder = process_runtime()
        .flight_recorder()
        .cloned()
        .unwrap_or_else(|| FlightRecorderLink::unavailable("initialize не создал журнал"));
    // Группа Debug уходит журналу с ДЕЙСТВУЮЩИМ тумблером сцены (закреп запуска поверх выбора человека).
    flight_recorder.post_debug_settings(settings.effective_debug());
    let journal_sink = flight_recorder.sink().clone();
    // Пресеты вида открываются ДО рендера: начальный вид (активный пресет) обязан действовать с первого кадра
    // видоискателя, поэтому уходит бэкенду при сборке, а не командой после старта.
    let look = open_look_service(
        app_directory,
        config.look_presets(),
        &catalog_environment(config.render()),
    )?;
    // «Пресет при запуске» выбирается до первого чтения рецепта ниже; правки поверх прошлого пресета сбрасываются.
    apply_startup_preset(
        &look.handle,
        settings.snapshot.settings.look.startup,
        config.look_presets(),
    );
    let thermal_policy = Arc::new(ThermalPolicy::new(config.thermal_policy())?);
    // Рекордер видео берёт у политики уровень нагрева на старте записи (заголовок журнала); копии показаний нет.
    flight_recorder.attach_thermal_policy(Arc::clone(&thermal_policy));
    let handles = android_shell::android::install(config.shell(), package_name)?;
    let services = handles.services;
    // Журнал питания: батарею читает та же оболочка (липкое намерение, без заявки на опрос тока); режим подсказки
    // системе — из того же конфига рендера, что получит рендер (решение FR24, заголовок `performance_hint`).
    flight_recorder.attach_battery_source(
        Arc::clone(&services) as Arc<dyn shell_contract::power::BatteryStateSource>,
        std::time::Duration::from_millis(config.shell().thermal_poll_interval_ms),
    );
    // Ток и напряжение батареи раз в секунду, пока журнал включён: тот же сервис оболочки, но ОДНО чтение «сейчас» без
    // заявки на датчик, поэтому сценарии замера тока (подписка `PowerSource`) журналу не мешают. Единица и знак тока —
    // правила устройства из той же секции `camera.scenarios.power`, по которой работают эти сценарии.
    flight_recorder.attach_battery_current(
        Arc::clone(&services) as Arc<dyn shell_contract::power::BatterySampleSource>,
        DeviceCurrentConvention::from_power_config(&config.camera().scenarios.power),
    );
    flight_recorder.attach_performance_hint(config.render().video_path_ab.performance_hint);
    let validation = config.validation_mode();
    // Два потока RAW-кадров на процесс: основной для задних/одиночных камер и вторичный для фронталки в Dual-Cam (09).
    // Основной поток создаётся с базой пула потока `PHOTO`: шаги в полёте под QuickTake лежат в пуле с первого кадра
    // (QuickTake пишет на уже идущем потоке фото и камеру не перенастраивает, решение Q4). Вторичный поток (фронталка
    // `Dual-Cam`) QuickTake не обслуживает и остаётся с конфигом как есть.
    // База берётся из того же плана пула, что получит взвод превью (`CameraConfig::video_pool_plan`), а не считается
    // здесь отдельно. Неверная секция камеры плана не даёт: сервис камеры по ней всё равно объявит «камера недоступна»,
    // а поток создаётся с планом по умолчанию — об этом громкая запись, не молчаливая подмена.
    let video_pool_plan = config.camera().video_pool_plan().unwrap_or_else(|error| {
        tracing::warn!(target: "fasticamera::video_arming", %error, "план пула видео не собран: поток фото создан с планом по умолчанию");
        VideoPoolPlan::default()
    });
    let raw_stream = create_journaled_raw_stream(
        &provision_photo_stream_baseline(config.camera().raw_stream.clone(), video_pool_plan.photo_baseline()),
        journal_sink.clone(),
    );
    // Вторичный поток (фронталка Dual-Cam) в журнал не пишет: у него своя нумерация кадров, и записи двух потоков
    // с одним ключом `seq` перемешали бы связь «кадр ↔ файл».
    let secondary_raw_stream = create_raw_stream(&config.camera().raw_stream);
    // RAW-сцены (sim-04): тумблер доносится до потоков ДО старта камеры — первый же поток собирается с чтением кадров
    // процессором и очередью рекордера, если сцена включена. Нет каталога сцен — ничего не создаётся (нулевая цена).
    let scene_stream_control = create_stream_control(
        config.raw_scene(),
        raw_stream.stream.clone(),
        secondary_raw_stream.stream.clone(),
        settings.effective_raw_scene_switch(),
    );
    // Калибровка виньетирования вшита в сборку и сверяется с телефоном (`device.make/model`): битый профиль
    // останавливает запуск явной ошибкой, чужой телефон — пустой набор с записью в лог.
    let lens_shading = embedded_lens_shading(config.device())?;
    let lens_shading_for_saturation = lens_shading.clone();
    // Вшитые пресет шумодава, таблица шума и профиль движения + источник гироскопа оболочки (сессия 09).
    // Источник гироскопа общий со сценой: сцена пишет те же показания, по которым считаются кадры (FR76); пока сцена
    // гироскоп не держит, источник ведёт себя как оболочка.
    let shared_gyro = Arc::new(SharedGyroSource::new(
        Arc::clone(&services) as Arc<dyn shell_contract::motion::MotionSource>
    ));
    let denoise_runtime = embedded_denoise_runtime(
        config.device(),
        Some(Arc::clone(&shared_gyro) as Arc<dyn shell_contract::motion::MotionSource>),
    )?;
    // Ящики связи камеры с рендером один набор на процесс: AWB и наш AE. Камера получает свою половину,
    // рендер — свою (клоны делят состояние).
    // Память белой уже открыта запуском настроек (раньше всего): стартовая белая известна при сборке движка, а
    // правило возврата и скорость слежения в ней — из настроек пользователя.
    let mut links = CameraLinks {
        white_memory: settings.white_memory.clone(),
        // Ёмкость памяти итогов вспышки — та же, что у журнала снимков (конфиг `photo.journal_capacity`).
        flash_relay: Arc::new(FlashStillRelay::new(config.photo().journal_capacity)),
        // Движок камеры сам отдаёт в журнал смену объектива и откат частоты потока (в месте рождения факта).
        journal: journal_sink.clone(),
        ..CameraLinks::default()
    };
    // Реестр источников белого собирается здесь, из конфига рендера: рендеру и движку источники не вшиты.
    let mut render_links = links.render_side(config.camera().exposure_controller_or_default());
    render_links.white.sources = product_white_sources(config.render());
    // Точка фиксации лога рецепта (14o): рецепт, с которым стартует процесс. Release пишет его в logcat.
    crate::look_recipe_log::log_recipe(
        crate::look_recipe_log::RecipeOrigin::Startup,
        &look.handle.active_recipe(),
    );
    let active_warp_slot = denoise_runtime.active_warp_slot.clone();
    // Банк пресетов нужен и сцене: из него считается память шумодава для разгона (рендер получит runtime целиком).
    let denoise_presets = Arc::clone(&denoise_runtime.presets);
    let (render, render_auto_exposure) = start_render(
        config.render(),
        validation.clone(),
        &services,
        &raw_stream.stream,
        &secondary_raw_stream.stream,
        render_links,
        denoise_runtime,
        // Стартовый рецепт — основа и ручки активного пресета из файла (решение 195): основа тоже действует с
        // первого кадра, конфиг `viewfinder.tone.base` лишь умолчание встроенных пресетов библиотеки.
        look.handle.active_recipe(),
        // Кэш пайплайнов GPU между запусками: файл в той же папке приложения.
        Arc::new(PipelineCacheFile::in_app_directory(app_directory)),
        journal_sink.clone(),
    );
    // Камера узнаёт, есть ли у нашего AE рендер: без него она получит вендорский AE (с предупреждением).
    links.render_auto_exposure = render_auto_exposure;
    // Один набор диагностик на процесс: стенд насыщения (16a) берёт его долгоживущий контекст GPU.
    let diagnostics = Arc::new(VulkanGpuDiagnostics::new(validation));
    let gpu = GpuServices::new(
        render.status,
        Arc::clone(&diagnostics) as Arc<dyn GpuDiagnostics>,
        config.render().clone(),
        render.control,
    )
    .with_saturation(SaturationServices::new(diagnostics, lens_shading_for_saturation))
    .with_active_warp(active_warp_slot);
    let flash_relay = Arc::clone(&links.flash_relay);
    let (camera, scene_camera_parts) =
        start_android_camera(config.camera(), lens_shading, &raw_stream, &secondary_raw_stream, links);
    let scene_recording = scene_stream_control.as_ref().and_then(|control| {
        assemble_scene_wiring(SceneWiringInputs {
            config,
            app_directory,
            services: &services,
            shared_gyro: Arc::clone(&shared_gyro),
            gyro_request: services.default_gyro_request(),
            look: &look.handle,
            settings_store: &settings.store,
            camera: &camera,
            camera_parts: scene_camera_parts,
            control,
            denoise_presets: &denoise_presets,
        })
    });
    // Раздача сцен по домашней сети (sim-04b): владелец собирается над каталогом сцен. Нет каталога — нет и раздачи.
    let scene_sharing = scene_recording.as_ref().and_then(|wiring| {
        assemble_scene_sharing(
            config.lan_share(),
            config.device(),
            &wiring.catalog,
            flight_recorder.sink().clone(),
        )
    });
    if scene_sharing.is_none() && config.lan_share().start.is_some() {
        tracing::warn!(target: "fasticamera::lan_sharing", "закреп раздачи сцен задан, но каталога сцен нет: раздачи не будет");
    }
    // Снимок: настоящая служба, если есть рендер, камера и паспорт телефона; иначе явный запасной фейк.
    let still = assemble_still(config, &services, render.still, &camera, flash_relay);
    // План снимка стартует со значениями настроек (качество, каталог, зеркало, виньетирование) — до первого кадра.
    still
        .plan_settings
        .replace(still_plan_settings_of(&settings.snapshot.settings));
    let router_services = shell_services(&services);
    let (router, starter) = EventRouter::new(RouterParts {
        events: handles.events,
        services: router_services,
        thermal_policy,
        scenario_config: *config.scenarios(),
        gyro_request: services.default_gyro_request(),
        output: Box::new(LogcatScenarioOutput::default()),
        route: render.route,
        gpu,
        camera,
        camera_screen: config.camera_screen().clone(),
        capture: still.capture,
        look: Some(look.handle),
        settings: Some(SettingsWiring {
            store: settings.store.clone(),
            still_plan: still.plan_settings.clone(),
            flight_recorder: flight_recorder.clone(),
            scene_stream: scene_stream_control
                .as_ref()
                .map(|control| Arc::clone(control) as Arc<dyn RawSceneStreamPort>),
        }),
        scene_recording,
    });
    // Диалог ввода текста (решение 197): брокер ведёт запросы и ответы. Приёмник итогов подключит экран камеры
    // (`TextInputBroker::set_sink`), пока его нет — ответы считаются и логируются.
    let text_input = TextInputBroker::new(Arc::clone(&services) as Arc<dyn TextInputService>);
    let saf_picker = crate::saf_picker_broker::SafPickerBroker::new(
        Arc::clone(&services) as Arc<dyn shell_contract::saf_storage::SafStorageService>
    );
    let router = router
        .with_text_input(text_input)
        .with_saf_picker(saf_picker)
        .with_journal_sink(flight_recorder.thermal_journal());
    let router = match scene_sharing {
        Some(handle) => router.with_scene_sharing(handle),
        None => router,
    };
    thread::Builder::new()
        .name("fasticamera-router".to_owned())
        .spawn(move || {
            // Сценарии изолированы внутри маршрутизатора; сюда долетает только паника его
            // собственного кода — громко, потому что без маршрутизатора события никто не читает.
            if let Err(panic) = run_guarded(|| router.run()) {
                tracing::error!(target: "fasticamera::router", panic = %panic.log_text(), "маршрутизатор событий упал");
            }
        })
        .map_err(ShellWiringError::RouterThread)?;
    // Гонки нет: initialize вызывается на главном потоке Android.
    // Второй `set` означает, что два вызова прошли проверку `get()` одновременно: оболочка и поток
    // маршрутизатора созданы дважды. Молча отбрасывать лишнюю обвязку нельзя — это нарушение
    // инварианта «один раз на процесс», о нём громко сообщаем.
    if SHELL_WIRING
        .set(ShellWiring {
            starter,
            _still_service: Mutex::new(still.service),
        })
        .is_err()
    {
        tracing::error!(
            target: "fasticamera::shell_wiring",
            "оболочка уже установлена: повторная обвязка отброшена (initialize вызван параллельно?)"
        );
    }
    Ok(())
}

/// Поднимает GPU, vsync и поток рендера. Любой отказ — `RenderRuntime::unavailable` с причиной.
#[allow(
    clippy::too_many_arguments,
    reason = "собирает единый поток рендера из всех его зависимостей"
)]
fn start_render(
    render_config: &RenderLoopConfig,
    validation: ValidationMode,
    services: &Arc<AndroidShellServices>,
    raw_stream: &RawFrameStream,
    secondary_raw_stream: &RawFrameStream,
    links: RenderLinks,
    denoise_runtime: render_loop::vulkan_backend::ViewfinderDenoiseRuntime,
    initial_look: LookRecipe,
    pipeline_cache: SharedPipelineCacheStore,
    journal: JournalSink,
) -> (RenderRuntime, RenderAutoExposure) {
    match try_start_render(
        render_config,
        validation,
        services,
        raw_stream,
        secondary_raw_stream,
        links,
        denoise_runtime,
        initial_look,
        pipeline_cache,
        journal,
    ) {
        Ok(runtime) => (runtime, RenderAutoExposure::Connected),
        Err(reason) => {
            let unavailable = RenderAutoExposure::Unavailable { reason: reason.clone() };
            (RenderRuntime::unavailable(reason), unavailable)
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "собирает VulkanDisplayBackend и запускает поток рендера"
)]
fn try_start_render(
    render_config: &RenderLoopConfig,
    validation: ValidationMode,
    services: &Arc<AndroidShellServices>,
    raw_stream: &RawFrameStream,
    secondary_raw_stream: &RawFrameStream,
    links: RenderLinks,
    denoise_runtime: render_loop::vulkan_backend::ViewfinderDenoiseRuntime,
    initial_look: LookRecipe,
    pipeline_cache: SharedPipelineCacheStore,
    journal: JournalSink,
) -> Result<RenderRuntime, String> {
    let RenderLinks { white, auto_exposure } = links;
    let backend_config = VulkanBackendConfig::from_render_config(render_config, validation.clone())
        .map_err(|error| format!("настройки бэкенда рендера: {error}"))?
        .with_pipeline_cache_store(pipeline_cache);
    // Режим показа камеры всегда: видоискатель отдаёт кадры, пока камера не стримит — рисуется чёрное.
    let backend = VulkanDisplayBackend::new_android_camera_preview(backend_config, raw_stream.viewfinder(), white)
        .map_err(|error| format!("GPU не поднялся: {error}"))?
        .with_secondary_camera_frames(secondary_raw_stream.viewfinder())
        .with_denoise_runtime(denoise_runtime)
        // Стартовый вид — активный пресет из файла: ручки и основа действуют с первого кадра (решения 99, 195).
        .with_initial_look(Arc::new(initial_look.settings))
        .with_initial_tone_base(initial_look.base)
        // Журнал «чёрный ящик»: цепочкой после конструктора и ДО присоединения surface (см. `with_journal`).
        .with_journal(journal);
    // Наш AE (08a): рендер меряет сцену и пишет предложения движку, читает его указания. `None` —
    // у камеры вендорский AE (`camera.exposure_controller = "vendor"`, A/B): рендеру мерить нечего,
    // подтяжка ISP остаётся единичной.
    // Снимки без задержки затвора (сессия 14): рендер берёт кадры из кольца снимков того же потока камеры.
    let backend = backend.with_still_capture(raw_stream.snapshot_ring());
    let backend = match auto_exposure {
        Some(render_end) => backend.with_auto_exposure(AutoExposureLinks {
            directives: render_end.directives,
            proposals: render_end.proposals,
        }),
        None => backend,
    };
    let subscription = services
        .start_vsync()
        .map_err(|error| format!("vsync не запущен: {error}"))?;
    let parts = RenderLoopParts {
        config: render_config.clone(),
        backend,
        clock: VsyncFrameClock::new(subscription),
        commands: services.clone(),
        // ADPF: поток рендера сам создаст сессию на себя, если `render.adpf.mode = enabled`
        // (по умолчанию выключено) или его включит команда сценария.
        performance_hints: Arc::new(AndroidPerformanceHints::new()),
    };
    RenderRuntime::spawn(parts, ValidationState::of(&validation))
        .map_err(|error| format!("поток рендера не запущен: {error}"))
}

/// Поднимает поток камеры на бэкенде Camera2 NDK. Менеджер Camera2 создаётся уже на потоке камеры;
/// отказ запуска — сервис «камера недоступна: причина» (приложение живёт дальше).
fn start_android_camera(
    config: &CameraConfig,
    lens_shading: LensShadingCalibrations,
    raw_stream: &RawStreamCreation,
    secondary_raw_stream: &RawStreamCreation,
    links: CameraLinks,
) -> (CameraServices, SceneCameraParts) {
    let parts = camera_android::backend_factory_with_secondary(
        config.android.clone(),
        lens_shading,
        raw_stream.stream.producer(),
        Some(secondary_raw_stream.stream.producer()),
    );
    let secondary_probe = parts.cpu_access_probe.clone();
    let scene_parts = SceneCameraParts {
        full_result_copy: parts.full_result_copy.clone(),
        description_source: Arc::clone(&parts.description_source),
    };
    let camera = start_camera_with_links(
        config,
        CameraBackendParts {
            factory: parts.factory,
            diagnostics: parts.diagnostics,
            raw_stream: observe_stream(raw_stream, parts.cpu_access_probe),
        },
        links,
    )
    .with_secondary_raw_stream(observe_stream(secondary_raw_stream, secondary_probe));
    (camera, scene_parts)
}

/// Передаёт наблюдающий сценарий маршрутизатору.
pub fn start_observing(scenario: Box<dyn ObservingScenario>) -> Result<(), String> {
    match SHELL_WIRING.get() {
        Some(wiring) => wiring.starter.start(scenario),
        None => Err("оболочка не установлена (initialize не прошёл)".to_owned()),
    }
}

/// Один объект оболочки под всеми нейтральными трейтами.
fn shell_services(services: &Arc<AndroidShellServices>) -> ShellServices {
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
        shutter_sound: Some(Arc::clone(services) as Arc<dyn shell_contract::still_media::ShutterSoundService>),
        video_still: Some(VideoStillPlatformServices {
            media_store: Arc::new(AndroidMediaStoreService::new(services)),
            heif: Arc::new(AndroidHeifEncoderService::new(services)),
            jpeg: Arc::new(AndroidJpegCompressor::new(services)),
        }),
        saf_storage: Some(services.clone()),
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
