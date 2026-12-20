//! Пауза превью ради раздачи сцен (FR106) на настоящем рендере: в видоискателе по центру «Preview paused» и вторая
//! строка «Sharing scenes», затвор выглядит недоступным; под страницей настроек вид кадра не меняется.
//!
//! Экран паузой сам не управляет: он знает два факта от приложения (раздача включена, тумблер «Pause Preview»
//! включён) и по ним решает, что показать. Поэтому драйвер сообщает эти же факты, как их сообщило бы приложение.

use camera_screen::{SceneSharingSwitch, ScreenAction, SettingsPage};
use settings_contract::PausePreviewSwitch;

use crate::driver::{SETTLE_MS, ScreenDriver};
use crate::golden_files::check_golden;
use crate::settings_page_goldens::{driver_with_page, yellow_switch_centers_px};
use crate::{UNAVAILABLE_NOTICE_WINDOW, near_white, render, shutter_px, states, with_rig};

/// Экран, у которого раздача сцен включена и тумблер «Pause Preview» включён: камера стоит на паузе ради раздачи.
fn paused_for_sharing() -> ScreenDriver {
    let mut driver = states::rest();
    driver.act(ScreenAction::SceneSharingSwitchRestored(SceneSharingSwitch::On));
    driver.act(ScreenAction::PausePreviewFactChanged(PausePreviewSwitch::On));
    driver.run(SETTLE_MS);
    driver
}

#[test]
fn preview_paused_for_sharing() {
    with_rig(|rig| {
        let rest = render(rig, &states::rest());
        let driver = paused_for_sharing();
        let snapshot = render(rig, &driver);
        assert!(driver.screen().state().is_preview_paused_for_sharing());
        // Затвор недоступен: серый диск вместо белого, как при «камера недоступна».
        let (sx, sy) = shutter_px(&driver);
        assert!(near_white(rest.at(sx, sy)));
        let luma = snapshot.luma(sx, sy);
        assert!((0.2..0.7).contains(&luma), "диск затвора серый, не белый: {luma}");
        // Две строки надписи по центру кадра (окно шире однострочного: вторая строка ниже первой).
        let notice = snapshot.mean_difference_in(&rest, PAUSED_NOTICE_WINDOW);
        assert!(notice > 0.01, "текст-уведомление: {notice}");
        check_golden("preview_paused_for_sharing", &snapshot);
    });
}

#[test]
fn the_notice_does_not_appear_when_sharing_is_on_but_the_pause_toggle_is_off() {
    with_rig(|rig| {
        let rest = render(rig, &states::rest());
        let mut driver = paused_for_sharing();
        driver.act(ScreenAction::PausePreviewFactChanged(PausePreviewSwitch::Off));
        driver.run(SETTLE_MS);
        let snapshot = render(rig, &driver);
        assert!(!driver.screen().state().is_preview_paused_for_sharing());
        let notice = snapshot.mean_difference_in(&rest, PAUSED_NOTICE_WINDOW);
        assert!(notice < 0.001, "тумблер выключен: кадр как в покое, разница {notice}");
    });
}

/// Окно двух строк надписи в центре кадра 4:3: от верха первой строки до низа второй (центр блока совпадает с
/// центром однострочной надписи `UNAVAILABLE_NOTICE_WINDOW`).
const PAUSED_NOTICE_WINDOW: crate::Window = (
    UNAVAILABLE_NOTICE_WINDOW.0,
    UNAVAILABLE_NOTICE_WINDOW.1 - 40,
    UNAVAILABLE_NOTICE_WINDOW.2,
    UNAVAILABLE_NOTICE_WINDOW.3 + 40,
);

/// Страница `Debug` с настройками из `edit`.
fn debug_page(edit: impl FnOnce(&mut settings_contract::AppSettings)) -> ScreenDriver {
    let mut driver = driver_with_page(edit);
    driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
    driver.run(SETTLE_MS);
    driver
}

#[test]
fn the_debug_page_shows_the_pause_preview_row_on_by_default_and_off_when_switched_off() {
    with_rig(|rig| {
        // Умолчание — «включено»: единственный жёлтый переключатель страницы с настройками по умолчанию.
        let default_page = debug_page(|_| {});
        let default_shot = render(rig, &default_page);
        let switches = yellow_switch_centers_px(&default_page);
        assert_eq!(switches.len(), 1, "по умолчанию «Pause Preview» включён: {switches:?}");

        let off_page = debug_page(|settings| settings.debug.pause_preview = PausePreviewSwitch::Off);
        assert_eq!(
            yellow_switch_centers_px(&off_page).len(),
            0,
            "выключенный тумблер — жёлтых переключателей нет"
        );
        // Выключение меняет страницу: кадры различаются (строка действительно нарисована).
        let off_shot = render(rig, &off_page);
        assert!(
            default_shot.mean_difference_in(&off_shot, (0, 0, crate::driver::WIDTH_PX, crate::driver::HEIGHT_PX)) > 0.0
        );
        check_golden("settings_debug_page_pause_preview_on", &default_shot);
    });
}
