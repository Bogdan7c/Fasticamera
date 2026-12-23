//! Вид прогона и журнал: порт действий подаёт рецепт из своего потока, применяет и записывает его исполнитель экрана.
#![allow(clippy::expect_used, clippy::panic, reason = "тест")]

use std::sync::{Arc, Mutex};

use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use camera_contract::zoom::LensIntentChannel;
use camera_screen::ScreenAction;
use frame_journal::RecordOrigin;
use look_contract::{LookKnob, LookRecipe, ToneBaseModel};
use serde_json::{Value, json};
use settings_contract::{DebugSettings, FlightRecorderSwitch};
use shell_contract::time_source::SystemTimeSource;

use super::action::{ActionOutcome, HumanAction};
use super::port::{HumanActionPort, ReplayParts, ReplayTiming};
use super::screen_remote::{ScreenHandle, ScreenRemote};
use crate::camera_screen_input::{ScreenInput, screen_input_channel};
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, sample_start, start_recorder};
use crate::gpu_test_support::RecordingRenderControl;
use crate::look_effects::LookEffects;
use crate::look_test_support::{StubPersistence, handle_with};

fn settings_in_memory() -> SettingsStore {
    SettingsStore::open(
        std::env::temp_dir().as_path(),
        &StoreConfig {
            mode: StoreMode::InMemory,
            ..StoreConfig::default()
        },
        LegacyWhiteSource::UnavailableThisRun,
    )
    .expect("настройки в памяти")
    .store
}

#[test]
fn a_file_start_repeat_between_the_port_and_the_screen_does_not_steal_the_agents_look() {
    let directory = TempDirectory::new("replay-look-gap");
    let recorder = start_recorder(directory.path(), None);
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::On));
    assert!(link.wait_until_idle(IDLE_TIMEOUT), "журнал принял включение");

    let persistence = StubPersistence::accepting();
    let handle = handle_with(persistence.clone());
    let owner_recipe = handle.active_recipe();
    let mut effects = LookEffects::new(Some(handle.clone()));
    effects.attach_input_journal(link.sink().clone());

    let (sender, mut receiver) = screen_input_channel(4);
    let screen = ScreenRemote::default();
    screen.publish(ScreenHandle {
        injector: sender.injector(),
        board: Arc::default(),
        video: None,
    });
    let port = HumanActionPort::new(Arc::new(ReplayParts {
        camera: Err("камеры в тесте нет".to_owned()),
        lens_intents: LensIntentChannel::new(),
        settings: settings_in_memory(),
        look: handle.clone(),
        screen,
        recorder: link.clone(),
        time: SystemTimeSource::shared(),
        timing: ReplayTiming::default(),
        agent_settings: Mutex::default(),
        chosen_mode: Mutex::default(),
    }));

    let journal = link.recording_journal();
    let outcome = journal.begin(|_| sample_start("look-gap"));
    let frame_journal::BeginOutcome::Started { path } = outcome else {
        panic!("файл журнала не открылся: {outcome:?}");
    };
    let mut recipe = LookRecipe {
        base: ToneBaseModel::Aces,
        ..owner_recipe.clone()
    };
    recipe.settings.contrast = LookKnob::new(0.5).expect("ручка");
    let applied = port.apply(
        RecordOrigin::Agent,
        &HumanAction::LookRecipe {
            recipe: Box::new(recipe.clone()),
        },
    );
    assert_eq!(applied, ActionOutcome::Applied);

    // Прежний зазор: порт уже ответил, экран намерение ещё не взял, а покадровый шаг замечает новый файл.
    let render = RecordingRenderControl::default();
    effects.retry_if_render_unsure(&render);
    let Some(ScreenInput::Action(action)) = receiver.try_next() else {
        panic!("порт обязан подать намерение экрану");
    };
    let ScreenAction::Look(intent) = *action else {
        panic!("ждали намерение по виду: {action:?}");
    };
    effects.run_intent(intent, &render);
    journal.end().expect("журнал закрыт");

    let looks: Vec<Value> = std::fs::read_to_string(&path)
        .expect("журнал читается")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("строка — JSON"))
        .filter(|line| line["k"] == "look_recipe")
        .collect();
    let [at_start, by_agent] = looks.as_slice() else {
        panic!("ждали исходный вид и действие агента: {looks:?}");
    };
    assert_eq!(at_start["cause"], "journal_file_start");
    // Сравнение по отпечатку: ручки в строке — f32, и сравнение их как f64 различало бы одно и то же.
    assert_eq!(
        at_start["fingerprint"],
        json!(owner_recipe.fingerprint()),
        "в начале файла — вид до действия"
    );
    assert_ne!(by_agent["cause"], "journal_file_start");
    assert_eq!(by_agent["origin"], "agent");
    assert_eq!(by_agent["fingerprint"], json!(recipe.fingerprint()));
    assert_eq!(handle.active_recipe(), recipe, "вид применён");
    assert!(
        persistence.requested().is_empty(),
        "вид прогона записи файла пресетов не просит"
    );
}
