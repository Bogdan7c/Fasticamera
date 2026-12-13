//! Номера повторяющихся запросов (FR40): движок нумерует запрос при отправке и помнит, какой номер в силе.
//!
//! Проверяется то, что получил бэкенд (fake хранит номер вместе с запросом), и то, что движок считает
//! запросом в силе, — и что эти два ответа совпадают.

use camera_contract::request_ticket::RequestTicket;
use camera_contract::three_a::{FlickerProtectionSetting, MainsFrequency};

use super::standby_support::*;
use super::*;
use crate::backend::{BackendFailure, RequestFailure};

const PROTECT_60: FlickerProtectionSetting = FlickerProtectionSetting::Protect(MainsFrequency::Hz60);

fn ticket(number: u64) -> RequestTicket {
    RequestTicket::from_raw(number)
}

/// Номер основного запроса в силе по версии движка.
fn engine_ticket(rig: &Rig) -> Option<RequestTicket> {
    rig.engine.standing_primary_request().map(|standing| standing.ticket)
}

/// Сменить только защиту от мерцания: план управления тот же, запрос обязан уйти заново (вендорский AE).
fn resend_request(rig: &mut Rig, setting: FlickerProtectionSetting) {
    assert_eq!(
        rig.send(CameraCommand::SetFlickerProtection { setting }),
        CommandOutcome::Accepted
    );
}

#[test]
fn first_request_gets_ticket_one_and_engine_and_backend_agree_on_it() {
    let mut rig = Rig::new();
    assert_eq!(rig.engine.standing_primary_request(), None, "до потока запроса нет");
    assert_eq!(rig.fake.repeating_ticket(), None);

    rig.start_streaming_on_wide();

    let standing = rig.engine.standing_primary_request().expect("запрос в силе");
    assert_eq!(standing.ticket, RequestTicket::FIRST);
    assert_eq!(
        rig.fake.repeating_ticket(),
        Some(standing.ticket),
        "бэкенд получил тот же номер"
    );
    assert_eq!(
        Some((standing.request.intent, standing.request.controls)),
        rig.fake.repeating_request(),
        "номер относится к тому запросу, который в силе"
    );
}

#[test]
fn ticket_is_spent_only_on_real_sends_and_the_same_plan_keeps_the_number() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    assert_eq!(engine_ticket(&rig), Some(ticket(1)));

    // Повтор того же значения и пустая доводка (`reconcile`) запрос не перестраивают: номер не тратится.
    assert_eq!(
        rig.send(CameraCommand::SetFlickerProtection {
            setting: FlickerProtectionSetting::Protect(MainsFrequency::Hz50),
        }),
        CommandOutcome::AlreadyInState
    );
    rig.advance(Duration::from_millis(5));
    assert!(rig.fake.take_calls().is_empty(), "запрос не перестраивали");
    assert_eq!(engine_ticket(&rig), Some(ticket(1)));
    assert_eq!(rig.fake.repeating_ticket(), Some(ticket(1)));

    // Каждая настоящая отправка — следующий номер, строго по возрастанию без пропусков.
    resend_request(&mut rig, PROTECT_60);
    assert_eq!(engine_ticket(&rig), Some(ticket(2)));
    assert_eq!(rig.fake.repeating_ticket(), Some(ticket(2)));
    resend_request(&mut rig, FlickerProtectionSetting::Off);
    assert_eq!(engine_ticket(&rig), Some(ticket(3)));
    assert_eq!(rig.fake.repeating_ticket(), Some(ticket(3)));
}

#[test]
fn ticket_does_not_change_which_requests_the_engine_considers_equal() {
    // Если бы номер входил в сравнение запросов, каждый шаг доводки слал бы запрос заново (шторм).
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    for _ in 0..5 {
        rig.advance(Duration::from_millis(20));
    }
    assert!(rig.fake.take_calls().is_empty(), "лишних отправок нет");
    assert_eq!(engine_ticket(&rig), Some(ticket(1)));
}

#[test]
fn rejected_send_spends_its_number_and_leaves_no_ticket_in_force() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    assert_eq!(engine_ticket(&rig), Some(ticket(1)));

    // Бэкенд отвергает перестроенный запрос (номер 2 израсходован) — сессия сносится, запроса «в силе» нет.
    rig.fake
        .push_request_result(Err(RequestFailure::Backend(BackendFailure {
            operation: "set_repeating_request",
            code: -1,
            detail: "отказ в тесте".to_owned(),
        })));
    resend_request(&mut rig, PROTECT_60);
    assert_eq!(
        rig.engine.standing_primary_request(),
        None,
        "отвергнутый номер в силу не вошёл"
    );
    assert_eq!(rig.fake.repeating_ticket(), None);

    // Восстановление отправляет новый запрос: номер 3 (двойка потрачена на отказ), не повтор двойки.
    for _ in 0..50 {
        if rig.engine.standing_primary_request().is_some() {
            break;
        }
        rig.advance(Duration::from_secs(1));
    }
    assert_eq!(engine_ticket(&rig), Some(ticket(3)));
    assert_eq!(rig.fake.repeating_ticket(), Some(ticket(3)));
}

#[test]
fn stopping_the_stream_takes_the_ticket_away_and_resuming_issues_a_new_one() {
    use crate::streaming_pause::StreamingPause;
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    assert_eq!(engine_ticket(&rig), Some(ticket(1)));

    assert_eq!(
        rig.send(CameraCommand::SetStreamingPause {
            pause: StreamingPause::Paused
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(rig.engine.standing_primary_request(), None, "запрос снят — номер снят");
    assert_eq!(rig.fake.repeating_ticket(), None);

    assert_eq!(
        rig.send(CameraCommand::SetStreamingPause {
            pause: StreamingPause::Running
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        engine_ticket(&rig),
        Some(ticket(2)),
        "тот же план, но это новая отправка"
    );
    assert_eq!(rig.fake.repeating_ticket(), Some(ticket(2)));
}

#[test]
fn warm_camera_gets_its_own_ticket_from_the_shared_counter() {
    let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
    let primary = rig.lens.rig.engine.standing_primary_request().expect("основной запрос");
    rig.wheel_at(1.0);

    let warm = rig
        .lens
        .rig
        .engine
        .standing_standby_ticket(slot(0))
        .expect("запрос тёплой");
    assert!(warm > primary.ticket, "общий счётчик: номер тёплой позже основного");
    assert_eq!(rig.lens.rig.fake.standby_repeating_ticket(slot(0)), Some(warm));
    assert_eq!(
        rig.lens.rig.fake.repeating_ticket(),
        Some(primary.ticket),
        "запрос основной тёплая не трогает"
    );
}

#[test]
fn promotion_keeps_every_ticket_with_the_session_it_was_sent_for() {
    let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
    rig.wheel_at(1.0);
    rig.make_standby_ready(0);
    let old_primary = rig
        .lens
        .rig
        .engine
        .standing_primary_request()
        .expect("основной запрос")
        .ticket;
    let warm = rig
        .lens
        .rig
        .engine
        .standing_standby_ticket(slot(0))
        .expect("запрос тёплой");

    rig.tap_while_warm(0.5);

    let fake = &rig.lens.rig.fake;
    let engine = &rig.lens.rig.engine;
    let new_primary = engine.standing_primary_request().expect("запрос новой основной").ticket;
    assert!(
        new_primary > warm && new_primary > old_primary,
        "новая основная получила новый номер, а не унаследовала старый: {new_primary} / {warm} / {old_primary}"
    );
    assert_eq!(
        fake.repeating_ticket(),
        Some(new_primary),
        "движок и бэкенд видят один номер основной"
    );
    // Прежняя основная осталась в ячейке: что движок помнит о её запросе, то и у бэкенда.
    let former_primary_ticket = engine.standing_standby_ticket(slot(0));
    let former_primary_ticket = former_primary_ticket.expect("у прежней основной запрос не потерялся");
    let issued = [old_primary, warm, new_primary, former_primary_ticket];
    for (index, first) in issued.iter().enumerate() {
        assert!(
            !issued[index + 1..].contains(first),
            "номера не повторяются: {issued:?}"
        );
    }
    assert_eq!(
        Some(former_primary_ticket),
        fake.standby_repeating_ticket(slot(0)),
        "номер ячейки поехал вместе с её сессией"
    );
}

#[test]
fn secondary_camera_request_gets_its_own_ticket_and_leaves_the_primary_one_alone() {
    use camera_contract::dual_cam::DualCamCommandRequest;
    use camera_contract::geometry::PixelSize;

    use super::lens_support::LensRig;

    let mut lens = LensRig::streaming_on_wide();
    let primary_before = lens
        .rig
        .engine
        .standing_primary_request()
        .expect("основной запрос")
        .ticket;

    assert_eq!(
        lens.rig.send(CameraCommand::SetDualCam {
            request: DualCamCommandRequest::Active {
                preferred_front_size: Some(PixelSize {
                    width: 2304,
                    height: 1728,
                }),
                max_fps: 30,
            },
        }),
        CommandOutcome::Accepted
    );

    let secondary = lens
        .rig
        .fake
        .secondary_repeating_ticket()
        .expect("запрос вторичной камеры");
    assert!(
        secondary > primary_before,
        "общий счётчик: вторичная получила следующий номер"
    );
    assert_eq!(
        lens.rig
            .engine
            .standing_primary_request()
            .map(|standing| standing.ticket),
        Some(primary_before),
        "запрос основной вторичная не перенумеровала"
    );
    assert_eq!(lens.rig.fake.repeating_ticket(), Some(primary_before));
}

/// Номера, которыми помечены результаты кадров, ещё не отданные движку (в порядке прихода).
fn echoed_tickets_of_pending_results(rig: &Rig) -> Vec<Option<RequestTicket>> {
    rig.collector
        .events
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(|event| match event {
            BackendEvent::CaptureCompleted { result, .. } => Some(result.three_a.request_ticket),
            _ => None,
        })
        .collect()
}

#[test]
fn backend_echoes_the_ticket_of_the_request_in_force_in_every_frame_result() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();

    rig.fake.complete_frames(2, Duration::from_millis(16));
    assert_eq!(
        echoed_tickets_of_pending_results(&rig),
        vec![Some(ticket(1)), Some(ticket(1))],
        "кадры первого запроса несут номер 1"
    );
    rig.pump();

    // Замена запроса: кадры, пришедшие после неё, несут новый номер.
    resend_request(&mut rig, PROTECT_60);
    rig.fake.complete_frames(1, Duration::from_millis(16));
    assert_eq!(echoed_tickets_of_pending_results(&rig), vec![Some(ticket(2))]);
}
