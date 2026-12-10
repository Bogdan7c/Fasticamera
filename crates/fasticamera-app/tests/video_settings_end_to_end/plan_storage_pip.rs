//! Место сохранения (`DCIM` / папка / `USB OTG`) и `Dual-Cam` (форма окошка, пара кадров): страница настроек и
//! кнопка верхней панели → цель записи кодера и взвод видеопути.

use camera_screen::settings_page::SafPickerTarget;
use camera_screen::{ScreenAction, SettingsPage, VideoAlert};
use fasticamera::camera_screen_source::ShutterActivity;
use render_loop::viewfinder::DualCamArm;
use settings_contract::{DualCamToggle, SettingChange, SettingItem};
use shell_contract::saf_storage::{SafPickOutcome, SafPickResult};
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{PipAspectRatio, StorageDestination};

use super::stand::{Stand, StandConfig};

const SHAPE_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoDualCamPipAspect);

const CUSTOM_FOLDER_URI: &str = "content://com.android.externalstorage.documents/tree/primary%3AMovies%2FFasti";
const USB_TREE_URI: &str = "content://com.android.externalstorage.documents/tree/4E21-0000%3ADCIM";
/// Каталог MediaStore, куда пишет `DCIM`-вариант.
const DCIM_RELATIVE_PATH: &str = "DCIM/Camera";
/// Частота файла Dual-Cam при 4K60 в настройках: пара «задняя + фронтальная» держит только 24/30 к/с.
const DUAL_CAM_PAIRED_FPS: u32 = 30;

/// Выбор места сохранения «Папка…»/«USB OTG» на подстранице: тап по строке → системный пикер → ответ платформы.
fn pick_storage(stand: &mut Stand, target: SafPickerTarget, tree_uri: &str, is_removable_usb: bool) {
    stand.open_subpage(SettingsPage::Video, SettingsPage::VideoStorageDestination);
    stand.send(ScreenAction::SafPickerRequested(target));
    let request = stand
        .saf_shell
        .requests
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("страница попросила системный пикер");
    stand.saf_broker.deliver_platform_result(SafPickResult {
        id: request.id,
        outcome: SafPickOutcome::Selected {
            tree_uri: tree_uri.to_owned(),
            label: "SanDisk".to_owned(),
            is_removable_usb,
        },
    });
    stand.ui_frames(4);
}

#[test]
fn default_storage_writes_to_dcim_camera_and_the_custom_folder_and_usb_choices_change_the_target() {
    let mut stand = Stand::start_with(StandConfig {
        usb_connected: true,
        ..StandConfig::default()
    });
    stand.enter_video_mode();

    let dcim = stand.record_clip();
    assert!(
        matches!(&dcim.spec.target, VideoOutputTarget::MediaStore { relative_path, display_name, mime_type }
            if relative_path == DCIM_RELATIVE_PATH && display_name.ends_with(".mp4") && mime_type == "video/mp4"),
        "{:?}",
        dcim.spec.target
    );

    let folder = stand.change_settings_and_record(|s| {
        pick_storage(s, SafPickerTarget::CustomFolder, CUSTOM_FOLDER_URI, false);
    });
    assert!(
        matches!(&folder.spec.target, VideoOutputTarget::SafTree { tree_uri, is_removable_usb: false, .. }
            if tree_uri == CUSTOM_FOLDER_URI),
        "{:?}",
        folder.spec.target
    );

    let usb = stand.change_settings_and_record(|s| pick_storage(s, SafPickerTarget::UsbOtg, USB_TREE_URI, true));
    assert!(
        matches!(&usb.spec.target, VideoOutputTarget::SafTree { tree_uri, is_removable_usb: true, .. }
            if tree_uri == USB_TREE_URI),
        "{:?}",
        usb.spec.target
    );

    // Возврат на `DCIM/Camera` — обычная строка страницы с галочкой.
    let back = stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, SettingsPage::VideoStorageDestination);
        s.choose(
            SettingsPage::VideoStorageDestination,
            SettingChange::VideoStorageDestination(StorageDestination::DefaultMediaStore),
        );
    });
    assert!(
        matches!(back.spec.target, VideoOutputTarget::MediaStore { .. }),
        "{:?}",
        back.spec.target
    );
}

#[test]
fn start_on_a_missing_usb_drive_is_refused_with_the_usb_banner_and_touches_neither_encoder_nor_camera() {
    let mut stand = Stand::start(); // USB не подключён
    stand.enter_video_mode();
    stand.change_settings(|s| pick_storage(s, SafPickerTarget::UsbOtg, USB_TREE_URI, true));
    assert!(matches!(
        stand.store.snapshot().settings.video.storage,
        StorageDestination::UsbOtgSaf(_)
    ));
    let opens_before = stand.platform.opened_specs().len();
    let attaches_before = stand
        .render
        .video_command_count(render_loop::viewfinder::VideoProbeCommandKind::AttachEncoder);

    stand.tap_shutter();
    stand.pump_until("плашка про USB", |s| {
        matches!(s.banner(), Some((_, VideoAlert::UsbStorageMissing)))
    });
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
    assert_eq!(stand.platform.opened_specs().len(), opens_before, "кодер не открывался");
    assert_eq!(
        stand
            .render
            .video_command_count(render_loop::viewfinder::VideoProbeCommandKind::AttachEncoder),
        attaches_before,
        "рендеру кодер не отдавали"
    );
    assert!(
        !stand.platform.events().iter().any(|event| event == "sound:video_start"),
        "звук старта не играл: {:?}",
        stand.platform.events()
    );

    // Флешку вставили — тот же тап теперь пишет на USB.
    stand.saf_shell.set_usb_connected(true);
    stand.pump_until("экран узнал, что флешка подключена", |s| {
        !s.report().state.video_storage_unavailable
    });
    let clip = stand.record_clip();
    assert!(matches!(
        clip.spec.target,
        VideoOutputTarget::SafTree {
            is_removable_usb: true,
            ..
        }
    ));
}

#[test]
fn dual_cam_button_and_pip_shape_reach_the_armed_path_and_pair_the_file_rate() {
    let mut stand = Stand::start();
    stand.enter_video_mode();
    let single = stand.record_clip();
    assert_eq!(single.armed.dual_cam, DualCamArm::Off);
    assert_eq!(single.spec.fps, 60, "без Dual-Cam файл идёт на 60 к/с");

    // Форма окошка выбирается на странице, включение — кнопкой верхней панели VIDEO (настоящее действие экрана).
    stand.change_settings(|s| {
        s.open_subpage(SettingsPage::Video, SHAPE_PAGE);
        s.choose(
            SHAPE_PAGE,
            SettingChange::VideoDualCamPipAspect(PipAspectRatio::Card3x4),
        );
    });
    stand.send(ScreenAction::DualCamToggled(DualCamToggle::On));
    let card = stand.record_clip();
    let DualCamArm::RearPlusFront(config) = card.armed.dual_cam else {
        panic!("Dual-Cam не взведён: {:?}", card.armed.dual_cam);
    };
    assert!(config.enabled);
    assert_eq!(config.pip.aspect, PipAspectRatio::Card3x4);
    assert_eq!(card.spec.fps, DUAL_CAM_PAIRED_FPS, "пара камер пишется на 24/30 к/с");
    assert_eq!(card.armed.fps.as_u32(), DUAL_CAM_PAIRED_FPS);

    let match_frame = stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, SHAPE_PAGE);
        s.choose(
            SHAPE_PAGE,
            SettingChange::VideoDualCamPipAspect(PipAspectRatio::MatchFrame),
        );
    });
    assert!(
        matches!(match_frame.armed.dual_cam, DualCamArm::RearPlusFront(_)),
        "Dual-Cam остался взведённым: {:?}",
        match_frame.armed.dual_cam
    );
    // Форму окошка меняет ЖИВАЯ команда рендеру (перевзвод ради неё не нужен): последняя команда несёт новую форму.
    let live = stand
        .render
        .dual_cam_configs
        .lock()
        .unwrap()
        .last()
        .copied()
        .expect("рендер получил SetDualCam");
    assert!(live.enabled);
    assert_eq!(live.pip.aspect, PipAspectRatio::MatchFrame);

    // Выключили — взвод снова одиночный, частота вернулась.
    stand.send(ScreenAction::DualCamToggled(DualCamToggle::Off));
    let off = stand.record_clip();
    assert_eq!(off.armed.dual_cam, DualCamArm::Off);
    assert_eq!(off.spec.fps, 60);
}
