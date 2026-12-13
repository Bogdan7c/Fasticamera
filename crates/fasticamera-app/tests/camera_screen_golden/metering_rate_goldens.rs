//! Частота замера автоматики («Metering rate», FR39) на настоящем рендере: строка на странице «Advanced» и подстраница
//! выбора «Every frame … Every 15 frames».
//!
//! Цепочка как в приложении: действия экрана → `CameraScreen` → `DrawList` → `UiRenderer` (Vulkan) → readback; проверки
//! идут по пикселям: строка со значением видна и меняет кадр только внутри своей строки, галочка подстраницы стоит у
//! выбранного периода и переезжает вслед за снимком настроек. Эталоны: `settings_advanced_page`,
//! `settings_metering_rate_page`.

use camera_screen::{ScreenAction, SettingsPage};
use settings_contract::{MeteringOwner, MeteringPeriod, SettingItem};
use ui_draw::icons::IconId;
use ui_kit::tokens::UiKitTokens;

use crate::driver::{HEIGHT_PX, PX_PER_PT, SETTLE_MS, ScreenDriver, WIDTH_PX};
use crate::golden_files::check_golden;
use crate::render_rig::Snapshot;
use crate::settings_page_goldens::{driver_with_page, margin_strip_is_black};
use crate::{focus_yellow, near_black, render, with_rig};

/// Канал, на который два кадра должны отличаться, чтобы пиксель считался изменённым (шум округления рендера ниже).
const CHANGED_PIXEL_THRESHOLD: f32 = 2.0 / 255.0;
/// Сколько жёлтых пикселей считается «галочка видна» в окне 48 × 48 px вокруг её центра.
const MIN_CHECK_YELLOW_PIXELS: usize = 50;

fn period(value: u8) -> MeteringPeriod {
    MeteringPeriod::try_from(value).expect("допустимая частота замера")
}

fn advanced_page(period_value: u8) -> ScreenDriver {
    let mut driver = driver_with_page(|settings| settings.advanced.metering_period = period(period_value));
    driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Advanced));
    driver.run(SETTLE_MS);
    driver
}

fn advanced_page_with_phone_metering() -> ScreenDriver {
    let mut driver = driver_with_page(|settings| settings.advanced.metering = MeteringOwner::Phone);
    driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Advanced));
    driver.run(SETTLE_MS);
    driver
}

fn rate_page(period_value: u8) -> ScreenDriver {
    let mut driver = advanced_page(period_value);
    driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Choice(
        SettingItem::MeteringPeriod,
    )));
    driver.run(SETTLE_MS);
    driver
}

/// Окно 48 × 48 px вокруг центра значка.
fn window_around(center: (f32, f32)) -> (u32, u32, u32, u32) {
    (
        (center.0 - 24.0) as u32,
        (center.1 - 24.0) as u32,
        (center.0 + 24.0) as u32,
        (center.1 + 24.0) as u32,
    )
}

/// Охватывающий прямоугольник пикселей, которыми кадры различаются; `None` — кадры одинаковы.
fn changed_bounds(a: &Snapshot, b: &Snapshot) -> Option<(u32, u32, u32, u32)> {
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    for y in 0..HEIGHT_PX {
        for x in 0..WIDTH_PX {
            let (left, right) = (a.at(x, y), b.at(x, y));
            if (0..3).any(|channel| (left[channel] - right[channel]).abs() > CHANGED_PIXEL_THRESHOLD) {
                bounds = Some(match bounds {
                    None => (x, y, x + 1, y + 1),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
                });
            }
        }
    }
    bounds
}

#[test]
fn the_advanced_page_shows_the_metering_rate_and_changes_only_inside_its_row() {
    with_rig(|rig| {
        let every_fourth = advanced_page(4);
        let every_fourth_shot = render(rig, &every_fourth);
        let every_frame = advanced_page(1);
        let every_frame_shot = render(rig, &every_frame);

        assert!(margin_strip_is_black(&every_fourth_shot), "страница непрозрачна");
        let (x0, y0, x1, y1) = changed_bounds(&every_fourth_shot, &every_frame_shot)
            .expect("значение «Every frame» вместо «Every 4 frames» меняет кадр");
        let row_height_px = UiKitTokens::default().list.row_height_pt as f32 * PX_PER_PT;
        assert!(
            (y1 - y0) as f32 <= row_height_px,
            "различие умещается в одну строку списка: {x0},{y0}..{x1},{y1} при строке {row_height_px} px"
        );
        assert!(
            x0 > WIDTH_PX / 3,
            "значение стоит справа, подпись строки слева не тронута: {x0},{y0}..{x1},{y1}"
        );
        check_golden("settings_advanced_page", &every_fourth_shot);
    });
}

#[test]
fn the_advanced_page_has_no_rate_row_while_the_phones_metering_is_chosen() {
    with_rig(|rig| {
        let ours_shot = render(rig, &advanced_page(4));
        let phone_shot = render(rig, &advanced_page_with_phone_metering());
        // Значение «Ours» → «Phone» меняет и строку владельца замера, поэтому различие начинается с неё; главное —
        // ниже страница короче на целую группу: у «Ours» занят низ, у «Phone» он уже пуст.
        let (_, y0, _, y1) = changed_bounds(&ours_shot, &phone_shot).expect("страницы различаются");
        let row_height_px = UiKitTokens::default().list.row_height_pt as f32 * PX_PER_PT;
        assert!(y0 < y1, "различие есть");
        assert!(
            (y1 - y0) as f32 > row_height_px,
            "различие шире одной строки: группа частоты исчезла и нижние группы поднялись"
        );
        // Низ страницы «Phone» (там, где у «Ours» стоит «Photo folder» и его сноска) пуст: чистый чёрный фон.
        let bottom = (0, y1.saturating_sub(2), WIDTH_PX, HEIGHT_PX);
        assert_eq!(
            phone_shot.count_in(bottom, |pixel| !near_black(pixel)),
            0,
            "под последней группой пусто"
        );
    });
}

#[test]
fn the_rate_page_marks_the_current_period_and_the_mark_follows_the_snapshot() {
    with_rig(|rig| {
        let default_driver = rate_page(4);
        let default_shot = render(rig, &default_driver);
        assert!(margin_strip_is_black(&default_shot), "подстраница непрозрачна");
        let default_check = default_driver
            .icon_center_px(IconId::Check)
            .expect("галочка у «Every 4 frames»");
        assert!(
            default_shot.count_in(window_around(default_check), focus_yellow) >= MIN_CHECK_YELLOW_PIXELS,
            "галочка нарисована жёлтым акцентом"
        );

        let row_height_px = UiKitTokens::default().list.row_height_pt as f32 * PX_PER_PT;
        let first = rate_page(1);
        let first_shot = render(rig, &first);
        let first_check = first.icon_center_px(IconId::Check).expect("галочка у «Every frame»");
        assert!(
            (default_check.1 - first_check.1 - 3.0 * row_height_px).abs() < 4.0,
            "«Every 4 frames» на три строки ниже «Every frame»: {first_check:?} → {default_check:?}"
        );
        assert!(first_shot.count_in(window_around(first_check), focus_yellow) >= MIN_CHECK_YELLOW_PIXELS);
        assert_eq!(
            first_shot.count_in(window_around(default_check), focus_yellow),
            0,
            "на прежнем месте галочки больше нет"
        );

        // Последняя строка списка тоже видна на экране вместе с галочкой: 15 вариантов умещаются без прокрутки.
        let last = rate_page(15);
        let last_shot = render(rig, &last);
        let last_check = last.icon_center_px(IconId::Check).expect("галочка у «Every 15 frames»");
        assert!(
            (last_check.1 - first_check.1 - 14.0 * row_height_px).abs() < 6.0,
            "15 строк идут подряд: {first_check:?} → {last_check:?}"
        );
        assert!(last_shot.count_in(window_around(last_check), focus_yellow) >= MIN_CHECK_YELLOW_PIXELS);
        check_golden("settings_metering_rate_page", &default_shot);
    });
}
