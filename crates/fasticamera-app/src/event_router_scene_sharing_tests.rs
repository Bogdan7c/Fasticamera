//! Пауза и возврат приложения доходят до владельца раздачи сцен через настоящий маршрутизатор: уход с экрана
//! закрывает порт ДО возврата управления оболочке, возврат открывает его снова.

use camera_screen::SceneSharingSwitch;

use super::*;
use crate::lan_sharing::test_support::{SharingRig, port_accepts_connections, request_to_end, wait_until};

#[test]
fn a_paused_event_closes_the_sharing_port_before_returning_and_a_resumed_event_reopens_it() {
    let rig = SharingRig::new("router-pause");
    rig.handle.request(SceneSharingSwitch::On);
    let first_address = rig.wait_ready();
    let mut harness = harness(ScenarioConfig::default());
    harness.router.camera_screen.set_scene_sharing(rig.handle.clone());
    assert!(port_accepts_connections(first_address), "до паузы порт открыт");

    harness.deliver(ShellEvent::Paused);

    // Без ожидания: к моменту, когда маршрутизатор обработал паузу, порт уже закрыт.
    assert!(
        !port_accepts_connections(first_address),
        "пауза закрыла порт до заморозки процесса"
    );
    assert_eq!(
        rig.handle.intent(),
        SceneSharingSwitch::On,
        "намерение человека пауза не стирает"
    );

    harness.deliver(ShellEvent::Resumed);
    let reopened = rig.wait_ready();
    wait_until("порт снова принимает", || {
        port_accepts_connections(reopened)
    });
    let (head, _) = request_to_end(reopened, "GET", "/v1/info", None).expect("сервер отвечает после возврата");
    assert_eq!(head.status, 200);
}

#[test]
fn pause_and_resume_never_turn_a_switched_off_sharing_on() {
    let rig = SharingRig::new("router-off");
    let mut harness = harness(ScenarioConfig::default());
    harness.router.camera_screen.set_scene_sharing(rig.handle.clone());

    harness.deliver(ShellEvent::Paused);
    harness.deliver(ShellEvent::Resumed);

    assert_eq!(rig.handle.intent(), SceneSharingSwitch::Off);
    assert!(
        rig.handle.is_idle(),
        "выключено: ни потока, ни порта, даже после паузы и возврата"
    );
}
