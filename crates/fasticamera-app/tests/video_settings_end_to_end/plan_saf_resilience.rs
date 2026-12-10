//! Живучесть выбора каталога через системный SAF-пикер на настоящем пути «страница → экран → исполнитель → брокер →
//! платформа»: ответ не теряется за переполненной очередью экрана, право прежнего каталога отпускается, быстрый
//! ответ платформы не обгоняет номер запроса.

use camera_screen::settings_page::SafPickerTarget;
use camera_screen::{ScreenAction, SettingsPage};
use settings_contract::{SettingChange, SettingItem};
use shell_contract::commands::CommandOutcome;
use shell_contract::saf_storage::{SafPickOutcome, SafPickResult};
use video_contract::{StorageDestination, UriRef};

use super::stand::Stand;

const FOLDER_URI: &str = "content://com.android.externalstorage.documents/tree/primary%3AMovies%2FFasti";
const OTHER_FOLDER_URI: &str = "content://com.android.externalstorage.documents/tree/primary%3AClips";
const USB_TREE_URI: &str = "content://com.android.externalstorage.documents/tree/4E21-0000%3ADCIM";
const STORAGE_PAGE: SettingsPage = SettingsPage::VideoStorageDestination;

fn selected(
    id: shell_contract::saf_storage::SafPickRequestId,
    tree_uri: &str,
    is_removable_usb: bool,
) -> SafPickResult {
    SafPickResult {
        id,
        outcome: SafPickOutcome::Selected {
            tree_uri: tree_uri.to_owned(),
            label: "SanDisk".to_owned(),
            is_removable_usb,
        },
    }
}

fn storage_of(stand: &Stand) -> StorageDestination {
    stand.store.snapshot().settings.video.storage.clone()
}

fn custom_folder(uri: &str) -> StorageDestination {
    StorageDestination::CustomSafFolder(UriRef::try_from(uri.to_owned()).expect("адрес годится"))
}

/// Тап по «Choose …» → пикер открыт: возвращает номер запроса, на который платформа ответит.
fn open_picker(stand: &mut Stand, target: SafPickerTarget) -> shell_contract::saf_storage::SafPickRequestId {
    stand.send(ScreenAction::SafPickerRequested(target));
    stand
        .saf_shell
        .requests
        .lock()
        .unwrap()
        .last()
        .map(|request| request.id)
        .expect("страница попросила системный пикер")
}

/// Полный выбор каталога: тап, ответ платформы, кадры.
fn pick_storage(stand: &mut Stand, target: SafPickerTarget, tree_uri: &str, is_removable_usb: bool) {
    let id = open_picker(stand, target);
    stand
        .saf_broker
        .deliver_platform_result(selected(id, tree_uri, is_removable_usb));
    stand.ui_frames(4);
}

fn choose_dcim(stand: &mut Stand) {
    stand.choose(
        STORAGE_PAGE,
        SettingChange::VideoStorageDestination(StorageDestination::DefaultMediaStore),
    );
    stand.ui_frames(4);
}

/// Ответ пикера, пришедший, пока очередь входа экрана забита, не пропадает: брокер паркует его, а когда очередь
/// освободилась и приёмник принял повтор, экран применяет выбор и снова готов открывать пикер.
#[test]
fn a_picker_answer_that_found_the_screen_queue_full_is_parked_and_applied_after_the_redelivery() {
    let mut stand = Stand::start();
    stand.open_video_settings();
    stand.open_subpage(SettingsPage::Video, STORAGE_PAGE);
    let id = open_picker(&mut stand, SafPickerTarget::CustomFolder);

    // Экран занят: его очередь входа полна, кадры не идут.
    assert!(stand.fill_screen_input_queue() > 0);
    let delivery = stand
        .saf_broker
        .deliver_platform_result(selected(id, FOLDER_URI, false));
    assert_eq!(delivery, fasticamera::saf_picker_broker::SafResultDelivery::Parked);
    assert_eq!(
        stand.saf_broker.in_flight_request(),
        None,
        "запрос закрыт ответом платформы"
    );

    // Экран прочитал очередь: припаркованного ответа в ней нет, выбор ещё не применён, страница по-прежнему ждёт.
    stand.ui_frames(2);
    assert_eq!(storage_of(&stand), StorageDestination::DefaultMediaStore);
    let requests_before = stand.saf_shell.requests.lock().unwrap().len();
    stand.send(ScreenAction::SafPickerRequested(SafPickerTarget::UsbOtg));
    assert_eq!(
        stand.saf_shell.requests.lock().unwrap().len(),
        requests_before,
        "пока экран ждёт ответа, второй пикер не открывается"
    );

    // Такт маршрутизатора (`redeliver_parked`): ответ дошёл, место записи стало выбранной папкой.
    assert_eq!(stand.saf_broker.redeliver_parked(), 1);
    stand.ui_frames(4);
    assert_eq!(storage_of(&stand), custom_folder(FOLDER_URI));
    // Страница вышла из ожидания: новый пикер открывается.
    stand.send(ScreenAction::SafPickerRequested(SafPickerTarget::UsbOtg));
    assert_eq!(stand.saf_shell.requests.lock().unwrap().len(), requests_before + 1);
}

/// Выбор первой папки право никакого каталога не отпускает; уход на `DCIM` и на другую папку отпускает прежнюю.
#[test]
fn leaving_a_picked_folder_releases_exactly_its_grant() {
    let mut stand = Stand::start();
    stand.open_video_settings();
    stand.open_subpage(SettingsPage::Video, STORAGE_PAGE);

    pick_storage(&mut stand, SafPickerTarget::CustomFolder, FOLDER_URI, false);
    assert_eq!(storage_of(&stand), custom_folder(FOLDER_URI));
    assert!(
        stand.saf_shell.released_trees().is_empty(),
        "первая папка: прежнего права нет"
    );

    pick_storage(&mut stand, SafPickerTarget::CustomFolder, OTHER_FOLDER_URI, false);
    assert_eq!(stand.saf_shell.released_trees(), vec![FOLDER_URI.to_owned()]);

    choose_dcim(&mut stand);
    assert_eq!(
        stand.saf_shell.released_trees(),
        vec![FOLDER_URI.to_owned(), OTHER_FOLDER_URI.to_owned()]
    );
}

/// Каталог, выбранный как USB, но оказавшийся несъёмным, не принят — и право, которое платформа успела взять,
/// отпускается; рабочее место записи остаётся прежним.
#[test]
fn a_tree_picked_for_usb_but_not_removable_is_refused_and_its_grant_released() {
    let mut stand = Stand::start();
    stand.open_video_settings();
    stand.open_subpage(SettingsPage::Video, STORAGE_PAGE);

    pick_storage(&mut stand, SafPickerTarget::UsbOtg, USB_TREE_URI, false);

    assert_eq!(storage_of(&stand), StorageDestination::DefaultMediaStore);
    assert_eq!(stand.saf_shell.released_trees(), vec![USB_TREE_URI.to_owned()]);
}

/// Очередь платформы занята — просьба не теряется: она повторяется со следующим эффектом экрана и право отпускается.
#[test]
fn a_release_refused_by_a_busy_platform_queue_is_retried_with_the_next_effect() {
    let mut stand = Stand::start();
    stand.open_video_settings();
    stand.open_subpage(SettingsPage::Video, STORAGE_PAGE);
    pick_storage(&mut stand, SafPickerTarget::CustomFolder, FOLDER_URI, false);

    stand.saf_shell.set_release_outcome(CommandOutcome::Backpressure);
    choose_dcim(&mut stand);
    assert!(
        stand.saf_shell.released_trees().is_empty(),
        "платформа просьбу не приняла"
    );

    stand.saf_shell.set_release_outcome(CommandOutcome::Queued);
    // Любое следующее намерение экрана доходит до исполнителя, и повтор уходит первым.
    stand.choose(
        STORAGE_PAGE,
        SettingChange::VideoStorageDestination(StorageDestination::DefaultMediaStore),
    );
    stand.back();
    stand.open_subpage(SettingsPage::Video, SettingsPage::Choice(SettingItem::VideoCodec));
    stand.choose(
        SettingsPage::Choice(SettingItem::VideoCodec),
        SettingChange::VideoCodec(video_contract::VideoCodec::H264),
    );
    stand.ui_frames(4);

    assert_eq!(stand.saf_shell.released_trees(), vec![FOLDER_URI.to_owned()]);
}

/// Ответ платформы, пришедший ПРЯМО ВНУТРИ вызова пикера, не обгоняет номер запроса: экран узнаёт номер раньше, чем
/// читает ответ, и применяет выбор. (Источник кадра применяет обратные действия исполнителя сразу после `execute`,
/// а вход канала читает только в начале следующего кадра.)
#[test]
fn an_answer_given_inside_the_picker_call_is_applied_after_the_request_number() {
    let mut stand = Stand::start();
    stand.open_video_settings();
    stand.open_subpage(SettingsPage::Video, STORAGE_PAGE);
    let injector = stand.input_injector();
    stand.saf_shell.reply_inside_request(move |request| {
        injector.inject(ScreenAction::SafDirectoryPicked(selected(
            request.id, FOLDER_URI, false,
        )));
    });

    stand.send(ScreenAction::SafPickerRequested(SafPickerTarget::CustomFolder));
    stand.ui_frames(2);

    assert_eq!(storage_of(&stand), custom_folder(FOLDER_URI));
}
