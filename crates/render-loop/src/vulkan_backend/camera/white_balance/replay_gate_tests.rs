//! Что рендер видит из указаний белой при повторе: вопрос — на кадре телефона, указание из ответа — на своём кадре,
//! рука — сразу.

use std::sync::{Arc, Mutex};

use camera_contract::control::{ColorTemperature, Tint, WhiteBalanceSetting};
use camera_contract::white::{WhileAwaitingWhite, WhiteSourceId, WhiteTransition};
use shell_contract::white_schedule::WhiteExchangeSchedule;

use super::*;

/// Расписание из списка «кадр ответа → кадр указания», помнящее, что ему сообщили.
#[derive(Debug, Default)]
struct Listed {
    exchanges: Vec<(i64, i64)>,
    told: Mutex<Vec<String>>,
}

impl Listed {
    fn tell(&self, line: String) {
        self.told.lock().expect("замок теста").push(line);
    }

    fn told(&self) -> Vec<String> {
        self.told.lock().expect("замок теста").clone()
    }
}

impl WhiteExchangeSchedule for Listed {
    fn exchange_answered_on(&self, frame_sensor_ns: i64) -> Option<WhiteExchangeTurn> {
        self.exchanges
            .iter()
            .find(|(answered, _)| *answered == frame_sensor_ns)
            .map(|&(answered_on_sensor_ns, seen_on_sensor_ns)| WhiteExchangeTurn {
                answered_on_sensor_ns,
                seen_on_sensor_ns,
            })
    }

    fn note_answered(&self, frame_sensor_ns: i64) {
        self.tell(format!("answered {frame_sensor_ns}"));
    }

    fn note_seen(&self, answered_on_sensor_ns: i64, seen_on_sensor_ns: i64) {
        self.tell(format!("seen {answered_on_sensor_ns} {seen_on_sensor_ns}"));
    }

    fn note_request_never_shown(&self) {
        self.tell("never shown".to_owned());
    }
}

struct Stand {
    gate: ReplayGate,
    slot: DirectiveSlot<WhiteDirective>,
    schedule: Arc<Listed>,
}

impl Stand {
    fn new(exchanges: &[(i64, i64)]) -> Self {
        let schedule = Arc::new(Listed {
            exchanges: exchanges.to_vec(),
            ..Listed::default()
        });
        Self {
            gate: ReplayGate::new(Arc::clone(&schedule) as SharedWhiteExchangeSchedule),
            slot: DirectiveSlot::new(),
            schedule,
        }
    }

    fn publish(&self, kelvin: f64, request: Option<u64>, from_answer: Option<u64>) {
        self.slot.publish(WhiteDirective {
            white: WhiteBalanceSetting {
                temperature: ColorTemperature::from_kelvin(kelvin).expect("температура"),
                tint: Tint::NEUTRAL,
            },
            transition: WhiteTransition::Immediate,
            request: request.map(|id| WhiteSourceRequest {
                id: WhiteRequestId(id),
                source: WhiteSourceId::PHONE,
                while_awaiting: WhileAwaitingWhite::KeepShowing,
            }),
            from_answer: from_answer.map(WhiteRequestId),
        });
    }

    /// Что видно на кадре: (белая, номер вопроса).
    fn sees(&mut self, frame_sensor_ns: i64) -> (f64, Option<u64>) {
        let (_, directive) = self.gate.view(frame_sensor_ns, &self.slot).expect("указание есть");
        (
            directive.white.temperature.kelvin(),
            directive.request.map(|request| request.id.0),
        )
    }
}

#[test]
fn the_question_waits_for_the_recorded_frame_and_the_answer_for_its_own() {
    let mut stand = Stand::new(&[(30, 50)]);
    stand.publish(5000.0, Some(1), None);
    assert_eq!(
        stand.sees(10),
        (5000.0, None),
        "вопрос движка до кадра телефона не виден"
    );
    assert_eq!(stand.sees(30), (5000.0, Some(1)));
    stand.gate.note_answered(WhiteRequestId(1));
    // Движок уже учёл ответ и задал следующий вопрос.
    stand.publish(6000.0, Some(2), Some(1));
    assert_eq!(stand.sees(40), (5000.0, None), "указание из ответа ещё не пришло");
    assert_eq!(stand.sees(50), (6000.0, None));
    assert_eq!(stand.schedule.told(), ["answered 30", "seen 30 50"]);
}

#[test]
fn the_hand_is_seen_at_once_even_while_an_answer_is_awaited() {
    let mut stand = Stand::new(&[(10, 40)]);
    stand.publish(5000.0, Some(1), None);
    let _ = stand.sees(10);
    stand.gate.note_answered(WhiteRequestId(1));
    stand.publish(3000.0, None, None);
    assert_eq!(stand.sees(20), (3000.0, None));
}

#[test]
fn a_question_cancelled_before_its_frame_is_counted() {
    let mut stand = Stand::new(&[(90, 100)]);
    stand.publish(5000.0, Some(4), None);
    let _ = stand.sees(10);
    stand.publish(3000.0, None, None);
    let _ = stand.sees(20);
    assert_eq!(stand.schedule.told(), ["never shown"]);
}
