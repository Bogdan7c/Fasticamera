//! Пауза превью ради раздачи сцен (FR106) сквозь настоящий источник кадров экрана: настоящий экран, настоящий
//! исполнитель настроек и настоящий владелец раздачи (сервер на петле); подставлен только движок камеры, который
//! записывает команды паузы. Проверяем то, что видит движок: какие команды и сколько раз до него дошли.

use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use camera_screen::{CameraActivityWish, SceneSharingSwitch, SettingsPage};
use settings_contract::{PausePreviewSwitch, SettingChange};

use super::*;
use crate::lan_sharing::test_support::{SharingRig, port_accepts_connections, wait_until};

/// Хранилище в памяти с закрепом запуска «Pause Preview» (или без него).
fn store_with_pause_pin(pin: Option<PausePreviewSwitch>) -> SettingsStore {
    let config = StoreConfig {
        mode: StoreMode::InMemory,
        launch_pins: LaunchPins {
            pause_preview: pin,
            ..LaunchPins::default()
        },
        ..StoreConfig::default()
    };
    SettingsStore::open(
        std::path::Path::new("."),
        &config,
        LegacyWhiteSource::UnavailableThisRun,
    )
    .expect("конфиг верен")
    .store
}

/// Экран над хранилищем при уже включённой раздаче (закреп запуска `share_scenes on`): экран получает положение
/// тумблера сам, без нажатия.
fn stand_with_sharing_on(rig: &SharingRig, store: SettingsStore) -> Stand {
    rig.handle.request(SceneSharingSwitch::On);
    let mut stand = Stand::start_with_sharing(store, CameraPresence::Live, Some(rig.handle.clone()));
    stand.frames(3);
    stand
}

fn wish_of(stand: &Stand) -> CameraActivityWish {
    stand.source.screen.state().camera_activity_wish()
}

fn open_debug_page(stand: &mut Stand) {
    stand.open_settings_page();
    stand.act(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
}

fn close_all_pages(stand: &mut Stand) {
    while stand.source.screen.state().is_settings_page_open() {
        stand.act(ScreenAction::SettingsBackRequested);
    }
}

const RUNNING_THEN_PAUSED: [StreamingPause; 2] = [StreamingPause::Running, StreamingPause::Paused];

#[test]
fn sharing_pauses_the_camera_on_the_camera_screen_and_the_sharing_server_keeps_running() {
    let rig = SharingRig::new("preview-pause-on");
    let stand = stand_with_sharing_on(&rig, memory_store());

    assert_eq!(
        wish_of(&stand),
        CameraActivityWish::PausedForSharing,
        "экран камеры, настроек нет"
    );
    assert_eq!(
        stand.engine.pauses(),
        RUNNING_THEN_PAUSED,
        "команда паузы ушла движку ровно один раз"
    );
    let address = rig.wait_ready();
    assert!(port_accepts_connections(address), "раздача при паузе камеры идёт");
}

#[test]
fn the_pause_command_is_not_repeated_while_nothing_changes() {
    let rig = SharingRig::new("preview-pause-quiet");
    let mut stand = stand_with_sharing_on(&rig, memory_store());

    stand.frames(12);

    assert_eq!(stand.engine.pauses(), RUNNING_THEN_PAUSED);
}

#[test]
fn a_refused_pause_is_retried_each_frame_and_a_refused_resume_too_and_each_stops_once_taken() {
    let rig = SharingRig::new("preview-pause-retry");
    rig.handle.request(SceneSharingSwitch::On);
    let mut stand = Stand::start_with_sharing(memory_store(), CameraPresence::Live, Some(rig.handle.clone()));
    // Очередь движка полна с самого начала: «пауза» отвергается и повторяется на каждом кадре.
    stand.engine.answer_with(Delivery::QueueFull);
    stand.frames(6);
    let refused = stand
        .engine
        .pauses()
        .iter()
        .filter(|pause| **pause == StreamingPause::Paused)
        .count();
    assert!(refused >= 3, "отказ повторяется на следующих кадрах: {refused}");

    stand.engine.answer_with(Delivery::Accepted);
    stand.frames(3);
    let taken = stand.engine.pauses().len();
    stand.frames(6);
    assert_eq!(stand.engine.pauses().len(), taken, "принятая пауза больше не шлётся");
    assert_eq!(stand.engine.pauses().last(), Some(&StreamingPause::Paused));

    // Снятие: человек выключает раздачу на странице Debug и закрывает страницы; очередь снова полна.
    open_debug_page(&mut stand);
    stand.act(ScreenAction::SceneSharingTapped);
    stand.engine.answer_with(Delivery::QueueFull);
    close_all_pages(&mut stand);
    stand.frames(3);
    let resumes_refused = stand
        .engine
        .pauses()
        .iter()
        .rev()
        .take_while(|pause| **pause == StreamingPause::Running)
        .count();
    assert!(
        resumes_refused >= 3,
        "отказ «снять паузу» тоже повторяется: {resumes_refused}"
    );
    stand.engine.answer_with(Delivery::Accepted);
    stand.frames(3);
    let settled = stand.engine.pauses().len();
    stand.frames(6);
    assert_eq!(stand.engine.pauses().len(), settled, "и тоже один раз после принятия");
    assert_eq!(stand.engine.pauses().last(), Some(&StreamingPause::Running));
}

#[test]
fn closing_settings_under_sharing_does_not_raise_the_camera_and_switching_sharing_off_does_once() {
    let rig = SharingRig::new("preview-pause-settings");
    let mut stand = stand_with_sharing_on(&rig, memory_store());

    stand.open_settings_page();
    assert_eq!(wish_of(&stand), CameraActivityWish::PausedForSettings);
    close_all_pages(&mut stand);
    stand.frames(4);
    assert_eq!(wish_of(&stand), CameraActivityWish::PausedForSharing);
    assert_eq!(
        stand.engine.pauses(),
        RUNNING_THEN_PAUSED,
        "страница открылась и закрылась под раздачей: движок «Running» не слышал"
    );

    open_debug_page(&mut stand);
    stand.act(ScreenAction::SceneSharingTapped);
    assert_eq!(
        stand.engine.pauses(),
        RUNNING_THEN_PAUSED,
        "раздачу выключили под открытой страницей: пауза остаётся по причине страницы"
    );
    close_all_pages(&mut stand);
    stand.frames(4);
    assert_eq!(wish_of(&stand), CameraActivityWish::Live);
    assert_eq!(
        stand.engine.pauses(),
        [StreamingPause::Running, StreamingPause::Paused, StreamingPause::Running],
        "причин не осталось: камера ожила сама, одной командой"
    );
}

#[test]
fn switching_the_toggle_off_and_on_again_lets_the_camera_go_and_stops_it_again() {
    let rig = SharingRig::new("preview-pause-toggle");
    let mut stand = stand_with_sharing_on(&rig, memory_store());

    stand.open_settings_page();
    stand.change(SettingChange::DebugPausePreview(PausePreviewSwitch::Off));
    close_all_pages(&mut stand);
    stand.frames(4);
    assert_eq!(
        wish_of(&stand),
        CameraActivityWish::Live,
        "тумблер выключен, раздача идёт"
    );
    assert_eq!(stand.engine.pauses().last(), Some(&StreamingPause::Running));
    assert!(
        port_accepts_connections(rig.wait_ready()),
        "раздача жива при живой камере"
    );

    stand.open_settings_page();
    stand.change(SettingChange::DebugPausePreview(PausePreviewSwitch::On));
    close_all_pages(&mut stand);
    stand.frames(4);
    assert_eq!(wish_of(&stand), CameraActivityWish::PausedForSharing);
    assert_eq!(stand.engine.pauses().last(), Some(&StreamingPause::Paused));
}

#[test]
fn the_cameras_own_not_live_facts_under_the_pause_do_not_change_the_wish_or_flap_the_command() {
    let rig = SharingRig::new("preview-pause-facts");
    let mut stand = stand_with_sharing_on(&rig, memory_store());

    // Движок на паузе сообщает экрану «камера стартует» (тёплая пауза видна экрану так).
    *stand.presence.lock().expect("замок") = CameraPresence::Starting;
    stand.frames(6);

    assert_eq!(wish_of(&stand), CameraActivityWish::PausedForSharing);
    assert_eq!(
        stand.engine.pauses(),
        RUNNING_THEN_PAUSED,
        "обратной связи «пауза → факт → пауза» нет"
    );
}

#[test]
fn a_launch_pin_beats_the_choice_in_both_directions() {
    let off_rig = SharingRig::new("preview-pause-pin-off");
    let pinned_off = store_with_pause_pin(Some(PausePreviewSwitch::Off));
    let stand = stand_with_sharing_on(&off_rig, pinned_off);
    assert_eq!(
        wish_of(&stand),
        CameraActivityWish::Live,
        "закреп off: раздача идёт, камера живая"
    );
    assert_eq!(stand.engine.pauses(), [StreamingPause::Running]);

    let on_rig = SharingRig::new("preview-pause-pin-on");
    let chosen_off = store_with_pause_pin(Some(PausePreviewSwitch::On));
    chosen_off.apply(SettingChange::DebugPausePreview(PausePreviewSwitch::Off));
    let stand = stand_with_sharing_on(&on_rig, chosen_off);
    assert_eq!(
        wish_of(&stand),
        CameraActivityWish::PausedForSharing,
        "закреп on сильнее выбора «выкл»"
    );
    assert_eq!(stand.engine.pauses(), RUNNING_THEN_PAUSED);
}

#[test]
fn going_to_the_background_and_back_keeps_the_pause_and_reopens_the_sharing_port() {
    let rig = SharingRig::new("preview-pause-background");
    let store = memory_store();
    let first = stand_with_sharing_on(&rig, store.clone());
    let first_address = rig.wait_ready();
    assert_eq!(first.engine.pauses(), RUNNING_THEN_PAUSED);

    // Уход в фон: порт закрывается до возврата из `app_paused`, экран уходит (камера отпускается его концом жизни).
    rig.handle.app_paused();
    assert!(!port_accepts_connections(first_address), "в фоне порта нет");
    let first_engine = Arc::clone(&first.engine);
    drop(first);
    assert_eq!(
        first_engine.pauses().last(),
        Some(&StreamingPause::Running),
        "конец жизни экрана снял паузу"
    );

    // Возврат: тот же владелец раздачи, новый экран с чистой памятью «что принято».
    rig.handle.app_resumed();
    let mut second = Stand::start_with_sharing(store, CameraPresence::Live, Some(rig.handle.clone()));
    second.frames(4);

    assert_eq!(
        wish_of(&second),
        CameraActivityWish::PausedForSharing,
        "раздача включена: экран просит паузу сам"
    );
    assert_eq!(
        second.engine.pauses(),
        RUNNING_THEN_PAUSED,
        "новый экран поставил паузу заново"
    );
    let reopened = rig.wait_ready();
    wait_until("порт снова принимает", || {
        port_accepts_connections(reopened)
    });
}
