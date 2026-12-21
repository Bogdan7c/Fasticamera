//! Журнал записи у наблюдающего сценария — журнал ЭТОГО приложения (sim-06), а не исполняющей среды процесса.
//!
//! До общей сборки видео-сценарии брали журнал из глобала процесса; второе приложение в том же процессе (тест,
//! симулятор) получило бы чужой журнал. Теперь маршрутизатор отдаёт сценарию журнал, с которым его собрали.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use frame_journal::BeginOutcome;
use settings_contract::{DebugSettings, FlightRecorderSwitch};

use super::*;
use crate::flight_recorder::RecordingJournal;
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, sample_start, start_recorder, test_identity};
use crate::scenario::ScenarioOutcome;
use crate::scenario::observing::{ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep};

/// Сценарий, который при старте берёт журнал записи из контекста (как видео-сценарии) и сразу заканчивается.
struct JournalProbe {
    taken: Arc<Mutex<Option<RecordingJournal>>>,
}

impl ObservingScenario for JournalProbe {
    fn name(&self) -> &'static str {
        "journal-probe"
    }

    fn start(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        *self.taken.lock().expect("замок") = Some(context.recording_journal());
        ScenarioStep::Finished(ScenarioOutcome::Passed {
            report: serde_json::json!({}),
        })
    }

    fn on_event(&mut self, _event: ObservedEvent, _context: &mut ScenarioContext<'_>) -> ScenarioStep {
        ScenarioStep::Continue
    }

    fn on_tick(&mut self, _context: &mut ScenarioContext<'_>) -> ScenarioStep {
        ScenarioStep::Continue
    }
}

/// Запускает пробу на маршрутизаторе стенда и отдаёт журнал записи, который она получила.
fn journal_seen_by_scenario(harness: &mut Harness) -> RecordingJournal {
    let taken = Arc::new(Mutex::new(None));
    harness
        .starter
        .start(Box::new(JournalProbe {
            taken: Arc::clone(&taken),
        }))
        .expect("сценарий принят");
    harness.run_until_result();
    let journal = taken.lock().expect("замок").take();
    journal.expect("проба стартовала и взяла журнал")
}

/// Открывает запись в журнале и возвращает папку, где появился её файл.
fn begin_and_locate(journal: &RecordingJournal) -> PathBuf {
    let BeginOutcome::Started { path } = journal.begin(|_| sample_start("VID_probe.mp4")) else {
        panic!("запись журнала не открылась");
    };
    journal.end().expect("запись закрыта");
    path.parent()
        .map(Path::to_path_buf)
        .expect("у файла журнала есть папка")
}

#[test]
fn each_router_hands_scenarios_the_journal_it_was_assembled_with() {
    let directory_a = TempDirectory::new("router-scenario-journal-a");
    let directory_b = TempDirectory::new("router-scenario-journal-b");
    let recorder_a = start_recorder(directory_a.path(), Some("on"));
    let recorder_b = start_recorder(directory_b.path(), Some("on"));
    for recorder in [&recorder_a, &recorder_b] {
        // Как при сборке приложения: журнал получает группу «Debug» (закреп запуска `on` сильнее выбора человека).
        recorder
            .link()
            .post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
        assert!(recorder.link().wait_until_idle(IDLE_TIMEOUT));
    }
    let mut app_a = harness(ScenarioConfig::default());
    app_a.router = app_a.router.with_scenario_flight_recorder(recorder_a.link().clone());
    let mut app_b = harness(ScenarioConfig::default());
    app_b.router = app_b.router.with_scenario_flight_recorder(recorder_b.link().clone());

    let journal_a = journal_seen_by_scenario(&mut app_a);
    let journal_b = journal_seen_by_scenario(&mut app_b);

    // Журнал подключён (у выключенного личности нет) и пишет в папку своего приложения, а не соседнего.
    assert_eq!(journal_a.identity(), Some(test_identity()));
    assert_eq!(journal_b.identity(), Some(test_identity()));
    assert_eq!(begin_and_locate(&journal_a), directory_a.path());
    assert_eq!(begin_and_locate(&journal_b), directory_b.path());
}

#[test]
fn router_without_a_journal_gives_scenarios_a_switched_off_journal() {
    let mut harness = harness(ScenarioConfig::default());

    let journal = journal_seen_by_scenario(&mut harness);

    // Журнала нет: рекордер сценария работает как без журнала (личности нет, запись не открывается).
    assert_eq!(journal.identity(), None);
    assert!(!matches!(
        journal.begin(|_| sample_start("VID_probe.mp4")),
        BeginOutcome::Started { .. }
    ));
}
