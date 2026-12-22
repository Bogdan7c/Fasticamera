//! Список действий сцены и разбор записей: порядок, место среди кадров, что считается действием.

use camera_contract::control::{Control, ExposureBias, Iso};
use camera_contract::zoom::ZoomGesture;
use frame_journal::input_reader::{InputLine, JournalInputs, parse_journal_inputs};
use frame_journal::record::{FrameAnchor, LockState};
use scene_inputs::{FrameKeySource, InputPlacement, PlacedInput};

use super::action::HumanAction;
use super::camera_apply::tap_side_center;
use super::schedule::schedule;

fn lines(records: &[&str]) -> Vec<InputLine> {
    let mut text = "{\"k\":\"header\",\"schema\":3}\n".to_owned();
    for (number, record) in records.iter().enumerate() {
        text.push_str(&format!("{{\"t\":{number},\"n\":{number},{record}}}\n"));
    }
    match parse_journal_inputs(&text).expect("журнал разбирается") {
        JournalInputs::Available {
            lines,
            unreadable_lines,
            ..
        } => {
            assert_eq!(unreadable_lines, 0, "строки журнала теста читаются");
            assert_eq!(lines.len(), records.len(), "каждая строка теста — вход");
            lines
        }
        JournalInputs::PredatesInputs { .. } => panic!("схема 3 несёт входы"),
    }
}

/// Запись, случившаяся после кадра с меткой `after`; `None` — раньше первого кадра.
fn placed(line: InputLine, after: Option<i64>) -> PlacedInput {
    let placement = after.map_or(InputPlacement::BeforeFirstFrame, |sensor_ns| {
        InputPlacement::FrameNotInScene {
            key: FrameAnchor {
                sensor_ns,
                seq: None,
                frame_number: None,
            },
            key_source: FrameKeySource::OwnersAnchor,
        }
    });
    PlacedInput { line, placement }
}

#[test]
fn actions_keep_ordinal_order_and_stand_before_the_first_later_frame_states_are_left_out() {
    let parsed = lines(&[
        r#""k":"action","action":"exposure_bias","ev":1.5"#,
        r#""k":"action","action":"exposure_bias","ev":-1.0,"cause":"journal_file_start""#,
        r#""k":"action","action":"metering_point","request":1,"rect":[0.4,0.4,0.2,0.2],"lock":"locked""#,
        r#""k":"action","action":"manual_exposure","iso":{"mode":"manual","value":200},"shutter_ns":{"mode":"auto"}"#,
        r#""k":"action","action":"lens_intent","facing":"back","ratio":2.0,"gesture":"continuous""#,
        r#""k":"action","action":"record_start""#,
    ]);
    let after = [None, Some(100), Some(200), Some(200), Some(250), Some(900)];
    let placed: Vec<PlacedInput> = parsed
        .into_iter()
        .zip(after)
        .map(|(line, after)| placed(line, after))
        .collect();

    let actions = schedule(&placed, &[100, 200, 300]);

    let summary: Vec<(u64, u64, &str)> = actions.iter().map(|a| (a.n, a.before_frame, a.kind)).collect();
    assert_eq!(
        summary,
        [
            (0, 0, "exposure_bias"),
            // Повтор начала файла (n = 1) — состояние, а не действие.
            (2, 2, "metering_point"),
            (3, 2, "manual_exposure"),
            (4, 2, "lens_intent"),
            // После последнего кадра — номер, равный числу кадров.
            (5, 3, "record_start"),
        ]
    );
    assert_eq!(
        actions[0].action,
        HumanAction::ExposureBias {
            bias: ExposureBias::from_ev(1.5).expect("число")
        }
    );
    assert_eq!(
        actions[1].action,
        HumanAction::MeteringPoint {
            rect: [0.4, 0.4, 0.2, 0.2],
            lock: LockState::Locked
        }
    );
    assert_eq!(
        actions[2].action,
        HumanAction::ManualExposure {
            iso: Control::Manual(Iso::new(200).expect("ISO")),
            shutter: Control::Auto,
            focus: None
        }
    );
    let HumanAction::LensIntent { intent } = &actions[3].action else {
        panic!("{:?}", actions[3].action);
    };
    assert_eq!((intent.ratio.value(), intent.gesture), (2.0, ZoomGesture::Continuous));
}

#[test]
fn a_value_the_types_refuse_stays_in_the_list_with_its_reason() {
    let parsed = lines(&[
        r#""k":"action","action":"manual_exposure","iso":{"mode":"manual","value":0},"shutter_ns":{"mode":"auto"}"#,
    ]);
    let actions = schedule(&[placed(parsed.into_iter().next().expect("строка"), None)], &[100]);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].kind, "manual_exposure");
    assert!(
        matches!(&actions[0].action, HumanAction::Unreadable { reason, .. } if !reason.is_empty()),
        "{:?}",
        actions[0].action
    );
}

#[test]
fn a_tap_rect_cut_by_the_frame_edge_gives_back_the_tapped_point() {
    // Квадрат 200 px вокруг (50 px, 1500 px) в кадре 4000×3000: слева обрезан до 150 px.
    let (x, y) = tap_side_center([0.0, 1400.0 / 3000.0, 150.0 / 4000.0, 200.0 / 3000.0], (4000, 3000));
    assert!((x - 50.0 / 4000.0).abs() < 1.0e-4, "{x}");
    assert!((y - 0.5).abs() < 1.0e-4, "{y}");
    // Обрезан справа: точка в 30 px от правого края.
    let (x, _) = tap_side_center([3870.0 / 4000.0, 0.4, 130.0 / 4000.0, 200.0 / 3000.0], (4000, 3000));
    assert!((x - 3970.0 / 4000.0).abs() < 1.0e-4, "{x}");
    // Не обрезан: середина.
    let (x, y) = tap_side_center([0.4, 0.5, 0.05, 200.0 / 3000.0], (4000, 3000));
    assert!(
        (x - 0.425).abs() < 1.0e-4 && (y - (0.5 + 100.0 / 3000.0)).abs() < 1.0e-4,
        "{x} {y}"
    );
}

/// Водитель отдаёт ручки потокам-участникам: сборка этого теста и есть проверка.
#[test]
fn port_handles_can_be_cloned_into_participant_threads() {
    fn handle<Handle: Clone + Send + Sync + 'static>() {}
    handle::<super::HumanActionPort>();
    handle::<super::RunDirector>();
}
