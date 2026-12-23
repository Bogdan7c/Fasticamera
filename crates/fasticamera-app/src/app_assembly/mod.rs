//! Общая сборка приложения (sim-06): одна функция, которой Android и ПК собирают ОДНО И ТО ЖЕ приложение.
//!
//! До sim-06 движок камеры, рендер, маршрутизатор событий, настройки и снимки собирались вместе только в
//! Android-модуле `shell_wiring`, а тесты ПК собирали свои стенды заново. Теперь сборка нейтральна: платформа даёт
//! свои части ([`PlatformParts`]), тот, кто собирает, — запуск ([`AppLaunch`]), а [`assemble_app`] возвращает
//! собранное и запущенное приложение ([`AssembledApp`]).
//!
//! ```text
//! AppLaunch (конфиг, папка, журнал) ─┐
//!                                    ├─▶ assemble_app ─▶ AssembledApp (стартёр сценариев, снимки, поток маршрутизатора)
//! PlatformParts (оболочка, показ,   ─┘        │
//!   камера, подсказки, вывод)                 ▼
//!                          настройки → вид → тепло → ОБОЛОЧКА → потоки кадров → рендер → GPU → камера → сцена
//!                          → снимок → маршрутизатор (поток `fasticamera-router`)
//! ```
//!
//! Инварианты:
//! * порядок запуска тот же, что был у Android-сборки: платформа вызывается в прежних точках (оболочка — после
//!   настроек, вида и тепловой политики; бэкенд показа — внутри старта рендера; камера — после рендера);
//! * сборка не читает исполняющую среду процесса: конфиг, его текст и журнал приходят в [`AppLaunch`], поэтому два
//!   приложения в одном процессе не делят ни конфиг, ни журнал. Подписчик логов и перехватчик паник остаются одни на
//!   процесс и ставятся НЕ здесь (`runtime`);
//! * отказ видеокарты или камеры — деградация с причиной, отказ оболочки, профилей и хранилищ — [`AssemblyError`];
//! * правило границ (`app-is-graph-leaf`): сборка живёт в crate приложения, ни один продуктовый crate от неё не зависит.

mod assembled;
mod camera_start;
mod error;
mod launch;
mod platform_parts;
mod render_start;
mod scene_start;
mod still_start;

use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use shell_contract::motion::MotionSource;
use shell_contract::performance_hint::{NoPerformanceHints, PerformanceHintService};
use shell_contract::thermal_policy::ThermalPolicy;
use shell_contract::turns;

use crate::app_directory::AppDirectory;
use crate::app_settings::startup::AppSettingsStartup;
use crate::app_settings::startup_preset::apply_startup_preset;
use crate::app_settings::translate::still_plan_settings_of;
use crate::app_settings::{SettingsWiring, open_app_settings};
use crate::camera_wiring::CameraLinks;
use crate::denoise_profiles::embedded_denoise_runtime;
use crate::event_router::{EventRouter, RouterParts};
use crate::flash_still_relay::FlashStillRelay;
use crate::flight_recorder::{DeviceCurrentConvention, FlightRecorderLink};
use crate::gpu_services::GpuServices;
use crate::jni_boundary::run_guarded;
use crate::lan_sharing::{SceneSharingHandle, assemble_scene_sharing};
use crate::lens_shading_profile::embedded_lens_shading;
use crate::look_service::LookHandle;
use crate::look_startup::{catalog_environment, open_look_service};
use crate::pipeline_cache_file::PipelineCacheFile;
use crate::raw_stream_wiring::{RawStreamCreation, create_journaled_raw_stream, create_raw_stream};
use crate::runtime_config::RuntimeConfig;
use crate::saf_picker_broker::SafPickerBroker;
use crate::saturation_bench::services::SaturationServices;
use crate::scene_platform::{RawSceneStreamPort, SceneStreamControl, SharedGyroSource, create_stream_control};
use crate::scene_recording::SceneRecordingWiring;
use crate::text_input_broker::TextInputBroker;
use crate::video_recording::{VideoPoolPlan, provision_photo_stream_baseline};
use crate::white_sources::product_white_sources;
use render_loop::reference_frames::ReferenceExchange;

pub use assembled::{AssembledApp, RouterThreadLost};
pub use error::{AssemblyError, ShellInstallFailure};
pub use launch::{AppLaunch, LaunchLook};
pub use platform_parts::{
    CameraPlatform, CameraPlatformParts, CameraPlatformRequest, DisplayPlatform, DualCameraSupport,
    GpuDiagnosticsParts, InstalledShell, PerformanceHintSupport, PlatformParts, PowerJournalSources, SceneCameraPorts,
    SceneCameraSupport, SceneShellPorts, ShellPlatform, StillShellPorts,
};

use camera_start::start_camera;
use platform_parts::InstalledShell as Shell;
use render_start::{RenderStart, start_render};
use scene_start::{SceneAssemblyInputs, assemble_scene_wiring};
use still_start::assemble_still;

/// Собирает приложение из запуска и частей платформы и запускает его маршрутизатор событий.
///
/// Ошибка — приложения нет (оболочка не встала, вшитый профиль или хранилище битые, поток маршрутизатора не создан).
/// Отказ видеокарты или камеры ошибкой не считается: приложение живёт с причиной, как и раньше.
pub fn assemble_app(launch: AppLaunch<'_>, platform: PlatformParts) -> Result<AssembledApp, AssemblyError> {
    let AppLaunch {
        config: launch_config,
        launch_config_text,
        app_directory,
        flight_recorder,
        look: launch_look,
    } = launch;
    let PlatformParts {
        shell: shell_platform,
        display,
        camera: camera_platform,
        performance_hints,
        scenario_output,
        time,
    } = platform;
    // Журнал собран до приложения: часы ему отдаются раньше всего, чтобы метки были с той же шкалы, что у кадров.
    flight_recorder.attach_time(Arc::clone(&time));
    let UserState { settings, look } = open_user_state(launch_config, app_directory, &flight_recorder, launch_look)?;
    // Дальше по сборке живёт конфиг С НАЛОЖЕННЫМИ настройками: рендер, камера и снимок читают его, а не исходный,
    // поэтому стартуют сразу с выбором человека.
    let config = &settings.config;
    let journal_sink = flight_recorder.sink().clone();
    let thermal_policy = Arc::new(ThermalPolicy::new(config.thermal_policy())?);
    // Рекордер видео берёт у политики уровень нагрева на старте записи (заголовок журнала); копии показаний нет.
    flight_recorder.attach_thermal_policy(Arc::clone(&thermal_policy));
    let Shell {
        events,
        services,
        power_journal,
        text_input,
        default_gyro_request,
        scene: scene_shell_ports,
        still: still_shell_ports,
    } = shell_platform.install(config.shell())?;
    attach_power_journal(&flight_recorder, &power_journal, config);
    let validation = config.validation_mode();
    let streams = create_frame_streams(config, &flight_recorder, &settings);
    // Калибровка виньетирования вшита в сборку и сверяется с телефоном (`device.make/model`): битый профиль
    // останавливает запуск явной ошибкой, чужой телефон — пустой набор с записью в лог.
    let lens_shading = embedded_lens_shading(config.device())?;
    let lens_shading_for_saturation = lens_shading.clone();
    // Вшитые пресет шумодава, таблица шума и профиль движения + источник гироскопа оболочки (сессия 09).
    // Источник гироскопа общий со сценой: сцена пишет те же показания, по которым считаются кадры (FR76); пока сцена
    // гироскоп не держит, источник ведёт себя как оболочка.
    let shared_gyro = Arc::new(SharedGyroSource::new(Arc::clone(&services.motion)));
    let denoise_runtime =
        embedded_denoise_runtime(config.device(), Some(Arc::clone(&shared_gyro) as Arc<dyn MotionSource>))?;
    // Ящики связи камеры с рендером один набор на приложение: AWB и наш AE. Камера получает свою половину,
    // рендер — свою (клоны делят состояние). Память белой уже открыта запуском настроек (раньше всего): стартовая
    // белая известна при сборке движка, а правило возврата и скорость слежения в ней — из настроек пользователя.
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
    crate::look_recipe_log::log_recipe(crate::look_recipe_log::RecipeOrigin::Startup, &look.active_recipe());
    let active_warp_slot = denoise_runtime.active_warp_slot.clone();
    // Банк пресетов нужен и сцене: из него считается память шумодава для разгона (рендер получит runtime целиком).
    let denoise_presets = Arc::clone(&denoise_runtime.presets);
    // Один обмен эталонов на приложение: рендер снимает, служба сцены (или прогон на ПК) называет, что брать.
    let reference_frames = ReferenceExchange::shared();
    let (render, render_auto_exposure) = start_render(RenderStart {
        reference_frames: Arc::clone(&reference_frames),
        render_config: config.render(),
        validation: validation.clone(),
        display: display.as_ref(),
        vsync: services.vsync.as_ref(),
        commands: Arc::clone(&services.commands),
        performance_hints: performance_hints_service(performance_hints),
        raw_stream: &streams.primary.stream,
        secondary_raw_stream: &streams.secondary.stream,
        links: render_links,
        denoise_runtime,
        // Стартовый рецепт — основа и ручки активного пресета из файла (решение 195): основа тоже действует с
        // первого кадра, конфиг `viewfinder.tone.base` лишь умолчание встроенных пресетов библиотеки.
        initial_look: look.active_recipe(),
        // Кэш пайплайнов GPU между запусками: файл в той же папке приложения.
        pipeline_cache: Arc::new(PipelineCacheFile::in_app_directory(app_directory)),
        journal: journal_sink.clone(),
        time: Arc::clone(&time),
    });
    // Камера узнаёт, есть ли у нашего AE рендер: без него она получит вендорский AE (с предупреждением).
    links.render_auto_exposure = render_auto_exposure;
    // Один набор диагностик на приложение: стенд насыщения (16a) берёт его долгоживущий контекст GPU.
    let diagnostics = display.gpu_diagnostics(validation);
    let gpu = GpuServices::new(
        render.status,
        diagnostics.checks,
        config.render().clone(),
        render.control,
    )
    .with_saturation(SaturationServices::new(
        diagnostics.saturation,
        lens_shading_for_saturation,
    ))
    .with_active_warp(active_warp_slot);
    let flash_relay = Arc::clone(&links.flash_relay);
    let camera = start_camera(
        config.camera(),
        camera_platform,
        lens_shading,
        &streams.primary,
        &streams.secondary,
        links,
        Arc::clone(&time),
    );
    let scene_recording = streams.scene_control.as_ref().and_then(|control| match camera.scene {
        SceneCameraSupport::Available(camera_ports) => assemble_scene_wiring(SceneAssemblyInputs {
            config,
            app_directory,
            launch_config_text,
            shell: scene_shell_ports,
            thermal: Arc::clone(&services.thermal),
            shared_gyro: Arc::clone(&shared_gyro),
            gyro_request: default_gyro_request,
            look: &look,
            settings_store: &settings.store,
            camera: &camera.services,
            camera_ports,
            control,
            denoise_presets: &denoise_presets,
            time: Arc::clone(&time),
        }),
        SceneCameraSupport::Absent => {
            tracing::warn!(target: "fasticamera::scene_platform", "каталог сцен задан, но камера платформы не отдаёт частей для сцены: записи сцен не будет");
            None
        }
    });
    let scene_recording = scene_recording.map(|wiring| wiring.with_reference_capture(Arc::clone(&reference_frames)));
    let scene_sharing = assemble_scene_sharing_for(config, scene_recording.as_ref(), &flight_recorder);
    // Снимок: настоящая служба, если есть рендер, камера и паспорт телефона; иначе явный запасной фейк.
    let still = assemble_still(
        config,
        still_shell_ports,
        render.still,
        &camera.services,
        flash_relay,
        Arc::clone(&time),
    );
    // План снимка стартует со значениями настроек (качество, каталог, зеркало, виньетирование) — до первого кадра.
    still
        .plan_settings
        .replace(still_plan_settings_of(&settings.snapshot.settings));
    let saf_storage = services.saf_storage.clone();
    #[cfg(not(target_os = "android"))]
    let replay = std::sync::Arc::new(crate::scene_replay::ReplayParts {
        camera: camera
            .services
            .running()
            .map(|running| running.handle().clone())
            .map_err(|unavailable| format!("камеры нет: {unavailable:?}")),
        lens_intents: camera.services.lens_intents().clone(),
        settings: settings.store.clone(),
        look: look.clone(),
        screen: Default::default(),
        recorder: flight_recorder.clone(),
        time: Arc::clone(&time),
        timing: Default::default(),
        agent_settings: Default::default(),
        chosen_mode: Default::default(),
    });
    let (router, starter) = EventRouter::new(RouterParts {
        events,
        services,
        thermal_policy,
        scenario_config: *config.scenarios(),
        gyro_request: default_gyro_request,
        output: scenario_output,
        route: render.route,
        gpu,
        camera: camera.services,
        camera_screen: config.camera_screen().clone(),
        capture: still.capture,
        look: Some(look),
        settings: Some(SettingsWiring {
            store: settings.store.clone(),
            still_plan: still.plan_settings.clone(),
            flight_recorder: flight_recorder.clone(),
            scene_stream: streams
                .scene_control
                .as_ref()
                .map(|control| Arc::clone(control) as Arc<dyn RawSceneStreamPort>),
        }),
        scene_recording,
        time,
    });
    // Диалог ввода текста (решение 197): брокер ведёт запросы и ответы. Приёмник итогов подключит экран камеры
    // (`TextInputBroker::set_sink`), пока его нет — ответы считаются и логируются.
    let router = router.with_text_input(TextInputBroker::new(text_input));
    let router = match saf_storage {
        Some(storage) => router.with_saf_picker(SafPickerBroker::new(storage)),
        // Платформа без системного выбора папки: экран честно отвечает, что выбрать папку нельзя.
        None => router,
    };
    let router = router
        .with_journal_sink(flight_recorder.thermal_journal())
        // Журнал записи для рекордеров сценариев — журнал ЭТОГО приложения, а не процесса (E16, sim-06).
        .with_scenario_flight_recorder(flight_recorder);
    let router = match scene_sharing {
        Some(handle) => router.with_scene_sharing(handle),
        None => router,
    };
    #[cfg(not(target_os = "android"))]
    let router = router.with_screen_remote(replay.screen.clone());
    let router_thread = spawn_router_thread(router)?;
    Ok(AssembledApp::new(
        starter,
        #[cfg(not(target_os = "android"))]
        reference_frames,
        still.service,
        router_thread,
        #[cfg(not(target_os = "android"))]
        replay,
    ))
}

/// Настройки пользователя и вид картинки — то, что действует с первого кадра.
struct UserState {
    settings: AppSettingsStartup,
    look: LookHandle,
}

/// Открывает настройки, отдаёт журналу группу «Debug», открывает пресеты вида и выбирает пресет при запуске.
fn open_user_state(
    launch_config: &RuntimeConfig,
    app_directory: &AppDirectory,
    flight_recorder: &FlightRecorderLink,
    launch_look: LaunchLook,
) -> Result<UserState, AssemblyError> {
    // Настройки пользователя открываются ПЕРВЫМИ (сессия 16): память белой → `settings.json` (с разовым переносом
    // выбора белого) → стартовые значения получателей.
    let settings = open_app_settings(app_directory, launch_config)?;
    let config = &settings.config;
    // Тумблер журнала из настроек (с учётом `launch_override`) уходит журналу сразу, до первого экрана: журнал
    // включённым пережил перезапуск (FR18). Просьба идёт в ящик управляющего потока — здесь служба не вызывается.
    // Группа Debug уходит с ДЕЙСТВУЮЩИМ тумблером сцены (закреп запуска поверх выбора человека). Журнала нет —
    // работаем без него (причина уже в логе).
    flight_recorder.post_debug_settings(settings.effective_debug());
    // Пресеты вида открываются ДО рендера: начальный вид (активный пресет) обязан действовать с первого кадра
    // видоискателя, поэтому уходит бэкенду при сборке, а не командой после старта.
    let look = open_look_service(
        app_directory,
        config.look_presets(),
        &catalog_environment(config.render()),
    )?;
    // «Пресет при запуске» выбирается до первого чтения рецепта; правки поверх прошлого пресета сбрасываются.
    apply_startup_preset(
        &look.handle,
        settings.snapshot.settings.look.startup,
        config.look_presets(),
    );
    // Вид запуска ложится ПОСЛЕ пресета при запуске (иначе тот сбросил бы его) и в файл не пишется.
    if let LaunchLook::ThisRunOnly(recipe) = launch_look {
        look.handle.show_for_this_run(recipe)?;
    }
    Ok(UserState {
        settings,
        look: look.handle,
    })
}

/// Подключает журналу питание: батарею и ток читает та же оболочка, режим подсказки системе — из конфига рендера.
fn attach_power_journal(flight_recorder: &FlightRecorderLink, sources: &PowerJournalSources, config: &RuntimeConfig) {
    // Липкое намерение, без заявки на опрос тока; период — тот же, что у опроса тепла (решение FR24).
    flight_recorder.attach_battery_source(
        Arc::clone(&sources.battery_state),
        Duration::from_millis(config.shell().thermal_poll_interval_ms),
    );
    // Ток и напряжение батареи раз в секунду, пока журнал включён: ОДНО чтение «сейчас» без заявки на датчик,
    // поэтому сценарии замера тока (подписка `PowerSource`) журналу не мешают. Единица и знак тока — правила
    // устройства из той же секции `camera.scenarios.power`, по которой работают эти сценарии.
    flight_recorder.attach_battery_current(
        Arc::clone(&sources.battery_samples),
        DeviceCurrentConvention::from_power_config(&config.camera().scenarios.power),
    );
    flight_recorder.attach_performance_hint(config.render().video_path_ab.performance_hint);
}

/// Потоки RAW-кадров приложения и управление ими для сцены.
struct FrameStreams {
    /// Основной поток: задние и одиночные камеры; пишет в журнал.
    primary: RawStreamCreation,
    /// Вторичный поток: фронтальная камера Dual-Cam.
    secondary: RawStreamCreation,
    /// Управление потоками для RAW-сцены; `None` — каталога сцен нет (нулевая цена).
    scene_control: Option<Arc<SceneStreamControl>>,
}

/// Создаёт оба потока кадров и управление ими для сцены — ДО старта камеры.
fn create_frame_streams(
    config: &RuntimeConfig,
    flight_recorder: &FlightRecorderLink,
    settings: &AppSettingsStartup,
) -> FrameStreams {
    // Два потока RAW-кадров на приложение: основной для задних/одиночных камер и вторичный для фронталки в Dual-Cam (09).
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
    let primary = create_journaled_raw_stream(
        &provision_photo_stream_baseline(config.camera().raw_stream.clone(), video_pool_plan.photo_baseline()),
        flight_recorder.sink().clone(),
    );
    // Вторичный поток (фронталка Dual-Cam) в журнал не пишет: у него своя нумерация кадров, и записи двух потоков
    // с одним ключом `seq` перемешали бы связь «кадр ↔ файл».
    let secondary = create_raw_stream(&config.camera().raw_stream);
    // RAW-сцены (sim-04): тумблер доносится до потоков ДО старта камеры — первый же поток собирается с чтением кадров
    // процессором и очередью рекордера, если сцена включена. Нет каталога сцен — ничего не создаётся (нулевая цена).
    let scene_control = create_stream_control(
        config.raw_scene(),
        primary.stream.clone(),
        secondary.stream.clone(),
        settings.effective_raw_scene_switch(),
    );
    FrameStreams {
        primary,
        secondary,
        scene_control,
    }
}

/// Раздача сцен по домашней сети (sim-04b): владелец собирается над каталогом сцен. Нет каталога — нет и раздачи.
fn assemble_scene_sharing_for(
    config: &RuntimeConfig,
    scene_recording: Option<&SceneRecordingWiring>,
    flight_recorder: &FlightRecorderLink,
) -> Option<SceneSharingHandle> {
    let scene_sharing = scene_recording.and_then(|wiring| {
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
    scene_sharing
}

/// Подсказки производительности для потока рендера: платформенные или честное «не поддерживается».
fn performance_hints_service(support: PerformanceHintSupport) -> Arc<dyn PerformanceHintService> {
    match support {
        PerformanceHintSupport::Platform(service) => service,
        PerformanceHintSupport::Absent => Arc::new(NoPerformanceHints::new(
            "платформа не даёт подсказок производительности",
        )),
    }
}

/// Запускает маршрутизатор событий на своём потоке.
fn spawn_router_thread(router: EventRouter) -> Result<JoinHandle<()>, AssemblyError> {
    // Участник очереди ходов; его тик 50 мс в пошаговом режиме идёт по часам водителя (очередь событий).
    turns::spawn(
        thread::Builder::new().name("fasticamera-router".to_owned()),
        move || {
            // Сценарии изолированы внутри маршрутизатора; сюда долетает только паника его
            // собственного кода — громко, потому что без маршрутизатора события никто не читает.
            if let Err(panic) = run_guarded(|| router.run()) {
                tracing::error!(target: "fasticamera::router", panic = %panic.log_text(), "маршрутизатор событий упал");
            }
        },
    )
    .map_err(AssemblyError::RouterThread)
}
