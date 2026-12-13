//! Повтор состояния камерой (FR36): запрос в силе повторяется на первом результате нового файла журнала и после
//! включения слоя; без этого повода повторов нет. Плюс E10: поведение движка одно и то же с журналом и без него.

use frame_journal::JournalLayer;
use serde_json::Value;

use super::journal_three_a::{feed_fake_frames, of_kind};
use super::*;
use crate::journal_test_support::{JournalProbe, started_path};

/// Причины всех записей `ae_request` файла, в порядке записи.
fn causes(lines: &[Value]) -> Vec<String> {
    of_kind(lines, "ae_request")
        .iter()
        .map(|line| line["cause"].as_str().expect("причина записи").to_owned())
        .collect()
}

#[test]
fn the_standing_request_is_repeated_once_per_new_file_and_never_without_a_reason() {
    let probe = JournalProbe::with_layers(&[JournalLayer::Exposure]);
    let first_file = started_path(probe.start_recording());
    let mut rig = Rig::with_config_and_journal(CameraEngineConfig::default(), probe.sink());
    rig.start_streaming_on_wide();
    let standing = rig.fake.repeating_ticket().expect("запрос принят");

    // Первый файл: запрос записан при отправке, кадры повтора не вызывают.
    feed_fake_frames(&mut rig, 5);
    let lines = probe.finish(&first_file);
    assert_eq!(
        causes(&lines).iter().filter(|cause| *cause != "submitted").count(),
        0,
        "без нового файла и без включения слоя повторов нет: {:?}",
        causes(&lines)
    );

    // Второй файл: запрос тот же, поэтому на первом же результате он записывается заново — один раз.
    let second_file = started_path(probe.start_recording());
    feed_fake_frames(&mut rig, 5);
    let lines = probe.finish(&second_file);
    let repeats: Vec<Value> = of_kind(&lines, "ae_request")
        .into_iter()
        .filter(|line| line["cause"] == "journal_file_start")
        .collect();
    assert_eq!(repeats.len(), 1, "один повтор на файл: {:?}", causes(&lines));
    assert_eq!(
        repeats[0]["ticket"].as_u64(),
        Some(standing.get()),
        "повторён тот же запрос, номер не изменился"
    );
    assert_eq!(
        rig.fake.repeating_ticket(),
        Some(standing),
        "повтор запроса камере не посылал"
    );
}

#[test]
fn turning_the_layer_on_while_the_camera_runs_repeats_the_standing_request_once() {
    // Слои фиксируются на старте записи (E14): слой включают до записи, камера к этому времени уже работает.
    let probe = JournalProbe::with_layers(&[]);
    let mut rig = Rig::with_config_and_journal(CameraEngineConfig::default(), probe.sink());
    rig.start_streaming_on_wide();
    let standing = rig.fake.repeating_ticket().expect("запрос принят");
    feed_fake_frames(&mut rig, 2);

    probe.set_desired(JournalProbe::desired_with(&[JournalLayer::Exposure]));
    let path = started_path(probe.start_recording());
    feed_fake_frames(&mut rig, 5);
    let lines = probe.finish(&path);

    let written = of_kind(&lines, "ae_request");
    assert_eq!(
        written.len(),
        1,
        "слой был выключен — записей не было; включили — один повтор: {:?}",
        causes(&lines)
    );
    assert_eq!(written[0]["cause"], "layer_enabled");
    assert_eq!(written[0]["ticket"].as_u64(), Some(standing.get()));
}

#[test]
fn a_disabled_layer_writes_no_layer_records_but_the_base_actions_stay() {
    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let mut rig = Rig::with_config_and_journal(CameraEngineConfig::default(), probe.sink());
    rig.start_streaming_on_wide();
    rig.send(CameraCommand::SetFlickerProtection {
        setting: camera_contract::three_a::FlickerProtectionSetting::Protect(
            camera_contract::three_a::MainsFrequency::Hz60,
        ),
    });
    rig.send(CameraCommand::FocusAndExposeAt {
        point: super::three_a_support::upper_left(),
    });
    feed_fake_frames(&mut rig, 3);
    let lines = probe.finish(&path);

    for kind in [
        "ae_request",
        "ae_point_released",
        "ae_proposal_review",
        "focus_state",
        "white_state",
    ] {
        assert!(
            of_kind(&lines, kind).is_empty(),
            "слой выключен, а запись {kind} есть: {lines:?}"
        );
    }
    assert!(
        lines
            .iter()
            .any(|line| line["k"] == "action" && line["action"] == "flicker_protection"),
        "действие основы пишется без слоя: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line["k"] == "action" && line["action"] == "metering_point"),
        "тап пишется без слоя: {lines:?}"
    );
}

/// Один и тот же сценарий: поток, защита от мерцания, тап, результаты, ручные значения, белое. Итог — всё, что
/// движок отдал наружу: вызовы бэкенда, события, счётчики 3A и номера запросов.
fn run_scenario(journal: frame_journal::JournalSink) -> (Vec<crate::fake::BackendCall>, String, String, Option<u64>) {
    let mut rig = Rig::with_config_and_journal(CameraEngineConfig::default(), journal);
    rig.start_streaming_on_wide();
    rig.send(CameraCommand::SetFlickerProtection {
        setting: camera_contract::three_a::FlickerProtectionSetting::Protect(
            camera_contract::three_a::MainsFrequency::Hz60,
        ),
    });
    rig.send(CameraCommand::FocusAndExposeAt {
        point: super::three_a_support::upper_left(),
    });
    feed_fake_frames(&mut rig, 4);
    rig.send(CameraCommand::SetExposureBias {
        bias: camera_contract::control::ExposureBias::from_ev(1.0).expect("EV"),
    });
    rig.send(CameraCommand::SetWhite {
        setting: camera_contract::control::WhiteBalanceSetting {
            temperature: camera_contract::control::ColorTemperature::from_kelvin(4200.0).expect("К"),
            tint: camera_contract::control::Tint::from_duv(0.01).expect("duv"),
        },
        transition: camera_contract::white::WhiteTransition::Immediate,
    });
    rig.send(CameraCommand::ResetPointOfInterest);
    feed_fake_frames(&mut rig, 4);
    let calls = rig.fake.take_calls();
    let events = format!("{:?}", rig.fresh_events());
    let status = format!("{:?}", rig.engine.status().three_a);
    (
        calls,
        events,
        status,
        rig.fake
            .repeating_ticket()
            .map(camera_contract::request_ticket::RequestTicket::get),
    )
}

#[test]
fn the_engine_behaves_identically_with_a_full_journal_and_without_any() {
    let without = run_scenario(frame_journal::JournalSink::disabled());

    let probe = JournalProbe::with_layers(JournalLayer::PRODUCT);
    let path = started_path(probe.start_recording());
    let with = run_scenario(probe.sink());
    let lines = probe.finish(&path);

    assert!(
        !of_kind(&lines, "ae_request").is_empty() && lines.iter().any(|line| line["k"] == "action"),
        "журнал при этом действительно писал: {lines:?}"
    );
    assert_eq!(with.0, without.0, "вызовы бэкенда одинаковы (E10)");
    assert_eq!(with.1, without.1, "события движка одинаковы (E10)");
    assert_eq!(with.2, without.2, "статус и счётчики 3A одинаковы (E10)");
    assert_eq!(with.3, without.3, "номера запросов одинаковы (E10)");
}

/// Номера из записей `ae_request` с данной причиной, в порядке записи.
fn tickets_with_cause(lines: &[Value], cause: &str) -> Vec<u64> {
    of_kind(lines, "ae_request")
        .iter()
        .filter(|line| line["cause"] == cause)
        .map(|line| line["ticket"].as_u64().expect("номер"))
        .collect()
}

#[test]
fn a_warm_camera_armed_before_the_file_is_repeated_in_it_and_the_promotion_frames_find_their_request() {
    use super::standby_support::{StandbyRig, StandbyRigSetup, slot};

    let probe = JournalProbe::with_layers(&[JournalLayer::Exposure]);
    // Тёплая взводится ЗАДОЛГО до начала файла: её запрос ушёл, когда записи ещё не было.
    let mut rig = StandbyRig::streaming_on_wide_with_journal(StandbyRigSetup::default(), probe.sink());
    rig.wheel_at(1.0);
    rig.make_standby_ready(0);
    let warm = rig
        .lens
        .rig
        .engine
        .standing_standby_ticket(slot(0))
        .expect("запрос тёплой");
    let primary = rig.lens.rig.fake.repeating_ticket().expect("запрос основной");

    let first_file = started_path(probe.start_recording());
    rig.lens.frames(2);
    // Тап по объективу повышает тёплую: основная сессия теперь её.
    rig.tap_while_warm(0.5);
    let promoted_primary = rig
        .lens
        .rig
        .engine
        .standing_primary_request()
        .expect("запрос новой основной")
        .ticket;
    let echoed: Vec<_> = feed_fake_frames(&mut rig.lens.rig, 3).into_iter().flatten().collect();
    let lines = probe.finish(&first_file);

    let line_of = |ticket: u64| -> String {
        of_kind(&lines, "ae_request")
            .iter()
            .find(|line| line["cause"] == "journal_file_start" && line["ticket"].as_u64() == Some(ticket))
            .and_then(|line| line["line"].as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    assert_eq!(line_of(primary.get()), "primary", "повтор основной помечен линией");
    assert_eq!(line_of(warm.get()), "standby", "повтор тёплой помечен линией");
    let mut repeated = tickets_with_cause(&lines, "journal_file_start");
    repeated.sort_unstable();
    assert_eq!(
        repeated,
        vec![primary.get(), warm.get()],
        "новый файл повторил запросы ОБЕИХ линий, каждый своей записью: {lines:?}"
    );
    let written: Vec<u64> = of_kind(&lines, "ae_request")
        .iter()
        .map(|line| line["ticket"].as_u64().expect("номер"))
        .collect();
    assert!(
        written.contains(&warm.get()),
        "кадры повышенной тёплой ссылаются на номер её запроса, и он в файле: {written:?}"
    );
    assert!(!echoed.is_empty(), "после повышения кадры пошли");
    for ticket in echoed {
        assert!(
            written.contains(&ticket.get()),
            "номер кадра {ticket} после повышения найден в файле: {written:?}"
        );
    }
    assert!(written.contains(&promoted_primary.get()));

    // Следующий файл: повышение позади. В силе запрос новой основной и запрос бывшей основной, ставшей тёплой
    // (ей поставлен новый запрос с новым номером); старый запрос повышенной тёплой снят и не повторяется.
    let former_primary = rig
        .lens
        .rig
        .engine
        .standing_standby_ticket(slot(0))
        .expect("запрос бывшей основной в ячейке");
    let second_file = started_path(probe.start_recording());
    rig.lens.frames(4);
    let lines = probe.finish(&second_file);
    let mut repeated = tickets_with_cause(&lines, "journal_file_start");
    repeated.sort_unstable();
    let mut expected = vec![promoted_primary.get(), former_primary.get()];
    expected.sort_unstable();
    assert_eq!(repeated, expected, "{lines:?}");
    assert!(
        !repeated.contains(&warm.get()),
        "снятый запрос повышенной тёплой не повторяется"
    );
}

#[test]
fn the_secondary_cameras_request_is_written_and_the_primary_standing_request_stays_the_same() {
    use camera_contract::dual_cam::DualCamCommandRequest;
    use camera_contract::geometry::PixelSize;

    use super::lens_support::LensRig;

    let probe = JournalProbe::with_layers(&[JournalLayer::Exposure]);
    let path = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());
    let primary = lens.rig.fake.repeating_ticket().expect("основной запрос");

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
    let secondary = lens.rig.fake.secondary_repeating_ticket().expect("запрос вторичной");
    let lines = probe.finish(&path);

    let written: Vec<u64> = of_kind(&lines, "ae_request")
        .iter()
        .map(|line| line["ticket"].as_u64().expect("номер"))
        .collect();
    assert!(
        written.contains(&secondary.get()),
        "запрос вторичной записан: {written:?}"
    );
    let secondary_line = of_kind(&lines, "ae_request")
        .into_iter()
        .find(|line| line["ticket"].as_u64() == Some(secondary.get()))
        .map(|line| line["line"].clone());
    assert_eq!(secondary_line, Some(Value::from("secondary")));
    assert_eq!(
        written.iter().filter(|ticket| **ticket == primary.get()).count(),
        1,
        "запись вторичной не повторила и не заменила запись основной: {written:?}"
    );
}
