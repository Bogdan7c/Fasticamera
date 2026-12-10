//! Тесты исполнителя SAF-эффектов: открытие пикера (двойное касание, чужой пикер, условия приёма), отпускание
//! постоянных прав со списком повтора и приёмник ответов в канал экрана.

use std::sync::{Arc, Mutex};

use shell_contract::commands::CommandOutcome;
use shell_contract::saf_storage::{
    PersistedSafTree, SafDirectoryProbe, SafPickOutcome, SafPickRequest, SafStorageService,
};

use super::*;
use crate::camera_screen_input::{ScreenInput, screen_input_channel};

/// Платформа, принимающая каждый пикер, с настраиваемым итогом отпускания права; запоминает всё, о чём её просили.
struct RecordingShell {
    acceptances: Mutex<Vec<SafPickAcceptance>>,
    release_outcome: Mutex<CommandOutcome>,
    released: Mutex<Vec<String>>,
}

impl Default for RecordingShell {
    fn default() -> Self {
        Self {
            acceptances: Mutex::default(),
            release_outcome: Mutex::new(CommandOutcome::Queued),
            released: Mutex::default(),
        }
    }
}

impl RecordingShell {
    fn answer_releases_with(&self, outcome: CommandOutcome) {
        *self.release_outcome.lock().unwrap() = outcome;
    }

    fn released(&self) -> Vec<String> {
        self.released.lock().unwrap().clone()
    }
}

impl SafStorageService for RecordingShell {
    fn request_directory_tree(&self, request: &SafPickRequest) -> CommandOutcome {
        self.request_directory_tree_accepting(request, &SafPickAcceptance::any_directory())
    }

    fn request_directory_tree_accepting(
        &self,
        _request: &SafPickRequest,
        acceptance: &SafPickAcceptance,
    ) -> CommandOutcome {
        self.acceptances.lock().unwrap().push(acceptance.clone());
        CommandOutcome::Queued
    }

    fn inspect_directory_tree(&self, _tree_uri: &str, _expectation: SafVolumeExpectation) -> SafDirectoryProbe {
        SafDirectoryProbe::PermissionMissing
    }

    fn list_persisted_trees(&self) -> Vec<PersistedSafTree> {
        Vec::new()
    }

    fn release_persisted_grant(&self, tree_uri: &str) -> CommandOutcome {
        let outcome = *self.release_outcome.lock().unwrap();
        if outcome == CommandOutcome::Queued {
            self.released.lock().unwrap().push(tree_uri.to_owned());
        }
        outcome
    }
}

fn effects_over(shell: &Arc<RecordingShell>) -> SafEffects {
    SafEffects::new(Some(SafPickerBroker::new(
        Arc::clone(shell) as Arc<dyn SafStorageService>
    )))
}

/// Место записи «DCIM»: ни один каталог не занят.
fn nothing_in_use() -> Option<StorageDestination> {
    Some(StorageDestination::DefaultMediaStore)
}

#[test]
fn double_tap_repeats_open_request_id_without_second_picker() {
    let shell = Arc::new(RecordingShell::default());
    let mut effects = effects_over(&shell);

    let first = effects.request(SafPickerTarget::UsbOtg, None);
    let ScreenAction::SafDirectoryRequestIssued { id, target } = first else {
        panic!("первое касание должно открыть пикер: {first:?}");
    };
    // Второе касание (даже по другой строке) возвращает номер и цель уже открытого пикера.
    let second = effects.request(SafPickerTarget::CustomFolder, None);
    assert!(matches!(
        second,
        ScreenAction::SafDirectoryRequestIssued { id: again, target: again_target } if again == id && again_target == target
    ));
    assert_eq!(shell.acceptances.lock().unwrap().len(), 1);
    let counters = effects.counters();
    assert_eq!((counters.shown, counters.already_in_flight), (1, 1));
}

#[test]
fn picker_opened_by_someone_else_is_reported_as_not_sent() {
    let shell: Arc<dyn SafStorageService> = Arc::new(RecordingShell::default());
    let broker = SafPickerBroker::new(shell);
    let foreign = broker.new_request(None);
    broker.request(foreign, &SafPickAcceptance::any_directory());
    let mut effects = SafEffects::new(Some(broker));

    assert!(matches!(
        effects.request(SafPickerTarget::CustomFolder, None),
        ScreenAction::SafDirectoryRequestNotSent
    ));
    assert_eq!(effects.counters().already_in_flight_unknown, 1);
}

#[test]
fn each_target_asks_the_platform_for_its_volume_kind_and_nothing_else() {
    let shell = Arc::new(RecordingShell::default());
    let mut effects = effects_over(&shell);
    effects.request(SafPickerTarget::UsbOtg, Some("content://tree/current".to_owned()));
    assert_eq!(
        shell.acceptances.lock().unwrap()[0],
        SafPickAcceptance {
            volume: SafVolumeExpectation::RemovableUsb
        }
    );
    assert_eq!(
        acceptance_for(SafPickerTarget::CustomFolder),
        SafPickAcceptance {
            volume: SafVolumeExpectation::AnyDirectory
        }
    );
    // Открытие пикера права не отпускает.
    assert!(shell.released().is_empty());
}

#[test]
fn without_broker_request_is_not_sent() {
    let mut effects = SafEffects::new(None);
    assert!(matches!(
        effects.request(SafPickerTarget::UsbOtg, None),
        ScreenAction::SafDirectoryRequestNotSent
    ));
    assert_eq!(effects.counters().without_broker, 1);
}

// ---- Отпускание прав ------------------------------------------------------------------------------------------

#[test]
fn a_queued_release_reaches_the_platform_once_and_is_counted() {
    let shell = Arc::new(RecordingShell::default());
    let mut effects = effects_over(&shell);

    effects.release("content://tree/old".to_owned());
    // Повтор ничего не повторяет: принятая просьба из списка исчезла.
    effects.retry_pending_releases(nothing_in_use);

    assert_eq!(shell.released(), vec!["content://tree/old".to_owned()]);
    let counters = effects.counters();
    assert_eq!(
        (
            counters.release_queued,
            counters.release_not_attached,
            counters.release_backpressure
        ),
        (1, 0, 0)
    );
}

#[test]
fn releases_the_platform_could_not_take_are_kept_and_retried_until_accepted() {
    for (refusal, expected_counters) in [
        (CommandOutcome::NotAttached, (1, 0)),
        (CommandOutcome::Backpressure, (0, 1)),
    ] {
        let shell = Arc::new(RecordingShell::default());
        let mut effects = effects_over(&shell);
        shell.answer_releases_with(refusal);

        effects.release("content://tree/old".to_owned());
        // Повтор при всё ещё занятой платформе просьбу не теряет.
        effects.retry_pending_releases(nothing_in_use);
        assert!(shell.released().is_empty(), "{refusal:?}");
        let counters = effects.counters();
        assert_eq!(
            (counters.release_not_attached, counters.release_backpressure),
            expected_counters,
            "{refusal:?}"
        );
        assert_eq!(counters.release_queued, 0, "{refusal:?}");

        shell.answer_releases_with(CommandOutcome::Queued);
        effects.retry_pending_releases(nothing_in_use);
        assert_eq!(shell.released(), vec!["content://tree/old".to_owned()], "{refusal:?}");
        assert_eq!(effects.counters().release_queued, 1, "{refusal:?}");

        // Исполнена — больше не повторяется.
        effects.retry_pending_releases(nothing_in_use);
        assert_eq!(shell.released().len(), 1, "{refusal:?}");
    }
}

#[test]
fn a_pending_release_is_cancelled_when_the_tree_became_the_destination_again() {
    let shell = Arc::new(RecordingShell::default());
    let mut effects = effects_over(&shell);
    shell.answer_releases_with(CommandOutcome::Backpressure);
    effects.release("content://tree/back".to_owned());
    shell.answer_releases_with(CommandOutcome::Queued);

    let uri = video_contract::UriRef::try_from("content://tree/back".to_owned()).expect("адрес");
    effects.retry_pending_releases(|| Some(StorageDestination::CustomSafFolder(uri)));

    assert!(
        shell.released().is_empty(),
        "рабочее право заново выбранного каталога не отпускается"
    );
    assert_eq!(effects.counters().release_cancelled_in_use, 1);
    // И позже просьба не воскресает.
    effects.retry_pending_releases(nothing_in_use);
    assert!(shell.released().is_empty());
}

#[test]
fn the_retry_list_has_no_duplicates_and_drops_the_oldest_when_full() {
    let shell = Arc::new(RecordingShell::default());
    let mut effects = effects_over(&shell);
    shell.answer_releases_with(CommandOutcome::Backpressure);

    effects.release("content://tree/dup".to_owned());
    effects.release("content://tree/dup".to_owned());
    for index in 0..MAX_PENDING_RELEASES {
        effects.release(format!("content://tree/{index}"));
    }
    // «dup» вытеснен самым первым (он был старейшим), счётчик это показывает.
    assert_eq!(effects.counters().release_dropped, 1);

    shell.answer_releases_with(CommandOutcome::Queued);
    effects.retry_pending_releases(nothing_in_use);
    let expected: Vec<String> = (0..MAX_PENDING_RELEASES)
        .map(|i| format!("content://tree/{i}"))
        .collect();
    assert_eq!(shell.released(), expected, "дубль не удвоил просьбу, порядок сохранён");
}

#[test]
fn a_release_without_broker_is_counted_and_not_retried() {
    let mut effects = SafEffects::new(None);
    effects.release("content://tree/old".to_owned());
    effects.retry_pending_releases(nothing_in_use);
    assert_eq!(effects.counters().release_without_broker, 1);
    assert_eq!(effects.counters().release_queued, 0);
}

// ---- Приёмник ответов -----------------------------------------------------------------------------------------

fn pick_result(id: u64) -> SafPickResult {
    SafPickResult {
        id: SafPickRequestId(id),
        outcome: SafPickOutcome::Cancelled,
    }
}

#[test]
fn the_sink_accepts_into_the_screen_channel_and_refuses_when_the_queue_is_full_or_the_screen_is_gone() {
    let (sender, mut receiver) = screen_input_channel(1);
    let sink = SafResultToScreen::new(sender.injector());

    assert_eq!(sink.deliver(pick_result(7)), SafSinkDelivery::Accepted);
    assert_eq!(
        receiver.try_next(),
        Some(ScreenInput::action(ScreenAction::SafDirectoryPicked(pick_result(7))))
    );

    // Очередь ёмкости 1: второй ответ без чтения не влезает — приёмник честно отказывает, а не теряет молча.
    assert_eq!(sink.deliver(pick_result(8)), SafSinkDelivery::Accepted);
    assert_eq!(sink.deliver(pick_result(9)), SafSinkDelivery::Undelivered);
    assert_eq!(sender.stats().overflowed_actions, 1);

    drop(receiver);
    assert_eq!(sink.deliver(pick_result(10)), SafSinkDelivery::Undelivered);
}

/// Конец пути без экрана: ответ парковался за переполненной очередью, очередь освободилась, брокер отдал его экрану.
#[test]
fn a_result_refused_by_a_full_screen_queue_reaches_the_screen_after_the_queue_drains() {
    let shell = Arc::new(RecordingShell::default());
    let broker = SafPickerBroker::new(Arc::clone(&shell) as Arc<dyn SafStorageService>);
    let (sender, mut receiver) = screen_input_channel(1);
    broker.set_sink(Arc::new(SafResultToScreen::new(sender.injector())));
    assert_eq!(
        sender.send_action(ScreenAction::SafDirectoryRequestNotSent),
        InputDelivery::Queued
    );

    let request = broker.new_request(None);
    broker.request(request.clone(), &SafPickAcceptance::any_directory());
    let delivery = broker.deliver_platform_result(pick_result(request.id.0));
    assert_eq!(delivery, crate::saf_picker_broker::SafResultDelivery::Parked);
    assert_eq!(broker.redeliver_parked(), 0, "очередь экрана всё ещё полна");

    // Экран прочитал очередь — следующая попытка доставляет ответ.
    assert_eq!(
        receiver.try_next(),
        Some(ScreenInput::action(ScreenAction::SafDirectoryRequestNotSent))
    );
    assert_eq!(broker.redeliver_parked(), 1);
    assert_eq!(
        receiver.try_next(),
        Some(ScreenInput::action(ScreenAction::SafDirectoryPicked(pick_result(
            request.id.0
        ))))
    );
}
