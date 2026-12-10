//! Тесты брокера SAF-пикера: один открытый пикер, явные итоги чужих ответов, отмена, поздний ответ, парковка ответов
//! без приёмника и закрытие запроса брошенным пикером (`Unavailable`).

use shell_contract::saf_storage::{PersistedSafTree, SafDirectoryProbe, SafVolumeExpectation};

use super::*;

/// Фейк платформы: пишет каждый запрос пикера вместе с условиями приёма.
struct FakeSafShell {
    outcome: Mutex<CommandOutcome>,
    requests: Mutex<Vec<(SafPickRequest, SafPickAcceptance)>>,
    released: Mutex<Vec<String>>,
}

impl FakeSafShell {
    fn answering(outcome: CommandOutcome) -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(outcome),
            requests: Mutex::new(Vec::new()),
            released: Mutex::new(Vec::new()),
        })
    }

    fn platform_calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl SafStorageService for FakeSafShell {
    fn request_directory_tree(&self, request: &SafPickRequest) -> CommandOutcome {
        self.request_directory_tree_accepting(request, &SafPickAcceptance::any_directory())
    }

    fn request_directory_tree_accepting(
        &self,
        request: &SafPickRequest,
        acceptance: &SafPickAcceptance,
    ) -> CommandOutcome {
        self.requests
            .lock()
            .unwrap()
            .push((request.clone(), acceptance.clone()));
        *self.outcome.lock().unwrap()
    }

    fn inspect_directory_tree(&self, _tree_uri: &str, _expectation: SafVolumeExpectation) -> SafDirectoryProbe {
        SafDirectoryProbe::PermissionMissing
    }

    fn list_persisted_trees(&self) -> Vec<PersistedSafTree> {
        Vec::new()
    }

    fn release_persisted_grant(&self, tree_uri: &str) -> CommandOutcome {
        let outcome = *self.outcome.lock().unwrap();
        if outcome == CommandOutcome::Queued {
            self.released.lock().unwrap().push(tree_uri.to_owned());
        }
        outcome
    }
}

/// Приёмник с переключаемым ответом: пока `accepting` ложно — отказывает (очередь экрана полна / экрана нет).
#[derive(Clone, Default)]
struct SwitchableSink {
    accepting: Arc<std::sync::atomic::AtomicBool>,
    received: Arc<Mutex<Vec<SafPickResult>>>,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
}

impl SwitchableSink {
    fn accept_from_now(&self) {
        self.accepting.store(true, Ordering::SeqCst);
    }

    fn received(&self) -> Vec<SafPickResult> {
        self.received.lock().unwrap().clone()
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }
}

impl SafResultSink for SwitchableSink {
    fn deliver(&self, result: SafPickResult) -> SafSinkDelivery {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.accepting.load(Ordering::SeqCst) {
            self.received.lock().unwrap().push(result);
            SafSinkDelivery::Accepted
        } else {
            SafSinkDelivery::Undelivered
        }
    }
}

/// Брокер с подключённым приёмником, который копит всё, что ему отдали.
fn broker_with_sink(shell: Arc<FakeSafShell>) -> (SafPickerBroker, Arc<Mutex<Vec<SafPickResult>>>) {
    let broker = SafPickerBroker::new(shell);
    let received = Arc::new(Mutex::new(Vec::new()));
    let sink_log = Arc::clone(&received);
    broker.set_sink(Arc::new(move |result| sink_log.lock().unwrap().push(result)));
    (broker, received)
}

fn usb_acceptance() -> SafPickAcceptance {
    SafPickAcceptance {
        volume: SafVolumeExpectation::RemovableUsb,
    }
}

fn unavailable(id: SafPickRequestId) -> SafPickResult {
    SafPickResult {
        id,
        outcome: SafPickOutcome::Unavailable,
    }
}

fn selected(id: SafPickRequestId, tree_uri: &str) -> SafPickResult {
    SafPickResult {
        id,
        outcome: SafPickOutcome::Selected {
            tree_uri: tree_uri.to_owned(),
            label: "USB".to_owned(),
            is_removable_usb: true,
        },
    }
}

#[test]
fn second_request_while_picker_open_is_already_in_flight_without_platform_call() {
    let shell = FakeSafShell::answering(CommandOutcome::Queued);
    let (broker, received) = broker_with_sink(Arc::clone(&shell));

    let first = broker.new_request(None);
    assert_eq!(
        broker.request(first.clone(), &SafPickAcceptance::any_directory()),
        SafRequestOutcome::Shown
    );
    let second = broker.new_request(None);
    assert_eq!(
        broker.request(second, &SafPickAcceptance::any_directory()),
        SafRequestOutcome::AlreadyInFlight { open: first.id }
    );

    // Платформа вызвана один раз: второй системный экран не открывался.
    assert_eq!(shell.platform_calls(), 1);
    assert_eq!(broker.stats().already_in_flight, 1);
    // Первый запрос не вытеснен: приёмник ничего не получил, запрос по-прежнему открыт.
    assert!(received.lock().unwrap().is_empty());
    assert_eq!(broker.in_flight_request(), Some(first.id));

    // Ответ первого пикера доходит, после него можно открыть новый.
    assert_eq!(
        broker.deliver_platform_result(selected(first.id, "content://usb/1")),
        SafResultDelivery::Forwarded
    );
    assert_eq!(broker.in_flight_request(), None);
    let third = broker.new_request(None);
    assert_eq!(
        broker.request(third, &SafPickAcceptance::any_directory()),
        SafRequestOutcome::Shown
    );
    assert_eq!(shell.platform_calls(), 2);
}

#[test]
fn acceptance_conditions_reach_the_platform_unchanged() {
    let shell = FakeSafShell::answering(CommandOutcome::Queued);
    let (broker, _) = broker_with_sink(Arc::clone(&shell));
    let request = broker.new_request(Some("content://tree/current".to_owned()));
    broker.request(request.clone(), &usb_acceptance());

    let calls = shell.requests.lock().unwrap();
    assert_eq!(calls[0].0, request);
    assert_eq!(calls[0].1, usb_acceptance());
}

#[test]
fn stale_result_is_counted_and_keeps_open_request_waiting() {
    let shell = FakeSafShell::answering(CommandOutcome::Queued);
    let (broker, received) = broker_with_sink(shell);
    let open = broker.new_request(None);
    broker.request(open.clone(), &SafPickAcceptance::any_directory());

    let delivery = broker.deliver_platform_result(selected(SafPickRequestId(999), "content://usb/other"));

    assert_eq!(delivery, SafResultDelivery::Stale);
    assert_eq!(broker.stats().stale_results, 1);
    assert!(received.lock().unwrap().is_empty());
    // Чужой ответ не закрыл открытый запрос: его ответ ещё придёт и будет доставлен.
    assert_eq!(broker.in_flight_request(), Some(open.id));
    assert_eq!(
        broker.deliver_platform_result(selected(open.id, "content://usb/1")),
        SafResultDelivery::Forwarded
    );
}

#[test]
fn result_without_any_open_request_is_stale() {
    let (broker, received) = broker_with_sink(FakeSafShell::answering(CommandOutcome::Queued));
    assert_eq!(
        broker.deliver_platform_result(selected(SafPickRequestId(5), "content://usb/1")),
        SafResultDelivery::Stale
    );
    assert_eq!(broker.stats().stale_results, 1);
    assert!(received.lock().unwrap().is_empty());
}

#[test]
fn orphan_result_from_recreated_platform_is_counted_separately() {
    let (broker, received) = broker_with_sink(FakeSafShell::answering(CommandOutcome::Queued));
    let open = broker.new_request(None);
    broker.request(open.clone(), &SafPickAcceptance::any_directory());

    let delivery = broker.deliver_platform_result(SafPickResult {
        id: SafPickRequestId(0),
        outcome: SafPickOutcome::Unavailable,
    });

    assert_eq!(delivery, SafResultDelivery::Orphan);
    let stats = broker.stats();
    assert_eq!((stats.orphan_results, stats.stale_results), (1, 0));
    assert!(received.lock().unwrap().is_empty());
    assert_eq!(broker.in_flight_request(), Some(open.id));
}

#[test]
fn cancel_closes_request_and_forwards_only_cancelled() {
    let shell = FakeSafShell::answering(CommandOutcome::Queued);
    let (broker, received) = broker_with_sink(Arc::clone(&shell));
    let request = broker.new_request(Some("content://tree/current".to_owned()));
    broker.request(request.clone(), &usb_acceptance());

    let delivery = broker.deliver_platform_result(SafPickResult {
        id: request.id,
        outcome: SafPickOutcome::Cancelled,
    });

    assert_eq!(delivery, SafResultDelivery::Forwarded);
    let results = received.lock().unwrap();
    // Приёмник получил ровно «отмену» — никакого `Selected`, место записи менять нечем.
    assert_eq!(
        *results,
        vec![SafPickResult {
            id: request.id,
            outcome: SafPickOutcome::Cancelled
        }]
    );
    // Отмена права не отпускает: платформе не ушло ни одной просьбы отпустить.
    assert!(shell.released.lock().unwrap().is_empty());
    assert_eq!(broker.in_flight_request(), None);
}

/// Решение: выбор, сделанный пользователем, применяется, даже если страница настроек к ответу уже закрыта
/// (он этот каталог выбрал). Брокер о странице ничего не знает и обязан доставить ответ, пока запрос открыт.
#[test]
fn late_result_is_still_forwarded_to_the_sink() {
    let (broker, received) = broker_with_sink(FakeSafShell::answering(CommandOutcome::Queued));
    let request = broker.new_request(None);
    broker.request(request.clone(), &SafPickAcceptance::any_directory());
    // Пока пикер открыт, приходят другие ответы (здесь — чужой), а страница настроек на экране может закрыться:
    // ни то ни другое не отменяет открытый запрос.
    assert_eq!(
        broker.deliver_platform_result(selected(SafPickRequestId(77), "content://x")),
        SafResultDelivery::Stale
    );

    assert_eq!(
        broker.deliver_platform_result(selected(request.id, "content://usb/late")),
        SafResultDelivery::Forwarded
    );
    assert_eq!(
        *received.lock().unwrap(),
        vec![selected(request.id, "content://usb/late")]
    );
}

#[test]
fn platform_refusal_closes_request_with_unavailable() {
    let (broker, received) = broker_with_sink(FakeSafShell::answering(CommandOutcome::Queued));
    let request = broker.new_request(None);
    broker.request(request.clone(), &SafPickAcceptance::any_directory());

    broker.platform_refused();

    let results = received.lock().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].id, request.id);
    assert_eq!(results[0].outcome, SafPickOutcome::Unavailable);
    assert_eq!(broker.in_flight_request(), None);
}

#[test]
fn refused_command_does_not_open_a_request() {
    for (platform, expected) in [
        (CommandOutcome::NotAttached, SafRequestOutcome::NotAttached),
        (CommandOutcome::Backpressure, SafRequestOutcome::Backpressure),
    ] {
        let (broker, received) = broker_with_sink(FakeSafShell::answering(platform));
        let request = broker.new_request(None);
        assert_eq!(broker.request(request, &SafPickAcceptance::any_directory()), expected);
        // Запрос не открыт: следующий не получит ложный `AlreadyInFlight`, приёмник ничего не получил.
        assert_eq!(broker.in_flight_request(), None);
        assert!(received.lock().unwrap().is_empty());
    }
}

// ---- Брошенный пикер: Kotlin закрывает запрос ответом `Unavailable` обычным путём ------------------------------

/// Activity пересоздана под пикером, ответа нет: Kotlin сам сообщает `Unavailable` на НАСТОЯЩИЙ номер открытого
/// запроса. Запрос закрывается, ответ доходит до приёмника, следующий пикер открывается.
#[test]
fn abandoned_pick_reported_unavailable_closes_the_open_request_and_a_new_one_is_accepted() {
    let shell = FakeSafShell::answering(CommandOutcome::Queued);
    let (broker, received) = broker_with_sink(Arc::clone(&shell));
    let abandoned = broker.new_request(None);
    broker.request(abandoned.clone(), &SafPickAcceptance::any_directory());
    assert_eq!(broker.in_flight_request(), Some(abandoned.id));

    let delivery = broker.deliver_platform_result(unavailable(abandoned.id));

    assert_eq!(delivery, SafResultDelivery::Forwarded);
    assert_eq!(*received.lock().unwrap(), vec![unavailable(abandoned.id)]);
    assert_eq!(
        broker.in_flight_request(),
        None,
        "запрос закрыт, `AlreadyInFlight` не навсегда"
    );
    let next = broker.new_request(None);
    assert_eq!(
        broker.request(next.clone(), &SafPickAcceptance::any_directory()),
        SafRequestOutcome::Shown
    );
    assert_eq!(broker.in_flight_request(), Some(next.id));
    assert_eq!(shell.platform_calls(), 2);
}

/// Подзапрос «Kotlin отвечает `Unavailable` на НОВЫЙ номер, пока у него висит прежний `pendingPick`»: брокер уже
/// записал новый запрос открытым (под замком, сразу после постановки команды), поэтому такой ответ СОВПАДАЕТ с
/// открытым запросом и закрывает его — это не `Stale`, и запрос не залипает.
#[test]
fn unavailable_answer_for_a_just_queued_request_matches_it_and_closes_it() {
    let (broker, received) = broker_with_sink(FakeSafShell::answering(CommandOutcome::Queued));
    let fresh = broker.new_request(None);
    assert_eq!(
        broker.request(fresh.clone(), &SafPickAcceptance::any_directory()),
        SafRequestOutcome::Shown
    );

    let delivery = broker.deliver_platform_result(unavailable(fresh.id));

    assert_eq!(delivery, SafResultDelivery::Forwarded);
    assert_eq!(broker.stats().stale_results, 0, "не устаревший ответ");
    assert_eq!(*received.lock().unwrap(), vec![unavailable(fresh.id)]);
    assert_eq!(broker.in_flight_request(), None);
}

// ---- Парковка ответов -----------------------------------------------------------------------------------------

/// Открывает запрос и отвечает на него `Cancelled`: короткий способ получить закрытый запрос с ответом.
fn answer_new_request(broker: &SafPickerBroker) -> (SafPickRequestId, SafResultDelivery) {
    let request = broker.new_request(None);
    broker.request(request.clone(), &SafPickAcceptance::any_directory());
    let delivery = broker.deliver_platform_result(selected(request.id, "content://usb/parked"));
    (request.id, delivery)
}

#[test]
fn result_without_sink_is_parked_and_a_new_sink_receives_it_exactly_once() {
    let broker = SafPickerBroker::new(FakeSafShell::answering(CommandOutcome::Queued));
    let (id, delivery) = answer_new_request(&broker);

    assert_eq!(delivery, SafResultDelivery::Parked);
    let stats = broker.stats();
    assert_eq!((stats.results_without_sink, stats.undelivered_results), (1, 0));
    assert_eq!(
        broker.in_flight_request(),
        None,
        "запрос закрыт ответом, даже припаркованным"
    );

    let sink = SwitchableSink::default();
    sink.accept_from_now();
    broker.set_sink(Arc::new(sink.clone()));

    assert_eq!(sink.received(), vec![selected(id, "content://usb/parked")]);
    assert_eq!(broker.stats().redelivered_results, 1);
    // Повторная попытка ничего не доставляет второй раз.
    assert_eq!(broker.redeliver_parked(), 0);
    assert_eq!(sink.received().len(), 1);
}

#[test]
fn refusing_sink_parks_the_result_and_redeliver_parked_delivers_it_later_in_order() {
    let broker = SafPickerBroker::new(FakeSafShell::answering(CommandOutcome::Queued));
    let sink = SwitchableSink::default();
    broker.set_sink(Arc::new(sink.clone()));

    let (first, first_delivery) = answer_new_request(&broker);
    let (second, second_delivery) = answer_new_request(&broker);

    assert_eq!(
        (first_delivery, second_delivery),
        (SafResultDelivery::Parked, SafResultDelivery::Parked)
    );
    assert_eq!(broker.stats().undelivered_results, 2);
    assert!(sink.received().is_empty());
    // Пока приёмник отказывает, попытка стоит ровно одного вызова приёмника: остальные ждут за первым.
    let attempts_before = sink.attempts();
    assert_eq!(broker.redeliver_parked(), 0);
    assert_eq!(sink.attempts(), attempts_before + 1);

    sink.accept_from_now();
    assert_eq!(broker.redeliver_parked(), 2);
    assert_eq!(
        sink.received(),
        vec![
            selected(first, "content://usb/parked"),
            selected(second, "content://usb/parked")
        ],
        "порядок ответов сохранён"
    );
    assert_eq!(broker.redeliver_parked(), 0, "каждый ответ доставлен ровно один раз");
}

#[test]
fn a_parked_result_does_not_block_the_next_picker() {
    let shell = FakeSafShell::answering(CommandOutcome::Queued);
    let broker = SafPickerBroker::new(Arc::clone(&shell) as Arc<dyn SafStorageService>);
    answer_new_request(&broker);

    let next = broker.new_request(None);
    assert_eq!(
        broker.request(next, &SafPickAcceptance::any_directory()),
        SafRequestOutcome::Shown
    );
    assert_eq!(shell.platform_calls(), 2);
}

#[test]
fn parking_overflow_drops_the_oldest_result_and_counts_it() {
    let broker = SafPickerBroker::new(FakeSafShell::answering(CommandOutcome::Queued));
    let ids: Vec<SafPickRequestId> = (0..MAX_PARKED_RESULTS + 2)
        .map(|_| answer_new_request(&broker).0)
        .collect();

    assert_eq!(broker.stats().parked_dropped, 2);

    let sink = SwitchableSink::default();
    sink.accept_from_now();
    broker.set_sink(Arc::new(sink.clone()));
    let delivered: Vec<SafPickRequestId> = sink.received().into_iter().map(|result| result.id).collect();
    assert_eq!(
        delivered,
        ids[2..],
        "вытеснены два самых старых, остальные в порядке прихода"
    );
}

#[test]
fn platform_refusal_without_a_working_sink_parks_its_unavailable_answer() {
    // Приёмника нет вовсе.
    let broker = SafPickerBroker::new(FakeSafShell::answering(CommandOutcome::Queued));
    let request = broker.new_request(None);
    broker.request(request.clone(), &SafPickAcceptance::any_directory());
    broker.platform_refused();
    assert_eq!(broker.in_flight_request(), None);
    assert_eq!(broker.stats().results_without_sink, 1);
    let sink = SwitchableSink::default();
    sink.accept_from_now();
    broker.set_sink(Arc::new(sink.clone()));
    assert_eq!(sink.received(), vec![unavailable(request.id)]);

    // Приёмник есть, но отказывает.
    let broker = SafPickerBroker::new(FakeSafShell::answering(CommandOutcome::Queued));
    let refusing = SwitchableSink::default();
    broker.set_sink(Arc::new(refusing.clone()));
    let request = broker.new_request(None);
    broker.request(request.clone(), &SafPickAcceptance::any_directory());
    broker.platform_refused();
    assert_eq!(broker.stats().undelivered_results, 1);
    refusing.accept_from_now();
    assert_eq!(broker.redeliver_parked(), 1);
    assert_eq!(refusing.received(), vec![unavailable(request.id)]);
}

#[test]
fn platform_refusal_without_an_open_request_parks_nothing() {
    let broker = SafPickerBroker::new(FakeSafShell::answering(CommandOutcome::Queued));
    broker.platform_refused();
    let sink = SwitchableSink::default();
    sink.accept_from_now();
    broker.set_sink(Arc::new(sink.clone()));
    assert!(sink.received().is_empty());
    assert_eq!(broker.stats(), SafPickerStats::default());
}

#[test]
fn stale_and_orphan_results_are_never_parked() {
    let broker = SafPickerBroker::new(FakeSafShell::answering(CommandOutcome::Queued));
    assert_eq!(
        broker.deliver_platform_result(selected(SafPickRequestId(40), "content://usb/x")),
        SafResultDelivery::Stale
    );
    assert_eq!(
        broker.deliver_platform_result(unavailable(SafPickRequestId(0))),
        SafResultDelivery::Orphan
    );
    let sink = SwitchableSink::default();
    sink.accept_from_now();
    broker.set_sink(Arc::new(sink.clone()));
    assert!(sink.received().is_empty());
}

// ---- Отпускание права -----------------------------------------------------------------------------------------

#[test]
fn release_grant_reports_the_platform_outcome_and_leaves_the_open_picker_alone() {
    for outcome in [
        CommandOutcome::Queued,
        CommandOutcome::NotAttached,
        CommandOutcome::Backpressure,
    ] {
        let shell = FakeSafShell::answering(CommandOutcome::Queued);
        let (broker, received) = broker_with_sink(Arc::clone(&shell));
        let open = broker.new_request(None);
        broker.request(open.clone(), &SafPickAcceptance::any_directory());

        *shell.outcome.lock().unwrap() = outcome;
        assert_eq!(broker.release_grant("content://tree/old"), outcome);

        let released = shell.released.lock().unwrap().clone();
        let expected: Vec<String> = if outcome == CommandOutcome::Queued {
            vec!["content://tree/old".to_owned()]
        } else {
            Vec::new()
        };
        assert_eq!(released, expected, "{outcome:?}");
        // Отпускание не трогает открытый запрос и ничего не отдаёт приёмнику.
        assert_eq!(broker.in_flight_request(), Some(open.id), "{outcome:?}");
        assert!(received.lock().unwrap().is_empty(), "{outcome:?}");
        assert_eq!(shell.platform_calls(), 1, "{outcome:?}");
    }
}
