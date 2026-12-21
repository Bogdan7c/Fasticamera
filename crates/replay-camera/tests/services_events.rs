//! Нагрев из сцены и остановка событий вместе со службами.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::panic, reason = "тесты: отказ роняет тест с причиной")]

mod services_support;

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use camera_source::{SourceEvent, SourceEventListener};
use scene_inputs::SceneInputs;
use services_support::{Events, stand};
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom};

#[test]
fn thermal_status_of_the_scene_is_read_and_delivered_once() {
    let stand = stand("thermal", |_| {});
    let facts = SceneInputs::open(&stand.scene.0)
        .expect("сцена")
        .start_facts()
        .thermal
        .clone()
        .expect("нагрев в манифесте");
    let thermal = stand.services().thermal.expect("нагрев");
    assert_eq!(thermal.current_status().expect("статус").name(), facts.status);
    assert_eq!(
        thermal.headroom(HeadroomForecast::NOW),
        ThermalHeadroom::from_platform_value(facts.headroom.expect("запас"))
    );

    let events = Arc::new(Events::default());
    stand
        .replay
        .start_events(Arc::clone(&events) as Arc<dyn SourceEventListener>);
    stand.begin_leg();
    thread::sleep(Duration::from_millis(350));
    let delivered = events.0.lock().expect("события").clone();
    let [SourceEvent::Thermal(status)] = delivered.as_slice() else {
        panic!("одно событие нагрева без смен: {delivered:?}");
    };
    assert_eq!(status.name(), facts.status);

    // Сброс служб останавливает поток событий и отпускает слушателя.
    drop(thermal);
    drop(stand.replay);
    assert_eq!(Arc::strong_count(&events), 1);
}
