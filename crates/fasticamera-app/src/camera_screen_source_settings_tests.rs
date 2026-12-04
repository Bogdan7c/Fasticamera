//! Настройки пользователя сквозь настоящий источник кадров экрана: экран просит изменение, исполнитель меняет значение у
//! владельца (`app-config`), а получатели (движок, рендер, план снимка, сам экран) узнают о нём. Проверяем то, что
//! видят получатели: какие команды и сколько раз до них дошли, что лежит в плане снимка и на диске.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig};
use camera_contract::control::{ExposureBias, ExposureTime};
use camera_contract::three_a::{FlickerProtectionSetting, LowLightPriority, MainsFrequency};
use camera_core::StreamingPause;
use camera_core::white::{WhiteFollowSpeed, WhiteResumeRule};
use camera_screen::modes::CaptureMode;
use camera_screen::tools::ToolId;
use camera_screen::{CameraFacts, CameraPresence, ScreenAction};
use isp_model::lens_shading::LensShadingControl;
use render_loop::viewfinder::ViewfinderCommand;
use settings_contract::{
    EncoderQuality, ExposureBiasEv, FlickerProtection, Haptics, LensShadingSetting, LowLightIsoThreshold,
    LowLightMaxShutter, LowLightPrioritySetting, PhotoFormat, Preserve, RememberedAspect, RememberedRaw, SettingChange,
    ShootingMemory, TimerSeconds, TimerSlotsDraft,
};
use still_contract::plan::PrimaryFormat;

use super::*;
use crate::app_settings::delivery::Delivery;
use crate::app_settings::engine_port::EngineSettingsPort;
use crate::app_settings::{SettingsCounters, SettingsWiring};
use crate::still_plan_settings::StillPlanSettingsSource;
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};

/// Что получил движок.
#[derive(Debug, Clone, Copy, PartialEq)]
enum EngineCall {
    Flicker(FlickerProtectionSetting),
    LowLight(LowLightPriority),
    MaxShutter(ExposureTime),
    Rule(WhiteResumeRule),
    Speed(WhiteFollowSpeed),
    Pause(StreamingPause),
}

/// Движок-подставка: записывает каждую попытку и отвечает заданным итогом.
struct FakeEngine {
    calls: Mutex<Vec<EngineCall>>,
    answer: Mutex<Delivery>,
}

impl FakeEngine {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            answer: Mutex::new(Delivery::Accepted),
        })
    }

    fn record(&self, call: EngineCall) -> Delivery {
        self.calls.lock().expect("замок").push(call);
        *self.answer.lock().expect("замок")
    }

    fn calls(&self) -> Vec<EngineCall> {
        self.calls.lock().expect("замок").clone()
    }

    fn flickers(&self) -> Vec<FlickerProtectionSetting> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                EngineCall::Flicker(setting) => Some(setting),
                _ => None,
            })
            .collect()
    }

    fn pauses(&self) -> Vec<StreamingPause> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                EngineCall::Pause(pause) => Some(pause),
                _ => None,
            })
            .collect()
    }

    fn low_lights(&self) -> Vec<LowLightPriority> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                EngineCall::LowLight(priority) => Some(priority),
                _ => None,
            })
            .collect()
    }

    fn max_shutters(&self) -> Vec<ExposureTime> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                EngineCall::MaxShutter(max_shutter) => Some(max_shutter),
                _ => None,
            })
            .collect()
    }

    fn answer_with(&self, answer: Delivery) {
        *self.answer.lock().expect("замок") = answer;
    }
}

struct SharedEngine(Arc<FakeEngine>);

impl EngineSettingsPort for SharedEngine {
    fn set_flicker_protection(&self, setting: FlickerProtectionSetting) -> Delivery {
        self.0.record(EngineCall::Flicker(setting))
    }
    fn set_low_light_priority(&self, priority: LowLightPriority) -> Delivery {
        self.0.record(EngineCall::LowLight(priority))
    }
    fn set_photo_auto_max_shutter(&self, max_shutter: ExposureTime) -> Delivery {
        self.0.record(EngineCall::MaxShutter(max_shutter))
    }
    fn set_white_resume_rule(&self, rule: WhiteResumeRule) -> Delivery {
        self.0.record(EngineCall::Rule(rule))
    }
    fn set_white_follow_speed(&self, speed: WhiteFollowSpeed) -> Delivery {
        self.0.record(EngineCall::Speed(speed))
    }
    fn set_streaming_pause(&self, pause: StreamingPause) -> Delivery {
        self.0.record(EngineCall::Pause(pause))
    }
}

/// Рендер-подставка: записывает регулировки, доставка управляется тестом.
#[derive(Default)]
struct ScriptedRender {
    adjustments: Mutex<Vec<RenderAdjustment>>,
    refuse: Mutex<bool>,
}

impl ScriptedRender {
    fn lens_shading_commands(&self) -> Vec<LensShadingControl> {
        self.adjustments
            .lock()
            .expect("замок")
            .iter()
            .filter_map(|adjustment| match adjustment {
                RenderAdjustment::Viewfinder(ViewfinderCommand::SetLensShading(control)) => Some(*control),
                _ => None,
            })
            .collect()
    }
}

impl RenderControl for ScriptedRender {
    fn adjust(&self, adjustment: RenderAdjustment) -> ControlDelivery {
        self.adjustments.lock().expect("замок").push(adjustment);
        if *self.refuse.lock().expect("замок") {
            ControlDelivery::RenderGone
        } else {
            ControlDelivery::Delivered
        }
    }

    fn ui_overlay(&self, _command: render_loop::ui_overlay::UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }
}

/// Вибро-отклик, который записывает сыгранное.
#[derive(Default)]
struct RecordingHaptics(Mutex<Vec<HapticPattern>>);

impl HapticsService for RecordingHaptics {
    fn play(&self, pattern: HapticPattern) -> HapticOutcome {
        self.0.lock().expect("замок").push(pattern);
        HapticOutcome::Queued(shell_contract::haptics::HapticRealizationKind::Waveform)
    }
}

/// Порт камеры, который помнит намерения экрана (EV).
#[derive(Default)]
struct RecordingCamera(Arc<Mutex<Vec<ScreenCameraIntent>>>);

impl CameraIntentPort for RecordingCamera {
    fn deliver(&self, intent: ScreenCameraIntent) -> CameraIntentOutcome {
        self.0.lock().expect("замок").push(intent);
        CameraIntentOutcome::Sent(CommandId(1))
    }
}

/// Снятие, которое записывает запросы снимка.
#[derive(Default)]
struct RecordingCapture(Mutex<Vec<ShotRequest>>);

impl CaptureService for RecordingCapture {
    fn submit(&self, request: ShotRequest, _look: look_contract::LookRecipe, _now: MonotonicNanos) -> SubmitOutcome {
        self.0.lock().expect("замок").push(request);
        SubmitOutcome::Accepted
    }
}

/// Факты камеры, которыми тест управляет: «стартует» → «живая».
struct ScriptedFacts(Arc<Mutex<CameraPresence>>);

impl CameraFactsSource for ScriptedFacts {
    fn current_facts(&mut self) -> CameraFacts {
        let presence = *self.0.lock().expect("замок");
        match presence {
            CameraPresence::Live => LiveFacts.current_facts(),
            other => CameraFacts {
                presence: other,
                ..CameraFacts::STARTING
            },
        }
    }

    fn diagnostics(&self) -> FactsDiagnostics {
        FactsDiagnostics::default()
    }
}

static NEXT_DIRECTORY: AtomicU32 = AtomicU32::new(0);

fn temp_directory() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "fasticamera-screen-settings-{}-{}",
        std::process::id(),
        NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).expect("папка создана");
    path
}

/// Хранилище в файле временной папки без пауз записи.
fn file_store(path: &std::path::Path) -> SettingsStore {
    let config = StoreConfig {
        min_write_interval_ms: 0,
        ..StoreConfig::default()
    };
    SettingsStore::open(path, &config, LegacyWhiteSource::UnavailableThisRun)
        .expect("конфиг верен")
        .store
}

fn memory_store() -> SettingsStore {
    let config = StoreConfig {
        mode: app_config::StoreMode::InMemory,
        ..StoreConfig::default()
    };
    SettingsStore::open(
        std::path::Path::new("."),
        &config,
        LegacyWhiteSource::UnavailableThisRun,
    )
    .expect("конфиг верен")
    .store
}

/// Экран с настоящим исполнителем настроек и записывающими получателями.
struct Stand {
    source: CameraScreenSource,
    sender: crate::camera_screen_input::ScreenInputSender,
    board: Arc<ScreenBoard>,
    store: SettingsStore,
    engine: Arc<FakeEngine>,
    render: Arc<ScriptedRender>,
    haptics: Arc<RecordingHaptics>,
    camera_intents: Arc<Mutex<Vec<ScreenCameraIntent>>>,
    capture: Arc<RecordingCapture>,
    still_plan: StillPlanSettingsSource,
    presence: Arc<Mutex<CameraPresence>>,
    now_ms: i64,
}

impl Stand {
    /// Экран над хранилищем; камера сразу «живая».
    fn start(store: SettingsStore) -> Self {
        let mut stand = Self::start_with_presence(store, CameraPresence::Live);
        stand.frames(2);
        stand
    }

    fn start_with_presence(store: SettingsStore, presence: CameraPresence) -> Self {
        let engine = FakeEngine::new();
        let render = Arc::new(ScriptedRender::default());
        let haptics = Arc::new(RecordingHaptics::default());
        let capture = Arc::new(RecordingCapture::default());
        let camera = RecordingCamera::default();
        let camera_intents = Arc::clone(&camera.0);
        let still_plan = StillPlanSettingsSource::default();
        let presence = Arc::new(Mutex::new(presence));
        let wiring = SettingsWiring {
            store: store.clone(),
            still_plan: still_plan.clone(),
        };
        let runtime = wiring.runtime_for_screen(Box::new(SharedEngine(Arc::clone(&engine))), render.clone());
        let (sender, receiver) = screen_input_channel(16);
        let board = Arc::new(ScreenBoard::default());
        let source = CameraScreenSource::new(ScreenSourceParts {
            look_white_stops: crate::look_white_stops::LookWhiteStopsWatcher::silent(),
            scope_labels: crate::scope_labels::ScopeLabelsWatcher::silent(),
            screen: CameraScreen::new(
                ScreenConfig::default(),
                ui_kit::tokens::UiKitTokens::default(),
                ui_core::time::MotionPreference::Full,
            )
            .expect("экран"),
            input: receiver,
            facts: Box::new(ScriptedFacts(Arc::clone(&presence))),
            look_facts: None,
            gravity: GravityLink::Unavailable {
                reason: "тест".to_owned(),
            },
            executor: EffectExecutor::new(EffectTargets {
                camera: Box::new(camera),
                haptics: Arc::clone(&haptics) as Arc<dyn HapticsService>,
                commands: Arc::new(QuietCommands),
                render: render.clone(),
                capture: Arc::clone(&capture) as Arc<dyn CaptureService>,
                shutter_sound: Arc::new(crate::camera_screen_service::SilentShutterSound::default()),
                lens: camera_contract::zoom::LensIntentChannel::new(),
                look: None,
            })
            .with_settings(runtime),
            board: Arc::clone(&board),
            report_min_interval: Duration::ZERO,
        });
        Self {
            source,
            sender,
            board,
            store,
            engine,
            render,
            haptics,
            camera_intents,
            capture,
            still_plan,
            presence,
            now_ms: 0,
        }
    }

    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.now_ms += 16;
            self.source.produce_frame(&frame_request(self.now_ms)).expect("кадр");
        }
    }

    fn act(&mut self, action: ScreenAction) {
        self.sender.send_action(action);
        self.frames(2);
    }

    /// Открывает страницу настроек тем же путём, что человек: шторка → пункт SETTINGS.
    fn open_settings_page(&mut self) {
        self.act(ScreenAction::ControlsMenuOpenRequested);
        self.act(ScreenAction::ControlsItemSelected(ToolId::Settings));
    }

    fn close_settings_page(&mut self) {
        self.act(ScreenAction::SettingsBackRequested);
    }

    fn change(&mut self, change: SettingChange) {
        self.act(ScreenAction::SettingChangeRequested(change));
    }

    fn counters(&self) -> SettingsCounters {
        self.board.latest().expect("отчёт").effects.settings
    }

    fn go_live(&mut self) {
        *self.presence.lock().expect("замок") = CameraPresence::Live;
        self.frames(2);
    }

    fn intents(&self) -> Vec<ScreenCameraIntent> {
        self.camera_intents.lock().expect("замок").clone()
    }
}

const PROTECT_50: FlickerProtectionSetting = FlickerProtectionSetting::Protect(MainsFrequency::Hz50);
const PROTECT_60: FlickerProtectionSetting = FlickerProtectionSetting::Protect(MainsFrequency::Hz60);

#[test]
fn a_fresh_screen_tells_every_receiver_the_current_values_once_and_then_stays_quiet() {
    let mut stand = Stand::start(memory_store());
    stand.frames(6);
    assert_eq!(
        stand.engine.flickers(),
        vec![FlickerProtectionSetting::Off],
        "защита: одна команда"
    );
    assert_eq!(
        stand
            .engine
            .calls()
            .iter()
            .filter(|call| matches!(call, EngineCall::Rule(_)))
            .count(),
        1
    );
    assert_eq!(
        stand.engine.pauses(),
        vec![StreamingPause::Running],
        "камера на ходу: «идёт» один раз"
    );
    assert_eq!(stand.render.lens_shading_commands().len(), 1);
    let counters = stand.counters();
    assert_eq!((counters.facts_sent, counters.shooting_restores_sent), (1, 1));
}

#[test]
fn a_flicker_change_reaches_the_engine_exactly_once_and_a_refusal_is_retried_until_taken() {
    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    stand.change(SettingChange::Flicker(FlickerProtection::Mains50Hz));
    stand.frames(4);
    assert_eq!(
        stand.engine.flickers(),
        vec![FlickerProtectionSetting::Off, PROTECT_50],
        "стартовое значение и ровно одна смена"
    );

    // Очередь движка полна: значение повторяется на каждом кадре, пока не примут, и больше не шлётся.
    stand.engine.answer_with(Delivery::QueueFull);
    stand.change(SettingChange::Flicker(FlickerProtection::Mains60Hz));
    let refused = stand
        .engine
        .flickers()
        .iter()
        .filter(|setting| **setting == PROTECT_60)
        .count();
    assert!(refused >= 2, "отказ повторяется на следующих кадрах: {refused}");
    stand.engine.answer_with(Delivery::Accepted);
    stand.frames(2);
    let tries_when_accepted = stand.engine.flickers().len();
    stand.frames(6);
    assert_eq!(
        stand.engine.flickers().len(),
        tries_when_accepted,
        "принятое больше не шлётся"
    );
    assert_eq!(stand.engine.flickers().last(), Some(&PROTECT_60));
    assert!(stand.counters().flicker.queue_full >= 2, "отказы сосчитаны");
    // Принятые в движок значения не затронули других получателей: правило и скорость белого не пересылались.
    let rule_calls = stand
        .engine
        .calls()
        .iter()
        .filter(|call| matches!(call, EngineCall::Rule(_)))
        .count();
    assert_eq!(rule_calls, 1, "правило белого не повторялось из-за чужого отказа");
}

#[test]
fn a_changed_value_equal_to_the_current_one_sends_nothing() {
    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    let before = stand.engine.calls().len();
    stand.change(SettingChange::Flicker(FlickerProtection::Off));
    stand.frames(3);
    assert_eq!(
        stand.engine.calls().len(),
        before,
        "значение то же — получатели не тревожатся"
    );
    assert_eq!(stand.counters().changes_already_in_state, 1);
}

#[test]
fn the_white_rule_and_speed_reach_the_engine() {
    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    stand.change(SettingChange::WhiteOnReturn(settings_contract::WhiteOnReturn::KeepLast));
    stand.change(SettingChange::WhiteFollowSpeed(
        settings_contract::WhiteFollowSpeed::Ms1000,
    ));
    let calls = stand.engine.calls();
    assert!(
        calls.contains(&EngineCall::Rule(WhiteResumeRule::KeepLast)),
        "{calls:?}"
    );
    assert!(
        calls.contains(&EngineCall::Speed(WhiteFollowSpeed::from_millis(1000).expect("мс"))),
        "{calls:?}"
    );
}

#[test]
fn lens_shading_reaches_the_render_and_a_refusing_render_is_retried() {
    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    stand.change(SettingChange::LensShading(LensShadingSetting::Off));
    let commands = stand.render.lens_shading_commands();
    assert_eq!(commands.len(), 2, "стартовое и одна смена: {commands:?}");
    assert_eq!(commands[1], LensShadingControl::Disabled);

    *stand.render.refuse.lock().expect("замок") = true;
    stand.change(SettingChange::LensShading(LensShadingSetting::On(
        settings_contract::ShadingStrength::Half,
    )));
    let tried = stand.render.lens_shading_commands().len();
    assert!(tried >= 4, "рендер отказал: повтор на каждом кадре ({tried})");
    *stand.render.refuse.lock().expect("замок") = false;
    stand.frames(3);
    let accepted = stand.render.lens_shading_commands().len();
    stand.frames(5);
    assert_eq!(stand.render.lens_shading_commands().len(), accepted, "принято — тишина");
    assert!(matches!(
        stand.render.lens_shading_commands().last(),
        Some(LensShadingControl::Enabled(strength)) if (strength.value() - 0.5).abs() < 1e-6
    ));
}

#[test]
fn the_quality_goes_into_the_still_plan_and_a_copy_taken_before_keeps_the_old_value() {
    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    let planned_before = stand.still_plan.current();
    assert_eq!(planned_before.quality.heif.get(), 95);
    stand.change(SettingChange::HeifQuality(
        EncoderQuality::try_from(70).expect("в диапазоне"),
    ));
    assert_eq!(
        stand.still_plan.current().quality.heif.get(),
        70,
        "следующий снимок возьмёт новое"
    );
    assert_eq!(
        planned_before.quality.heif.get(),
        95,
        "снимок, планируемый до смены, не меняется"
    );
}

#[test]
fn the_photo_format_chosen_in_settings_reaches_the_next_shot_request() {
    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    stand.change(SettingChange::PhotoFormat(PhotoFormat::Jpeg));
    stand.close_settings_page();
    stand.act(ScreenAction::ShutterTapped {
        at: MonotonicNanos::from_nanos(stand.now_ms * 1_000_000),
    });
    let requests = stand.capture.0.lock().expect("замок").clone();
    assert_eq!(requests.len(), 1, "снимок запрошен");
    assert_eq!(requests[0].primary_format, PrimaryFormat::Jpeg);
}

#[test]
fn an_accepted_change_survives_a_restart_of_the_store() {
    let path = temp_directory();
    {
        let mut stand = Stand::start(file_store(&path));
        stand.open_settings_page();
        stand.change(SettingChange::PhotoFormat(PhotoFormat::Jpeg));
        stand.store.flush();
    }
    assert_eq!(file_store(&path).snapshot().settings.photo.format, PhotoFormat::Jpeg);
    std::fs::remove_dir_all(path).expect("уборка");
}

#[test]
fn haptics_off_mutes_the_feedback_and_counts_it() {
    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    let slot = |seconds: u8| TimerSeconds::try_from(seconds).expect("из ряда");
    let not_increasing = SettingChange::TimerSlots(TimerSlotsDraft {
        short: slot(10),
        medium: slot(5),
        long: slot(3),
    });
    // Отказ владельца возвращается экрану и звучит хаптикой «ошибка» (пока отклик включён).
    stand.change(not_increasing);
    assert_eq!(
        stand.counters().changes_rejected,
        1,
        "отказ дошёл до владельца и сосчитан"
    );
    assert_eq!(
        stand.haptics.0.lock().expect("замок").clone(),
        vec![HapticPattern::Error],
        "SettingRejected дошёл до экрана, и тот ответил хаптикой"
    );

    stand.change(SettingChange::Haptics(Haptics::Off));
    stand.change(not_increasing);
    assert_eq!(
        stand.haptics.0.lock().expect("замок").len(),
        1,
        "при «Вибро-отклик: выкл» вторая вибрация не сыграна"
    );
    assert_eq!(stand.counters().haptics_muted, 1);
    assert_eq!(stand.counters().changes_rejected, 2);
}

#[test]
fn the_camera_is_paused_while_the_page_is_open_and_resumed_on_close_with_retries() {
    let mut stand = Stand::start(memory_store());
    assert_eq!(stand.engine.pauses(), vec![StreamingPause::Running]);
    stand.open_settings_page();
    assert_eq!(
        stand.engine.pauses(),
        vec![StreamingPause::Running, StreamingPause::Paused]
    );
    stand.frames(5);
    assert_eq!(
        stand.engine.pauses().len(),
        2,
        "уровень не повторяется, пока не изменился"
    );

    stand.engine.answer_with(Delivery::QueueFull);
    stand.close_settings_page();
    stand.frames(3);
    let attempts = stand.engine.pauses().len();
    assert!(
        attempts >= 2 + 3,
        "«Running» отказан: повтор на каждом кадре ({attempts})"
    );
    stand.engine.answer_with(Delivery::Accepted);
    stand.frames(2);
    assert_eq!(stand.engine.pauses().last(), Some(&StreamingPause::Running));
    let settled = stand.engine.pauses().len();
    stand.frames(5);
    assert_eq!(stand.engine.pauses().len(), settled);
}

#[test]
fn a_screen_that_dies_with_the_page_open_does_not_leave_the_camera_paused() {
    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    assert_eq!(stand.engine.pauses().last(), Some(&StreamingPause::Paused));
    let engine = Arc::clone(&stand.engine);
    drop(stand);
    assert_eq!(
        engine.pauses().last(),
        Some(&StreamingPause::Running),
        "конец жизни экрана снимает паузу"
    );
}

#[test]
fn a_restored_ev_arriving_before_the_camera_is_live_reaches_the_camera_when_it_becomes_live() {
    let store = memory_store();
    store.apply(SettingChange::PreserveExposure(Preserve::Keep));
    store.apply(SettingChange::PreserveAspect(Preserve::Keep));
    store.apply(SettingChange::PreserveRaw(Preserve::Keep));
    store.remember_shooting(ShootingMemory {
        aspect: RememberedAspect::Square,
        raw: RememberedRaw::On,
        exposure_bias: ExposureBiasEv::try_from(-1.0).expect("в диапазоне"),
    });

    let mut stand = Stand::start_with_presence(store.clone(), CameraPresence::Starting);
    stand.frames(3);
    let report = stand.board.latest().expect("отчёт");
    assert_eq!(
        report.capture_settings.aspect,
        camera_screen::settings::AspectRatio::Square,
        "aspect применён сразу"
    );
    assert_eq!(
        report.capture_settings.raw,
        camera_screen::settings::RawCapture::On,
        "RAW применён сразу"
    );
    assert!(
        !stand
            .intents()
            .iter()
            .any(|intent| matches!(intent, ScreenCameraIntent::SetExposureBias(_))),
        "камеры ещё нет: EV отложено, а не потеряно и не отправлено в пустоту"
    );

    stand.go_live();
    let bias = stand.intents().into_iter().find_map(|intent| match intent {
        ScreenCameraIntent::SetExposureBias(bias) => Some(bias),
        _ => None,
    });
    assert_eq!(
        bias,
        Some(ExposureBias::from_ev(-1.0).expect("EV")),
        "отложенное EV ушло камере, когда она ожила"
    );

    // Переустановка экрана (новый источник над тем же хранилищем) получает запомненное снова.
    drop(stand);
    let mut reinstalled = Stand::start_with_presence(store, CameraPresence::Live);
    reinstalled.frames(3);
    assert_eq!(
        reinstalled.board.latest().expect("отчёт").capture_settings.aspect,
        camera_screen::settings::AspectRatio::Square,
        "новый экран тоже получил запомненную съёмку"
    );
    let _ = CaptureMode::Photo;
}

#[test]
fn low_light_priority_and_iso_limit_changes_reach_the_engine_live() {
    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    stand.change(SettingChange::LowLightIsoThreshold(LowLightIsoThreshold::Iso400));
    stand.change(SettingChange::LowLightPriority(LowLightPrioritySetting::ShutterFirst));
    stand.change(SettingChange::LowLightMaxShutter(LowLightMaxShutter::Fps5));
    assert_eq!(
        stand.engine.low_lights(),
        vec![
            LowLightPriority::FrameRateFirst { iso_threshold: 800 },
            LowLightPriority::FrameRateFirst { iso_threshold: 400 },
            LowLightPriority::ShutterFirst,
        ]
    );
    assert_eq!(
        stand.engine.max_shutters(),
        vec![
            ExposureTime::new(Duration::from_millis(50)).expect("50 ms"),
            ExposureTime::new(Duration::from_millis(200)).expect("200 ms"),
        ]
    );
}

#[test]
fn denoise_mode_and_alignment_changes_reach_the_renderer_live() {
    use render_loop::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
    use settings_contract::{DenoiseModeSetting, ImageAlignmentSetting};

    let mut stand = Stand::start(memory_store());
    stand.open_settings_page();
    stand.change(SettingChange::DenoiseMode(DenoiseModeSetting::ChromaOnly));
    stand.change(SettingChange::DenoiseImageAlignment(ImageAlignmentSetting::Off));
    stand.change(SettingChange::DenoiseMode(DenoiseModeSetting::Off));

    let adjustments = stand.render.adjustments.lock().expect("замок");
    let modes: Vec<ViewfinderDenoiseMode> = adjustments
        .iter()
        .filter_map(|adj| match adj {
            RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseMode(mode)) => Some(*mode),
            _ => None,
        })
        .collect();
    let alignments: Vec<ViewfinderDenoiseAlignment> = adjustments
        .iter()
        .filter_map(|adj| match adj {
            RenderAdjustment::Viewfinder(ViewfinderCommand::SetDenoiseAlignment(align)) => Some(*align),
            _ => None,
        })
        .collect();
    assert_eq!(
        modes,
        vec![
            ViewfinderDenoiseMode::Bilateral5x5,
            ViewfinderDenoiseMode::ChromaOnlyHalfRes,
            ViewfinderDenoiseMode::Off,
        ]
    );
    assert_eq!(
        alignments,
        vec![
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderDenoiseAlignment::GyroOnly,
        ]
    );
}
