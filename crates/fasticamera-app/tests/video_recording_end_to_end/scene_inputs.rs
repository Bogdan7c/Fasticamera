//! Входы для порта на сквозном стенде RAW-сцены (sim-05, пункт 7 задания P7): «экран камеры → службы → настоящий
//! журнал → настоящая сцена на накопителе», а читает результат НАСТОЯЩИЙ читатель входов (`scene_inputs::SceneInputs`) и
//! проверка приёмки (`input_journal::scene_check`), как на телефоне.
//!
//! Настоящие: экран, исполнитель настроек (`SettingsRuntime`), исполнитель вида (`LookEffects`), движок камеры (на
//! fake-бэкенде, журнал подключён), служба сцены с рекордером, журнал, боевая сборка частей конфигурации сцены
//! (`scene_config_sources`). Подставные: кадры камеры сцены, рендер, датчики, микрофон.
//!
//! Что доказывается (наблюдаемый итог в каталоге сцены):
//! * настройка, изменённая ЗАДОЛГО до старта (дольше предыстории журнала), лежит в начале файла как `settings_state` с
//!   причиной `journal_file_start`, а записи об изменении в файле нет;
//! * закреп запуска сильнее выбора человека: в `settings_state` действующее значение и имя закрепа; смена закреплённого
//!   пункта посреди сцены записи об изменении не даёт, смена обычного — даёт ровно изменившийся лист;
//! * вид картинки повторён в начале файла (`look_recipe`);
//! * снимок настроек в сцене (`config-app-settings.json`) разворачивается без расхождений в те же настройки, что записал
//!   владелец, часть `versions` и профиль виньетирования лежат в сцене, ревизия сборки — в заголовке журнала;
//! * слои журнала выключены (так и есть: включён только тумблер сцены), а входы на месте (FR108).

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app_config::{LaunchPins, unfold_settings_snapshot};
use camera_contract::ids::LensFacing;
use camera_contract::zoom::{LensIntent, StandbyDemand, ZoomGesture, ZoomRatio};
use camera_screen::ScreenAction;
use camera_screen::modes::CaptureMode;
use fasticamera::build_info::BuildInfo;
use fasticamera::device_config::DeviceConfig;
use fasticamera::input_journal::EffectiveSettings;
use fasticamera::input_journal::scene_check::{
    ExpectedAction, SceneInputsExpectations, SnapshotVerdict, StabilizerDeliveryExpectation, StandingEvidence,
    check_scene_inputs,
};
use fasticamera::look_service::{LookHandle, LookService, LookStartup, NoLookPersistence};
use fasticamera::scene_platform::{SceneConfigInputs, SceneConfigTexts, scene_config_sources};
use fasticamera::scene_recording::SceneConfigSource;
use frame_journal::input_reader::JournalInput;
use frame_journal::record::{InputCause, InputKind};
use raw_series::scene::{ConfigPart, SceneCompletion, SceneReader};
use raw_series_recorder::ConfigSnapshot;
use scene_inputs::{JournalInputsState, SceneInputs};
use settings_contract::{EvStep, MeteringPeriod, RawSceneSwitch, SettingChange};

use super::scene_parts::{JournalMode, ScenePlatformParts};
use super::screen_stand::{ScreenStand, StandOptions};

/// Источник частей конфигурации, который наполняют ПОСЛЕ сборки стенда: хранилище настроек рождается внутри стенда, а
/// службе сцены источник нужен при её создании.
#[derive(Default)]
struct LateConfig(Mutex<Option<Arc<dyn SceneConfigSource>>>);

impl LateConfig {
    fn set(&self, source: Arc<dyn SceneConfigSource>) {
        *self.0.lock().expect("замок") = Some(source);
    }
}

impl SceneConfigSource for LateConfig {
    fn snapshots(&self) -> Vec<ConfigSnapshot> {
        self.0
            .lock()
            .expect("замок")
            .as_ref()
            .map_or_else(Vec::new, |source| source.snapshots())
    }
}

fn period(value: u8) -> MeteringPeriod {
    MeteringPeriod::try_from(value).expect("допустимая частота замера")
}

/// Дольше предыстории журнала (2 с): то, что сделано раньше, в файл попадает только как состояние в силе.
const LONGER_THAN_JOURNAL_PREHISTORY: Duration = Duration::from_millis(2_200);

fn oneplus() -> DeviceConfig {
    DeviceConfig {
        make: Some("OnePlus".to_owned()),
        model: Some("CPH2447".to_owned()),
    }
}

/// Стенд в режиме видео с включённым тумблером «RAW Scene», настоящим журналом, настоящим видом и боевыми частями
/// конфигурации сцены.
fn inputs_stand(label: &str, pins: LaunchPins) -> (ScreenStand, ScenePlatformParts) {
    let late = Arc::new(LateConfig::default());
    let (parts, service) =
        ScenePlatformParts::assemble_with_config(label, JournalMode::EnabledByRawSceneToggle, |_| {}, late.clone());
    let look = LookHandle::new(LookService::new(
        look_presets::PresetLibrary::new(
            look_presets::PresetStoreConfig::default()
                .builtin_catalog(&fasticamera::look_startup::catalog_environment(
                    &render_loop::config::RenderLoopConfig::default(),
                ))
                .expect("встроенные пресеты верны"),
        ),
        Box::new(NoLookPersistence),
        LookStartup::InMemoryOnly,
    ));
    let mut stand = ScreenStand::start(StandOptions {
        scene_service: Some(service),
        journal: parts.journal_link(),
        look: Some(look.clone()),
        launch_pins: pins,
        ..StandOptions::default()
    });
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    stand.store.apply(SettingChange::DebugRawScene(RawSceneSwitch::On));
    stand.ui_frames(4);
    late.set(Arc::new(SceneConfigTexts::new(scene_config_sources(
        SceneConfigInputs {
            settings_store: &stand.store,
            launch_config_text: Some(r#"{"launch":"e2e"}"#),
            look: &look,
            presets_file: parts.root.path().join("look-presets.json"),
            build: &BuildInfo::current(),
            device: &oneplus(),
        },
    ))));
    (stand, parts)
}

/// Снимает сцену: задолго до старта меняется настройка, посреди сцены — другие, и человек делает зум.
/// Возвращает каталог сцены и действующие настройки НА МОМЕНТ СТАРТА (снимок сцены снимается на старте, а не на конце).
fn record_scene_with_inputs(
    stand: &mut ScreenStand,
    parts: &ScenePlatformParts,
) -> (std::path::PathBuf, EffectiveSettings) {
    // Выбор человека меняется ЗАДОЛГО до старта: в файл журнала это попадёт только состоянием в силе.
    stand.store.apply(SettingChange::EvStep(EvStep::Whole));
    stand.store.apply(SettingChange::MeteringPeriod(period(3)));
    stand.ui_frames(4);
    std::thread::sleep(LONGER_THAN_JOURNAL_PREHISTORY);
    stand.ui_frames(2);

    let at_start = EffectiveSettings::of(&stand.store.snapshot().settings, &stand.store.launch_pins());
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    stand.pump_until("сцена пошла", |s| s.report().state.video_recorder_recording);
    let begun = std::time::Instant::now();
    stand.pump_until("прошёл разгон сцены", |_| {
        begun.elapsed() > Duration::from_millis(300)
    });

    // Посреди сцены: изменение обычного пункта, изменение закреплённого пункта и жест зума.
    stand.store.apply(SettingChange::EvStep(EvStep::Half));
    stand.store.apply(SettingChange::MeteringPeriod(period(5)));
    stand.ui_frames(4);
    stand.publish_lens_intent(LensIntent {
        facing: LensFacing::Back,
        ratio: ZoomRatio::ONE,
        gesture: ZoomGesture::Discrete,
        standby: StandbyDemand::NotNeeded,
    });
    stand.complete_camera_frames(3);
    let after_changes = std::time::Instant::now();
    stand.pump_until("сцена пишет после изменений", |_| {
        after_changes.elapsed() > Duration::from_millis(150)
    });

    stand.tap(shutter);
    stand.pump_until("сцена закрыта", |_| {
        parts
            .scene_directories()
            .first()
            .and_then(|directory| SceneReader::open(directory).ok())
            .is_some_and(|reader| matches!(reader.completion(), SceneCompletion::Ended { .. }))
    });
    (parts.scene_directories()[0].clone(), at_start)
}

fn no_expectations() -> SceneInputsExpectations {
    SceneInputsExpectations {
        actions_during_scene: Vec::new(),
        actions_before_scene: Vec::new(),
        stabilizer: StabilizerDeliveryExpectation::NotExpected,
    }
}

/// Текст части конфигурации сцены (паникует, если части нет: тест ждёт её).
fn text_of(scene: &SceneInputs, part: &ConfigPart) -> String {
    let text = scene
        .config_text(part)
        .expect("часть читается")
        .expect("нужной части конфигурации в сцене нет");
    String::from_utf8(text.bytes).expect("UTF-8")
}

#[test]
fn a_scene_carries_every_input_the_port_needs_with_the_journal_layers_off() {
    let pins = LaunchPins {
        metering_period: Some(period(9)),
        ..LaunchPins::default()
    };
    let (mut stand, parts) = inputs_stand("inputs-scene", pins);
    let (directory, at_start) = record_scene_with_inputs(&mut stand, &parts);

    let scene = SceneInputs::open(&directory).expect("сцена читается читателем входов");
    let JournalInputsState::Available(inputs) = scene.journal() else {
        panic!("в сцене нет входов журнала: {:?}", scene.journal());
    };

    // Журнал схемы 3 без дыр; слои выключены (включён только тумблер сцены), а входы на месте.
    assert_eq!(inputs.schema, frame_journal::JOURNAL_SCHEMA_VERSION);
    assert!(
        inputs.ordinal_gaps.is_empty(),
        "дыр в номерах нет: {:?}",
        inputs.ordinal_gaps
    );
    assert_eq!(inputs.unreadable_lines, 0);

    // Состояние в силе в начале файла: действующие настройки с закрепом (9, а не выбранные человеком 3 и 5).
    let (state_n, settings, pinned) = inputs
        .lines
        .iter()
        .find_map(|line| match &line.input {
            JournalInput::SettingsState(state) if state.cause == InputCause::JournalFileStart => {
                Some((line.n, state.settings.clone(), state.pinned.clone()))
            }
            _ => None,
        })
        .expect("настройки в начале файла");
    assert_eq!(pinned, ["metering_period"]);
    assert_eq!(
        settings["advanced"]["metering_period"],
        serde_json::to_value(period(9)).expect("JSON")
    );
    assert_eq!(
        settings["exposure"]["ev_step"], "whole",
        "изменение, сделанное задолго до старта, лежит в состоянии начала файла: {settings}"
    );

    // Изменения посреди сцены: изменился обычный пункт — запись есть, закреплённый — записи нет. Ни одно изменение,
    // сделанное до старта, в файл отдельной записью не попало.
    let changes: Vec<_> = inputs
        .lines
        .iter()
        .filter_map(|line| match &line.input {
            JournalInput::SettingsChange(change) => Some((line.n, change)),
            _ => None,
        })
        .collect();
    assert_eq!(
        changes.len(),
        1,
        "одна запись об изменении (EvStep → Half): {changes:?}"
    );
    let (change_n, change) = changes[0];
    assert!(state_n < change_n, "состояние начала файла стоит раньше изменения по n");
    assert_eq!(change.changes.len(), 1);
    assert!(change.changes[0].path.ends_with("ev_step"), "{:?}", change.changes[0]);
    assert_eq!(change.changes[0].value, serde_json::json!("half"));

    // Вид картинки повторён в начале файла.
    assert!(
        inputs
            .lines
            .iter()
            .any(|line| line.input.kind() == InputKind::LookRecipe
                && scene_inputs::cause_of(&line.input) == InputCause::JournalFileStart),
        "look_recipe начала файла: {:?}",
        inputs.counts_by_kind()
    );
    // Жест зума — вход человека с причиной «команда».
    assert!(
        inputs
            .lines
            .iter()
            .any(|line| line.input.kind() == InputKind::LensIntent
                && scene_inputs::cause_of(&line.input) == InputCause::Command),
        "намерение объектива записано: {:?}",
        inputs.counts_by_kind()
    );

    // Снимок настроек сцены разворачивается без расхождений в те же действующие настройки.
    let unfolded =
        unfold_settings_snapshot(&text_of(&scene, &ConfigPart::AppSettings)).expect("снимок разворачивается");
    assert!(unfolded.drift.is_empty(), "{:?}", unfolded.drift);
    assert_eq!(unfolded.pinned, ["metering_period"]);
    assert_eq!(
        unfolded.settings, at_start.settings,
        "снимок = действующие настройки владельца на старте"
    );

    // Версии и профиль виньетирования лежат в сцене.
    let versions: serde_json::Value =
        serde_json::from_str(&text_of(&scene, &ConfigPart::Versions)).expect("versions — JSON");
    assert_eq!(versions["journal_schema"], frame_journal::JOURNAL_SCHEMA_VERSION);
    assert!(versions["profile_schemas"].get("lens-shading").is_some(), "{versions}");
    assert!(
        scene
            .config_parts()
            .iter()
            .any(|part| format!("{part:?}").contains("lens-shading")),
        "профиль виньетирования в сцене: {:?}",
        scene.config_parts()
    );

    // Заголовок журнала назвал ревизию сборки.
    let journal_path = SceneReader::open(&directory)
        .expect("читается")
        .journal_path()
        .expect("читается")
        .expect("журнал привязан");
    let header: serde_json::Value = serde_json::from_str(
        std::fs::read_to_string(&journal_path)
            .expect("журнал читается")
            .lines()
            .next()
            .expect("заголовок"),
    )
    .expect("заголовок — JSON");
    assert_eq!(header["app"]["revision"], "e2e-revision-0123");

    // Проверка приёмки на готовой сцене: настройки, версии, снимок и схема сошлись.
    let findings = check_scene_inputs(&scene, &no_expectations());
    assert_eq!(
        findings.settings_snapshot,
        SnapshotVerdict::MatchesJournalState,
        "{:?}",
        findings.problems
    );
    assert!(findings.versions_present);
    assert_eq!(findings.missing_ordinals, 0);
}

#[test]
fn the_acceptance_check_names_what_a_scene_without_the_expected_actions_lacks() {
    let (mut stand, parts) = inputs_stand("inputs-scene-expect", LaunchPins::default());
    let (directory, _) = record_scene_with_inputs(&mut stand, &parts);
    let scene = SceneInputs::open(&directory).expect("сцена читается");
    let expectations = SceneInputsExpectations {
        // Жест зума был посреди сцены, а вот белое руками — нет: проверка обязана назвать именно его.
        actions_during_scene: vec![ExpectedAction {
            label: "WhiteManual".to_owned(),
            kinds: &[InputKind::WhiteManual],
            at_file_start: StandingEvidence::RecordPresent,
        }],
        // До записи ничего не выставлялось, а ждём повтор точки замера в начале файла: проверка обязана назвать и это.
        actions_before_scene: vec![ExpectedAction {
            label: "MeteringTap".to_owned(),
            kinds: &[InputKind::MeteringPoint],
            at_file_start: StandingEvidence::MeteringPointPlaced,
        }],
        stabilizer: StabilizerDeliveryExpectation::OnEveryAcceptedFrame,
    };

    let findings = check_scene_inputs(&scene, &expectations);

    let problems = findings.problems.join("\n");
    assert!(problems.contains("WhiteManual"), "{problems}");
    assert!(problems.contains("MeteringTap"), "{problems}");
    assert!(
        problems.contains("стабилизатор") || problems.contains("отметок доставки"),
        "{problems}"
    );
    assert!(!Path::new(&directory).as_os_str().is_empty());
}
