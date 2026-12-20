//! Раздача сцен по сети сквозь настоящий источник кадров экрана: нажатие на тумблер → владелец запускает настоящий
//! сервер → факт с адресом доходит до страницы; закреп запуска включает тумблер без нажатия; настройки на диске не
//! меняются. Подставлен только источник адреса Wi-Fi (на петле) и рендер/камера/снятие.

use std::path::PathBuf;

use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig};
use camera_screen::{SceneSharingStatus, SceneSharingSwitch, SceneSharingView, SettingsPage};

use super::*;
use crate::app_settings::SettingsWiring;
use crate::app_settings::engine_port::AbsentEnginePort;
use crate::lan_sharing::SceneSharingHandle;
use crate::lan_sharing::test_support::{SharingRig, request_to_end, wait_until};
use crate::still_plan_settings::StillPlanSettingsSource;

/// Экран с настоящим исполнителем настроек (файл во временной папке) и, если дан, настоящим владельцем раздачи.
struct SharingStand {
    source: CameraScreenSource,
    sender: crate::camera_screen_input::ScreenInputSender,
    store: SettingsStore,
    settings_directory: PathBuf,
    now_ms: i64,
}

impl SharingStand {
    fn start(handle: Option<SceneSharingHandle>, store: Option<(SettingsStore, PathBuf)>) -> Self {
        let (store, settings_directory) = store.unwrap_or_else(|| open_file_store("sharing-stand"));
        let render = RecordingRenderControl::new();
        let wiring = SettingsWiring {
            store: store.clone(),
            still_plan: StillPlanSettingsSource::default(),
            flight_recorder: crate::flight_recorder::FlightRecorderLink::unavailable("в тесте журнал не подключён"),
            scene_stream: None,
        };
        let runtime = wiring.runtime_for_screen(Box::new(AbsentEnginePort), render.clone());
        let mut executor = EffectExecutor::new(EffectTargets {
            camera: Box::new(crate::camera_screen_effects::AbsentCameraPort),
            haptics: Arc::new(QuietHaptics),
            commands: Arc::new(QuietCommands),
            render,
            capture: Arc::new(NoCapture),
            shutter_sound: Arc::new(crate::camera_screen_service::SilentShutterSound::default()),
            lens: camera_contract::zoom::LensIntentChannel::new(),
            look: None,
        })
        .with_settings(runtime);
        if let Some(handle) = handle {
            executor = executor.with_scene_sharing(handle);
        }
        let (sender, receiver) = screen_input_channel(16);
        let source = CameraScreenSource::new(ScreenSourceParts {
            look_white_stops: crate::look_white_stops::LookWhiteStopsWatcher::silent(),
            scope_labels: crate::scope_labels::ScopeLabelsWatcher::silent(),
            screen: CameraScreen::new(
                ScreenConfig::default(),
                ui_kit::tokens::UiKitTokens::default(),
                ui_core::time::MotionPreference::Full,
            )
            .expect("экран"),
            input: receiver,
            facts: Box::new(LiveFacts),
            look_facts: None,
            gravity: GravityLink::Unavailable {
                reason: "тест".to_owned(),
            },
            executor,
            board: Arc::new(ScreenBoard::default()),
            report_min_interval: Duration::ZERO,
        });
        let mut stand = Self {
            source,
            sender,
            store,
            settings_directory,
            now_ms: 0,
        };
        stand.frames(2);
        stand
    }

    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.now_ms += 16;
            self.source.produce_frame(&frame_request(self.now_ms)).expect("кадр");
        }
    }

    fn act(&mut self, action: ScreenAction) {
        self.sender.send_action(action);
        self.frames(2);
    }

    fn open_debug_page(&mut self) {
        self.act(ScreenAction::ControlsMenuOpenRequested);
        self.act(ScreenAction::ControlsItemSelected(ToolId::Settings));
        self.act(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
    }

    fn sharing(&self) -> (SceneSharingSwitch, SceneSharingStatusView) {
        let sharing = self.source.screen.state().settings_view().scene_sharing();
        (sharing.switch(), SceneSharingStatusView::of(sharing.view()))
    }

    /// Кадры, пока страница не покажет `Ready` (и не дольше 10 с); возвращает адрес со страницы.
    fn frames_until_address_shown(&mut self) -> String {
        let mut shown = None;
        wait_until("страница показала адрес", || {
            self.frames(1);
            if let (_, SceneSharingStatusView::Ready(address)) = self.sharing() {
                shown = Some(address);
            }
            shown.is_some()
        });
        shown.expect("адрес показан")
    }

    fn badge_is_shown(&self) -> bool {
        self.source.screen.state().settings_view().debug_badge_is_wanted()
    }
}

/// Вид страницы без заимствований (адрес — своя строка).
#[derive(Debug, Clone, PartialEq, Eq)]
enum SceneSharingStatusView {
    Off,
    Starting,
    Ready(String),
    NoNetwork,
    Failed,
}

impl SceneSharingStatusView {
    fn of(view: SceneSharingView<'_>) -> Self {
        match view {
            SceneSharingView::Off => Self::Off,
            SceneSharingView::Starting => Self::Starting,
            SceneSharingView::Ready { address } => Self::Ready(address.to_owned()),
            SceneSharingView::NoNetwork => Self::NoNetwork,
            SceneSharingView::Failed => Self::Failed,
        }
    }
}

fn open_file_store(label: &str) -> (SettingsStore, PathBuf) {
    let directory = std::env::temp_dir().join(format!("fasticamera-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("папка настроек");
    let config = StoreConfig {
        min_write_interval_ms: 0,
        ..StoreConfig::default()
    };
    let store = SettingsStore::open(&directory, &config, LegacyWhiteSource::UnavailableThisRun)
        .expect("конфиг верен")
        .store;
    (store, directory)
}

/// Что лежит в папке настроек: имена файлов и их содержимое.
fn files_in(directory: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(directory)
        .expect("папка читается")
        .flatten()
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap_or_default(),
            )
        })
        .collect();
    files.sort();
    files
}

#[test]
fn a_tap_starts_the_real_server_and_the_address_appears_on_the_page_without_touching_settings() {
    let rig = SharingRig::new("source-tap");
    let mut stand = SharingStand::start(Some(rig.handle.clone()), None);
    let snapshot_before = stand.store.snapshot();
    let files_before = files_in(&stand.settings_directory);
    stand.open_debug_page();
    assert_eq!(stand.sharing(), (SceneSharingSwitch::Off, SceneSharingStatusView::Off));
    assert!(
        !stand.badge_is_shown(),
        "раздача выключена, журнал и сцены тоже: значка нет"
    );

    stand.act(ScreenAction::SceneSharingTapped);
    let shown = stand.frames_until_address_shown();

    let address: std::net::SocketAddr = shown.parse().expect("на странице ip:порт");
    let (head, body) = request_to_end(address, "GET", "/v1/info", None).expect("сервер отвечает по адресу со страницы");
    assert_eq!(head.status, 200);
    assert!(String::from_utf8_lossy(&body).contains("fasticamera-lan-share"));
    assert_eq!(stand.sharing().0, SceneSharingSwitch::On);
    assert!(stand.badge_is_shown(), "пока раздача включена, значок «Debug» виден");
    assert!(
        Arc::ptr_eq(&snapshot_before, &stand.store.snapshot()),
        "тумблер раздачи не менял настройки: снимок тот же"
    );
    assert_eq!(
        files_in(&stand.settings_directory),
        files_before,
        "файлы настроек на диске не менялись"
    );

    stand.act(ScreenAction::SceneSharingTapped);
    assert_eq!(stand.sharing(), (SceneSharingSwitch::Off, SceneSharingStatusView::Off));
    assert!(!stand.badge_is_shown(), "выключили раздачу: значок снова скрыт");
    wait_until("порт закрыт после выключения", || {
        !crate::lan_sharing::test_support::port_accepts_connections(address)
    });
}

#[test]
fn a_launch_pin_turns_the_toggle_on_without_any_tap_on_a_fresh_screen_and_on_a_rebuilt_one() {
    let rig = SharingRig::new("source-pin");
    rig.handle.request(SceneSharingSwitch::On);
    let mut first = SharingStand::start(Some(rig.handle.clone()), None);
    let snapshot_before = first.store.snapshot();
    first.open_debug_page();

    let address = first.frames_until_address_shown();

    assert_eq!(first.sharing().0, SceneSharingSwitch::On, "тумблер включён без нажатия");
    assert!(first.badge_is_shown());
    assert!(
        Arc::ptr_eq(&snapshot_before, &first.store.snapshot()),
        "закреп не менял настройки"
    );

    // Экран переставили при живой раздаче: новый экран не выключен и показывает тот же адрес.
    let mut rebuilt = SharingStand::start(Some(rig.handle.clone()), None);
    rebuilt.open_debug_page();
    assert_eq!(rebuilt.frames_until_address_shown(), address);
    assert_eq!(rebuilt.sharing().0, SceneSharingSwitch::On);
}

#[test]
fn without_an_owner_a_tap_shows_failed_instead_of_starting_forever() {
    let mut stand = SharingStand::start(None, None);
    stand.open_debug_page();

    stand.act(ScreenAction::SceneSharingTapped);
    stand.frames(2);

    assert_eq!(
        stand.sharing(),
        (SceneSharingSwitch::On, SceneSharingStatusView::Failed)
    );
}

#[test]
fn a_busy_port_shows_failed_on_the_page_and_no_wifi_shows_no_network() {
    let mut settings = crate::lan_sharing::test_support::loopback_settings();
    let occupied = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("порт занят тестом");
    settings.server.port = occupied.local_addr().expect("адрес").port();
    let rig = SharingRig::with_settings("source-busy", settings, Some(std::net::Ipv4Addr::LOCALHOST));
    let mut stand = SharingStand::start(Some(rig.handle.clone()), None);
    stand.open_debug_page();

    stand.act(ScreenAction::SceneSharingTapped);
    wait_until("страница показала сбой", || {
        stand.frames(1);
        stand.sharing().1 == SceneSharingStatusView::Failed
    });

    stand.act(ScreenAction::SceneSharingTapped);
    rig.addresses.set(None);
    drop(occupied);
    stand.act(ScreenAction::SceneSharingTapped);
    wait_until("страница показала «нет сети»", || {
        stand.frames(1);
        stand.sharing().1 == SceneSharingStatusView::NoNetwork
    });
    assert_eq!(
        rig.handle.status_snapshot().1,
        SceneSharingStatus::NoNetwork,
        "страница и владелец говорят одно и то же"
    );
}
