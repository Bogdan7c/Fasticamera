//! Тесты клавиш: какие события телефона получает приложение.

use super::*;

fn at(millis: i64) -> MonotonicNanos {
    MonotonicNanos::from_nanos(millis * 1_000_000)
}

const NO_CTRL: ButtonState = ButtonState::Released;
const CTRL: ButtonState = ButtonState::Pressed;

fn expect_key(event: Option<ShellEvent>) -> HardwareKeyEvent {
    match event {
        Some(ShellEvent::HardwareKey(key_event)) => key_event,
        other => panic!("ожидалась аппаратная клавиша, пришло {other:?}"),
    }
}

#[test]
fn page_keys_are_volume_keys_with_press_repeat_count_and_release() {
    let mut keys = KeyTranslator::new();

    let first = expect_key(keys.handle(DesktopKey::PageUp, KeyEdge::Down, NO_CTRL, at(1)));
    let repeat_one = expect_key(keys.handle(DesktopKey::PageUp, KeyEdge::Down, NO_CTRL, at(2)));
    let repeat_two = expect_key(keys.handle(DesktopKey::PageUp, KeyEdge::Down, NO_CTRL, at(3)));
    let release = expect_key(keys.handle(DesktopKey::PageUp, KeyEdge::Up, NO_CTRL, at(4)));

    assert_eq!(
        first,
        HardwareKeyEvent {
            key: HardwareKey::VolumeUp,
            phase: KeyPhase::Pressed,
            repeat: KeyRepeat::Initial,
            time: at(1)
        }
    );
    assert!(first.is_initial_press());
    assert_eq!(repeat_one.repeat, KeyRepeat::AutoRepeat { count: 1 });
    assert_eq!(repeat_two.repeat, KeyRepeat::AutoRepeat { count: 2 });
    assert_eq!(
        (release.phase, release.repeat, release.time),
        (KeyPhase::Released, KeyRepeat::Initial, at(4))
    );

    let second_press = expect_key(keys.handle(DesktopKey::PageUp, KeyEdge::Down, NO_CTRL, at(5)));
    assert_eq!(
        second_press.repeat,
        KeyRepeat::Initial,
        "после отпускания счёт повторов начинается заново"
    );
}

#[test]
fn page_down_is_volume_down_even_with_ctrl() {
    let mut keys = KeyTranslator::new();
    let event = expect_key(keys.handle(DesktopKey::PageDown, KeyEdge::Down, CTRL, at(1)));
    assert_eq!(event.key, HardwareKey::VolumeDown);
}

#[test]
fn ctrl_arrows_rotate_the_phone_with_the_documented_sides() {
    let mut keys = KeyTranslator::new();
    for (key, expected) in [
        (DesktopKey::ArrowLeft, DeviceOrientation::LandscapeLeft),
        (DesktopKey::ArrowRight, DeviceOrientation::LandscapeRight),
        (DesktopKey::ArrowDown, DeviceOrientation::PortraitUpsideDown),
        (DesktopKey::ArrowUp, DeviceOrientation::Portrait),
    ] {
        match keys.handle(key, KeyEdge::Down, CTRL, at(1)) {
            Some(ShellEvent::DeviceOrientation(orientation)) => assert_eq!(orientation, expected, "{key:?}"),
            other => panic!("{key:?}: ожидалась ориентация, пришло {other:?}"),
        }
    }
}

#[test]
fn orientation_is_sent_only_on_change_and_only_for_ctrl_press() {
    let mut keys = KeyTranslator::new();

    assert!(
        keys.handle(DesktopKey::ArrowUp, KeyEdge::Down, CTRL, at(1)).is_none(),
        "уже портрет — смены нет"
    );
    assert!(
        keys.handle(DesktopKey::ArrowLeft, KeyEdge::Down, NO_CTRL, at(2))
            .is_none(),
        "без Ctrl стрелка не поворот"
    );
    assert!(keys.handle(DesktopKey::ArrowLeft, KeyEdge::Down, CTRL, at(3)).is_some());
    assert!(
        keys.handle(DesktopKey::ArrowLeft, KeyEdge::Down, CTRL, at(4)).is_none(),
        "автоповтор той же стрелки молчит"
    );
    assert!(
        keys.handle(DesktopKey::ArrowLeft, KeyEdge::Up, CTRL, at(5)).is_none(),
        "отпускание стрелки молчит"
    );
}

#[test]
fn release_of_a_key_we_never_saw_pressed_is_ignored() {
    let mut keys = KeyTranslator::new();
    assert!(keys.handle(DesktopKey::PageUp, KeyEdge::Up, NO_CTRL, at(1)).is_none());
}

#[test]
fn focus_loss_releases_every_held_volume_key_once() {
    let mut keys = KeyTranslator::new();
    keys.handle(DesktopKey::PageDown, KeyEdge::Down, NO_CTRL, at(1));
    keys.handle(DesktopKey::PageUp, KeyEdge::Down, NO_CTRL, at(2));

    let released = keys.release_all(at(9));

    let summary: Vec<_> = released
        .into_iter()
        .map(|event| {
            let key_event = expect_key(Some(event));
            (key_event.key, key_event.phase, key_event.time)
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (HardwareKey::VolumeUp, KeyPhase::Released, at(9)),
            (HardwareKey::VolumeDown, KeyPhase::Released, at(9)),
        ]
    );
    assert!(keys.release_all(at(10)).is_empty(), "второй раз отпускать нечего");
    assert!(
        keys.handle(DesktopKey::PageUp, KeyEdge::Up, NO_CTRL, at(11)).is_none(),
        "запоздалое отпускание не дублируется"
    );
}
