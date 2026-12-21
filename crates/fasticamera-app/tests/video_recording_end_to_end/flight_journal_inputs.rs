//! Входы для порта в ОБЫЧНОЙ видеозаписи (не сцене) на сквозном стенде журнала (sim-05, FR108): настоящий
//! `ProductVideoRecorder`, настоящий журнал, `.mov` по Rust-муксеру. Слои журнала выключены (включён только сам журнал),
//! а входы человека всё равно лежат в файле — читает их НАСТОЯЩИЙ читатель входов.
//!
//! Что доказывается (наблюдаемый итог в файле журнала):
//! * настройка, изменённая ДО старта записи, лежит в начале файла состоянием в силе (`settings_state`, причина
//!   `journal_file_start`), а не изменением;
//! * изменение посреди записи — запись `settings_change` с изменившимся листом, после состояния по `n`;
//! * вид картинки повторён в начале файла и записан при смене;
//! * ни одной записи решений алгоритмов (слои выключены): входы не зависят от слоёв.

use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use fasticamera::input_journal::{LookInputFeed, SettingsInputFeed};
use frame_journal::input_reader::{JournalInput, JournalInputs, read_journal_inputs};
use frame_journal::record::{InputCause, InputKind};
use look_contract::LookRecipe;
use settings_contract::{EvStep, FlightRecorderSwitch, SettingChange};

use super::flight_journal::{RunStage, journal_paths, record_mov_with_pause_and_inputs};

fn store() -> SettingsStore {
    SettingsStore::open(
        std::env::temp_dir().as_path(),
        &StoreConfig {
            mode: StoreMode::InMemory,
            ..StoreConfig::default()
        },
        LegacyWhiteSource::UnavailableThisRun,
    )
    .expect("in-memory store")
    .store
}

#[test]
fn a_regular_video_recording_carries_the_settings_and_look_inputs_with_the_layers_off() {
    let store = store();
    let launch_pins = LaunchPins::default();
    let recipe = LookRecipe {
        base: look_contract::ToneBaseModel::Agx,
        settings: look_contract::LookSettings::NEUTRAL,
    };
    let mut feed: Option<SettingsInputFeed> = None;
    let mut look_feed: Option<LookInputFeed> = None;

    let run = record_mov_with_pause_and_inputs(FlightRecorderSwitch::On, None, |link, stage| match stage {
        RunStage::BeforeStart => {
            // Задолго до записи человек выбрал шаг EV; файл журнала ещё не открыт — лента только запоминает снимок.
            store.apply(SettingChange::EvStep(EvStep::Whole));
            let mut settings_feed = SettingsInputFeed::new(link.sink().clone());
            settings_feed.observe(&store.snapshot(), &launch_pins);
            feed = Some(settings_feed);
            look_feed = Some(LookInputFeed::new(link.sink().clone()));
        }
        RunStage::Recording => {
            let settings_feed = feed.as_mut().expect("лента заведена до старта");
            // Первый же кадр исполнителя после открытия файла: состояние в силе повторяется, вид тоже.
            settings_feed.observe(&store.snapshot(), &launch_pins);
            look_feed
                .as_mut()
                .expect("лента вида заведена")
                .repeat_if_owed(|| recipe.clone());
            // Изменение посреди записи.
            let changed = match store.apply(SettingChange::EvStep(EvStep::Half)) {
                app_config::ChangeOutcome::Applied(snapshot) => snapshot,
                other => panic!("изменение не принято: {other:?}"),
            };
            settings_feed.observe(&changed, &launch_pins);
        }
    });

    let paths = journal_paths(&run.journals);
    assert_eq!(paths.len(), 1, "один журнал на запись: {paths:?}");
    let JournalInputs::Available {
        lines,
        skipped_by_kind,
        ordinal_gaps,
        unreadable_lines,
        ..
    } = read_journal_inputs(&paths[0]).expect("журнал читается читателем входов")
    else {
        panic!("журнал без входов");
    };
    assert!(ordinal_gaps.is_empty(), "{ordinal_gaps:?}");
    assert_eq!(unreadable_lines, 0);

    let state = lines
        .iter()
        .find_map(|line| match &line.input {
            JournalInput::SettingsState(state) => Some((line.n, state)),
            _ => None,
        })
        .expect("состояние настроек в начале файла");
    assert_eq!(state.1.cause, InputCause::JournalFileStart);
    assert_eq!(
        state.1.settings["exposure"]["ev_step"], "whole",
        "в силе было то, что выбрано до старта"
    );

    let changes: Vec<_> = lines
        .iter()
        .filter_map(|line| match &line.input {
            JournalInput::SettingsChange(change) => Some((line.n, change)),
            _ => None,
        })
        .collect();
    assert_eq!(
        changes.len(),
        1,
        "до старта изменений в файле нет, посреди записи — одно: {changes:?}"
    );
    assert!(state.0 < changes[0].0, "состояние стоит раньше изменения");
    assert_eq!(changes[0].1.changes[0].value, serde_json::json!("half"));

    assert!(
        lines.iter().any(|line| line.input.kind() == InputKind::LookRecipe
            && scene_inputs::cause_of(&line.input) == InputCause::JournalFileStart),
        "вид картинки повторён в начале файла"
    );
    // Слои выключены: решений алгоритмов в журнале нет, читатель входов их не пропускал.
    assert!(
        skipped_by_kind
            .keys()
            .all(|kind| !kind.starts_with("ae_frame") && !kind.starts_with("white_frame")),
        "{skipped_by_kind:?}"
    );
}
