//! Страница настроек на настоящем рендере (16, решения 354–357): непрозрачность, акцент `focus_yellow` у включённого
//! переключателя и у галочки выбранного варианта.
//!
//! Цепочка как в приложении: действия экрана → `CameraScreen` → `DrawList` → `UiRenderer` (Vulkan) поверх фиксированного
//! «фото» → readback. Все проверки — по пикселям кадра (не по списку рисования): страница не просто построена, а
//! видна. PNG для глаз пишутся только при `FASTICAMERA_16_GOLDEN_OUT=<каталог>`; по умолчанию файлов нет.

use std::path::PathBuf;

use camera_screen::tools::ToolId;
use camera_screen::{ScreenAction, SettingsPage};
use settings_contract::{AppSettings, FlickerProtection, Haptics, SettingItem, SettingsGeneration, SettingsSnapshot};
use ui_core::geometry::Point;
use ui_draw::draw_list::DrawItem;
use ui_draw::icons::IconId;
use ui_draw::shape::ShapeGeometry;
use ui_kit::tokens::UiKitTokens;

use crate::driver::{HEIGHT_PX, PX_PER_PT, ScreenDriver, WIDTH_PX};
use crate::golden_files::save_png;
use crate::render_rig::Snapshot;
use crate::{focus_yellow, near_black, render, with_rig};

const OUT_ENV: &str = "FASTICAMERA_16_GOLDEN_OUT";

/// Сколько жёлтых пикселей считается «акцент виден» в окне переключателя или галочки.
const MIN_ACCENT_PIXELS: usize = 150;
/// Ширина полосы слева от карточек, где при непрозрачной странице обязана быть чистая чёрная подложка (px):
/// боковое поле списка — 16 pt, берём меньше.
const MARGIN_STRIP_PX: u32 = 20;

pub(crate) fn snapshot_of(edit: impl FnOnce(&mut AppSettings)) -> ScreenAction {
    let mut settings = AppSettings::default();
    edit(&mut settings);
    ScreenAction::SettingsFactsChanged(std::sync::Arc::new(SettingsSnapshot {
        generation: SettingsGeneration::INITIAL.next(),
        settings,
        persistence: settings_contract::PersistenceState::Saved,
        warnings: Vec::new(),
    }))
}

/// Экран с открытой главной страницей настроек (тем же действием, каким её открывает пункт шторки).
pub(crate) fn driver_with_page(edit: impl FnOnce(&mut AppSettings)) -> ScreenDriver {
    let mut driver = ScreenDriver::new();
    driver.act(ScreenAction::ControlsMenuOpenRequested);
    driver.run(700);
    driver.act(ScreenAction::ControlsItemSelected(ToolId::Settings));
    driver.act(snapshot_of(edit));
    driver.run(300);
    driver
}

/// Листает страницу пальцем до конца: нижние группы («Feedback») на первый экран не помещаются.
fn scroll_to_bottom(driver: &mut ScreenDriver) {
    for _ in 0..3 {
        driver.drag(Point::new(220.0, 800.0), Point::new(220.0, 40.0));
    }
    driver.run(3_000);
}

fn save_if_asked(name: &str, snapshot: &Snapshot) {
    if let Ok(directory) = std::env::var(OUT_ENV) {
        save_png(&PathBuf::from(directory), name, snapshot);
    }
}

/// Чёрная подложка на боковом поле: ни пикселя кадра камеры, ни карточки (карточки начинаются дальше поля).
pub(crate) fn margin_strip_is_black(snapshot: &Snapshot) -> bool {
    let (top, bottom) = (HEIGHT_PX / 8, HEIGHT_PX - HEIGHT_PX / 8);
    snapshot.count_in((0, top, MARGIN_STRIP_PX, bottom), |pixel| !near_black(pixel)) == 0
}

/// Центры жёлтых «пилюль» включённых переключателей (капсулы цвета акцента), px.
pub(crate) fn yellow_switch_centers_px(driver: &ScreenDriver) -> Vec<(f32, f32)> {
    let accent = UiKitTokens::default().colors.focus_yellow;
    driver
        .list()
        .leaf_items()
        .filter_map(|item| match item {
            DrawItem::Shape(shape) if matches!(shape.geometry, ShapeGeometry::Capsule { .. }) => {
                let colour = shape.fill;
                // Дорожка включённого переключателя перекрашена в акцент целиком (прогресс ползунка = 1).
                ((colour.r - accent.r).abs() < 0.02
                    && (colour.g - accent.g).abs() < 0.02
                    && (colour.b - accent.b).abs() < 0.02)
                    .then_some((shape.transform.tx, shape.transform.ty))
            }
            _ => None,
        })
        .collect()
}

fn window_around(center: (f32, f32), half_px: f32) -> (u32, u32, u32, u32) {
    (
        (center.0 - half_px).max(0.0) as u32,
        (center.1 - half_px).max(0.0) as u32,
        ((center.0 + half_px) as u32).min(WIDTH_PX),
        ((center.1 + half_px) as u32).min(HEIGHT_PX),
    )
}

#[test]
fn the_main_page_is_opaque_and_the_haptics_switch_shows_the_accent_when_on() {
    with_rig(|rig| {
        let mut on = driver_with_page(|settings| settings.feedback.haptics = Haptics::On);
        scroll_to_bottom(&mut on);
        let on_snapshot = render(rig, &on);
        save_if_asked("settings-main-haptics-on", &on_snapshot);

        assert!(
            margin_strip_is_black(&on_snapshot),
            "под страницей виден кадр камеры или другая картинка"
        );
        let on_switches = yellow_switch_centers_px(&on);
        let mut off = driver_with_page(|settings| settings.feedback.haptics = Haptics::Off);
        scroll_to_bottom(&mut off);
        let off_snapshot = render(rig, &off);
        save_if_asked("settings-main-haptics-off", &off_snapshot);
        let off_switches = yellow_switch_centers_px(&off);

        assert_eq!(
            off_switches.len() + 1,
            on_switches.len(),
            "выключение «Haptics» должно убрать ровно один жёлтый переключатель: on={on_switches:?}, off={off_switches:?}"
        );
        // Находим именно тот жёлтый переключатель («Haptics»), который исчез при Haptics::Off
        // (под ним остаётся включённый по умолчанию переключатель совмещения картинок).
        let haptics = on_switches
            .iter()
            .copied()
            .find(|&(cx, cy)| {
                off_switches
                    .iter()
                    .all(|&(ox, oy)| (ox - cx).abs() > 10.0 || (oy - cy).abs() > 10.0)
            })
            .expect("у включённого «Haptics» есть жёлтая дорожка");
        let window = window_around(haptics, 22.0);
        assert!(
            on_snapshot.count_in(window, focus_yellow) >= MIN_ACCENT_PIXELS,
            "жёлтый акцент включённого переключателя виден в пикселях: {} шт.",
            on_snapshot.count_in(window, focus_yellow)
        );
        assert_eq!(
            off_snapshot.count_in(window, focus_yellow),
            0,
            "на месте дорожки при выключенном «Haptics» жёлтого нет"
        );
    });
}

#[test]
fn the_top_of_the_main_page_shows_the_title_and_hides_the_camera() {
    with_rig(|rig| {
        let driver = driver_with_page(|_| {});
        let snapshot = render(rig, &driver);
        save_if_asked("settings-main-top", &snapshot);

        assert!(margin_strip_is_black(&snapshot), "страница непрозрачна");
        // Жёлтая «‹ Camera» шапки: акцент есть в левой части полосы шапки.
        let header_window = (0, 0, WIDTH_PX / 3, HEIGHT_PX / 10);
        assert!(
            snapshot.count_in(header_window, focus_yellow) > 50,
            "кнопка «назад» шапки нарисована акцентом"
        );
        // Заголовок по центру шапки: светлые пиксели текста в центре полосы.
        let title_window = (WIDTH_PX / 2 - 100, 0, WIDTH_PX / 2 + 100, HEIGHT_PX / 10);
        assert!(
            snapshot.count_in(title_window, |pixel| pixel.iter().all(|channel| *channel > 0.6)) > 50,
            "заголовок «Settings» виден по центру"
        );
        assert_eq!(
            driver.screen().state().settings_view().route().current(),
            Some(SettingsPage::Main)
        );
    });
}

#[test]
fn the_flicker_subpage_marks_the_current_option_with_an_accent_checkmark() {
    with_rig(|rig| {
        let mut off = driver_with_page(|settings| settings.exposure.flicker = FlickerProtection::Off);
        off.act(ScreenAction::SettingsPagePushed(SettingsPage::Choice(
            SettingItem::Flicker,
        )));
        off.run(300);
        let off_snapshot = render(rig, &off);
        save_if_asked("settings-flicker-off", &off_snapshot);
        let off_check = off
            .icon_center_px(IconId::Check)
            .expect("галочка у выбранного варианта");
        assert!(margin_strip_is_black(&off_snapshot), "подстраница непрозрачна");
        assert!(
            off_snapshot.count_in(window_around(off_check, 24.0), focus_yellow) >= MIN_ACCENT_PIXELS / 3,
            "галочка нарисована жёлтым акцентом"
        );

        let mut mains = driver_with_page(|settings| settings.exposure.flicker = FlickerProtection::Mains50Hz);
        mains.act(ScreenAction::SettingsPagePushed(SettingsPage::Choice(
            SettingItem::Flicker,
        )));
        mains.run(300);
        let mains_snapshot = render(rig, &mains);
        save_if_asked("settings-flicker-50hz", &mains_snapshot);
        let mains_check = mains
            .icon_center_px(IconId::Check)
            .expect("галочка у выбранного варианта");

        let row_height_px = UiKitTokens::default().list.row_height_pt as f32 * PX_PER_PT;
        assert!(
            (mains_check.1 - off_check.1 - row_height_px).abs() < 3.0,
            "галочка переехала на строку ниже вслед за снимком: {off_check:?} → {mains_check:?}"
        );
        assert!(
            mains_snapshot.count_in(window_around(mains_check, 24.0), focus_yellow) >= MIN_ACCENT_PIXELS / 3,
            "и там тоже жёлтая"
        );
        assert_eq!(
            mains_snapshot.count_in(window_around(off_check, 20.0), focus_yellow),
            0,
            "на прежнем месте галочки больше нет"
        );
    });
}
