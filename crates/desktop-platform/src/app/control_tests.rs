//! Намерение `DesktopControl::focus_lost`: окно потеряло фокус — начатые жесты мыши обрываются, зажатые кнопки
//! громкости отпускаются. Отпускание мог получить другой клиент; без этого приложение считало бы кнопку зажатой
//! до ухода экрана. События читаются прямо из очереди оболочки, как их получил бы маршрутизатор приложения.

use std::path::PathBuf;
use std::sync::Arc;

use shell_contract::event::ShellEvent;
use shell_contract::event_queue::{ShellEventReceiver, ShellQueueConfig, shell_event_channel};
use shell_contract::hardware_key::{HardwareKey, KeyPhase};
use shell_contract::touch::{SurfacePoint, TouchPhase};

use super::control::{ControlParts, DesktopControl};
use super::display::SnapshotPortSlot;
use crate::clock::MonotonicClock;
use crate::event_link::EventLink;
use crate::input::keys::{DesktopKey, KeyEdge};
use crate::input::pointer::{ButtonState, PointerInput};
use crate::run_journal::RunJournal;
use crate::screen_profile::PhoneScreenProfile;
use crate::stubs::commands::{PermissionPolicy, PermissionPolicyHandle};
use crate::test_support::{ManualClock, TempDir};
use crate::text_input::text_input_channel;
use crate::vsync::{DesktopVsync, RefreshRate, VsyncConfig, VsyncMode};
use crate::window_fit::{CursorMapping, CursorPlacement};

/// Управление на настоящей очереди событий и его выход (что получило бы приложение).
struct Harness {
    control: DesktopControl,
    events: ShellEventReceiver,
    _run_dir: TempDir,
}

/// Профиль экрана телефона владельца из репозитория (тот же файл, что читает запуск).
fn owner_screen_profile() -> PhoneScreenProfile {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../device-profiles/oneplus-cph2447/screen.json");
    PhoneScreenProfile::load(&path).expect("профиль экрана телефона")
}

fn harness() -> Harness {
    let run_dir = TempDir::new("control");
    let clock: Arc<dyn MonotonicClock> = ManualClock::starting_at(1_000_000_000);
    let journal = RunJournal::open(run_dir.path(), Arc::clone(&clock)).expect("журнал прогона");
    let (sender, receiver) = shell_event_channel(ShellQueueConfig::default()).expect("очередь событий");
    let events = EventLink::new(sender);
    let vsync = DesktopVsync::new(
        VsyncConfig {
            refresh_rate: RefreshRate::from_millihertz(60_000).expect("60 Гц"),
            mode: VsyncMode::MetronomeOnly,
        },
        Arc::clone(&clock),
    );
    let (_text_input, text_tool) = text_input_channel(journal, events.clone());
    let control = DesktopControl::new(ControlParts {
        events,
        profile: owner_screen_profile(),
        clock,
        permission: PermissionPolicyHandle::new(PermissionPolicy::Granted),
        snapshots: SnapshotPortSlot::default(),
        text_answers: text_tool.answers,
        vsync: vsync.feed(),
    });
    Harness {
        control,
        events: receiver,
        _run_dir: run_dir,
    }
}

/// Всё, что уже лежит в очереди.
fn drain(events: &ShellEventReceiver) -> Vec<ShellEvent> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

fn inside(x_px: f32, y_px: f32) -> PointerInput {
    PointerInput::Moved(CursorMapping {
        point: SurfacePoint { x_px, y_px },
        placement: CursorPlacement::Inside,
    })
}

#[test]
fn focus_lost_releases_held_volume_key_and_cancels_the_mouse_finger_exactly_once() {
    let harness = harness();
    let control = &harness.control;
    control
        .key(DesktopKey::PageUp, KeyEdge::Down, ButtonState::Released)
        .expect("громкость вверх нажата");
    control.pointer(inside(540.0, 1200.0)).expect("курсор");
    control
        .pointer(PointerInput::LeftButton(ButtonState::Pressed))
        .expect("кнопка мыши нажата");
    let before = drain(&harness.events);
    assert!(
        before.iter().any(|event| matches!(
            event,
            ShellEvent::HardwareKey(key) if key.key == HardwareKey::VolumeUp && key.phase == KeyPhase::Pressed
        )),
        "нажатие громкости дошло: {before:?}"
    );
    assert!(
        before
            .iter()
            .any(|event| matches!(event, ShellEvent::Touch(touch) if touch.phase == TouchPhase::Began)),
        "палец мыши коснулся: {before:?}"
    );

    control.focus_lost().expect("потеря фокуса");
    let on_focus_lost = drain(&harness.events);
    assert!(
        on_focus_lost
            .iter()
            .any(|event| matches!(event, ShellEvent::Touch(touch) if touch.phase == TouchPhase::Cancelled)),
        "начатое касание мыши отменено: {on_focus_lost:?}"
    );
    let released: Vec<_> = on_focus_lost
        .iter()
        .filter_map(|event| match event {
            ShellEvent::HardwareKey(key) => Some((key.key, key.phase)),
            _ => None,
        })
        .collect();
    assert_eq!(
        released,
        vec![(HardwareKey::VolumeUp, KeyPhase::Released)],
        "зажатая громкость отпущена ровно один раз"
    );

    // Повторная потеря фокуса: отпускать и отменять уже нечего — приложению не уходит ничего.
    control.focus_lost().expect("повторная потеря фокуса");
    assert!(drain(&harness.events).is_empty(), "повтор ничего не шлёт");
}

#[test]
fn focus_lost_without_held_keys_or_gestures_sends_nothing() {
    let harness = harness();
    harness
        .control
        .pointer(inside(100.0, 100.0))
        .expect("курсор без нажатия");
    let _hover = drain(&harness.events);
    harness.control.focus_lost().expect("потеря фокуса");
    assert!(drain(&harness.events).is_empty(), "без зажатого нечего отпускать");
}
