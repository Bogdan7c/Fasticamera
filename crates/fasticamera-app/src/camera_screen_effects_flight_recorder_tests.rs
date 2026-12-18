//! Эффект «очистить журналы Flight Recorder» (FR19): исполнитель просит управляющий поток журнала, закрытые журналы
//! удаляются, открытый нет, а поток экрана диск не ждёт.

use frame_journal::BeginOutcome;
use settings_contract::{DebugSettings, FlightRecorderSwitch};

use super::*;
use crate::app_settings::SettingsWiring;
use crate::flight_recorder::ControlOutcome;
use crate::flight_recorder::test_support::{
    IDLE_TIMEOUT, TempDirectory, is_closed, journal_files, sample_start, start_recorder,
};
use crate::still_plan_settings::StillPlanSettingsSource;

fn executor_over(
    journal: &crate::flight_recorder::FlightRecorderLink,
    settings_dir: &std::path::Path,
) -> EffectExecutor {
    let store = app_config::SettingsStore::open(
        settings_dir,
        &app_config::StoreConfig::default(),
        app_config::LegacyWhiteSource::UnavailableThisRun,
    )
    .expect("настройки открылись")
    .store;
    let wiring = SettingsWiring {
        store,
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: journal.clone(),
        scene_stream: None,
    };
    let runtime = wiring.runtime_for_screen(
        Box::new(crate::app_settings::engine_port::AbsentEnginePort),
        crate::gpu_test_support::RecordingRenderControl::new(),
    );
    build_executor(Behavior::default()).0.with_settings(runtime)
}

#[test]
fn the_clear_effect_removes_closed_journals_and_leaves_the_open_one_alone() {
    let journal_dir = TempDirectory::new("effect-clear");
    let settings_dir = TempDirectory::new("effect-clear-settings");
    let recorder = start_recorder(journal_dir.path(), Some("on"));
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let finished = link.recording_journal();
    assert!(matches!(
        finished.begin(|_| sample_start("VID_1.mp4")),
        BeginOutcome::Started { .. }
    ));
    finished.end().expect("закрыт");
    let running = link.recording_journal();
    let BeginOutcome::Started { path: open_path } = running.begin(|_| sample_start("VID_2.mp4")) else {
        panic!("вторая запись открылась");
    };
    let mut executor = executor_over(&link, settings_dir.path());

    let feedback = executor.execute(vec![Effect::ClearFlightRecorderJournals]);

    assert!(
        feedback.is_empty(),
        "экрану отвечать нечего: исход — в логе и в исходах журнала"
    );
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert_eq!(journal_files(journal_dir.path()), ["VID_2.journal.jsonl"]);
    assert!(!is_closed(&open_path), "открытый журнал не тронут");
    assert!(
        link.drain_outcomes()
            .iter()
            .any(|outcome| matches!(outcome, ControlOutcome::Cleared(frame_journal::ClearOutcome::Cleared(summary)) if summary.removed_files == 1 && summary.kept_open_journal)),
        "исход очистки записан: удалён один файл, открытый сохранён"
    );
    running.end().expect("закрыт");
}

#[test]
fn the_clear_effect_without_settings_is_a_logged_no_op_not_a_panic() {
    let (mut executor, _rig) = build_executor(Behavior::default());
    assert!(executor.execute(vec![Effect::ClearFlightRecorderJournals]).is_empty());
}
