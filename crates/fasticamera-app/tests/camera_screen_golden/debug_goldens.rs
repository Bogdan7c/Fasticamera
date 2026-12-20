//! Раздел «Debug» на настоящем рендере (план `flight-recorder`, FR16–FR19): значок «Debug» над кадром камеры и
//! страница `Debug` в настройках.
//!
//! Что доказывается по пикселям, а не по списку рисования:
//! * включение журнала меняет кадр только внутри небольшой пилюли в верхней служебной зоне — под полосой системы,
//!   по центру, выше верхнего ряда значков и панели VIDEO (ничего другого не задето и не перекрыто);
//! * страница `Debug` показывает жёлтый переключатель при включённом журнале, а подтверждение очистки меняет только
//!   строку «Clear Journals» (переключатель выше не тронут).
//!
//! Эталоны снимаются с зонами жестов телефона владельца (156 / 132 px), как у раздела калибровки: без них стенд
//! врёт про верх экрана.

use camera_screen::{DebugBadgeVisibility, ScreenAction, ScreenConfig, SettingsPage};
use settings_contract::{DebugLayer, FlightRecorderSwitch, LayerSwitch, SettingItem, SummaryGridSetting};
use shell_contract::edge_insets::RawEdgeInsetsPx;
use shell_contract::safe_area::SafeAreaInsets;
use ui_core::geometry::Point;
use ui_draw::icons::IconId;

use crate::driver::{HEIGHT_PX, PX_PER_PT, SETTLE_MS, ScreenDriver, WIDTH_PX};
use crate::golden_files::check_golden;
use crate::render_rig::Snapshot;
use crate::settings_page_goldens::{driver_with_page, margin_strip_is_black, snapshot_of, yellow_switch_centers_px};
use crate::video_goldens::{render_video, video_idle_driver_with};
use crate::{Window, focus_yellow, render, with_rig};

/// Зоны жестов телефона владельца (px): верх — вырез и строка состояния.
const OWNER_INSETS: RawEdgeInsetsPx = RawEdgeInsetsPx {
    left: 0,
    top: 156,
    right: 0,
    bottom: 132,
};
/// Канал, на который два кадра должны отличаться, чтобы пиксель считался изменённым (шум округления рендера ниже).
const CHANGED_PIXEL_THRESHOLD: f32 = 2.0 / 255.0;
/// Сколько жёлтых пикселей считается «пилюля видна»: пилюля ≈ 60 × 22 pt, текст темнее, заливки всё равно тысячи.
const MIN_BADGE_YELLOW_PIXELS: usize = 1_000;
/// Наибольшая ширина «небольшой пилюли», px (≈ 110 pt).
const MAX_BADGE_WIDTH_PX: u32 = 270;
/// Допуск центрирования по горизонтали, px.
const CENTER_TOLERANCE_PX: f32 = 6.0;

fn with_owner_insets(driver: &mut ScreenDriver) {
    driver.act(ScreenAction::SafeAreaChanged(
        SafeAreaInsets::try_from_insets(OWNER_INSETS).expect("зона"),
    ));
    driver.run(SETTLE_MS);
}

/// Слово приложения о значке «Debug».
fn badge_fact(visibility: DebugBadgeVisibility) -> ScreenAction {
    ScreenAction::DebugBadgeFactChanged(visibility)
}

fn recorder_snapshot(switch: FlightRecorderSwitch) -> ScreenAction {
    snapshot_of(|settings| settings.debug.flight_recorder = switch)
}

/// Охватывающий прямоугольник пикселей, которыми два кадра различаются; `None` — кадры одинаковы.
fn changed_bounds(a: &Snapshot, b: &Snapshot) -> Option<Window> {
    let mut bounds: Option<Window> = None;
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

/// Значок «Debug» — маленькая пилюля по центру под полосой системы; возвращает её рамку по разнице кадров.
fn assert_badge_only_change(off: &Snapshot, on: &Snapshot, context: &str) -> Window {
    let (x0, y0, x1, y1) =
        changed_bounds(off, on).unwrap_or_else(|| panic!("{context}: включённый журнал не меняет кадр"));
    let safe_top_px = OWNER_INSETS.top.unsigned_abs();
    assert!(
        y0 >= safe_top_px,
        "{context}: значок залез в полосу системы: верх {y0} px при зоне {safe_top_px} px"
    );
    assert!(
        x1 - x0 <= MAX_BADGE_WIDTH_PX,
        "{context}: значок должен быть небольшим, а он {} px шириной",
        x1 - x0
    );
    let center_x = (x0 + x1) as f32 * 0.5;
    assert!(
        (center_x - WIDTH_PX as f32 * 0.5).abs() <= CENTER_TOLERANCE_PX,
        "{context}: значок по центру экрана, а его центр {center_x} px"
    );
    assert!(
        on.count_in((x0, y0, x1, y1), focus_yellow) >= MIN_BADGE_YELLOW_PIXELS,
        "{context}: пилюля жёлтая и заметная"
    );
    assert_eq!(
        off.count_in((x0, y0, x1, y1), focus_yellow),
        0,
        "{context}: без журнала на этом месте жёлтого нет"
    );
    (x0, y0, x1, y1)
}

#[test]
fn the_debug_badge_on_the_photo_screen_is_a_small_pill_under_the_system_bar_and_touches_nothing_else() {
    with_rig(|rig| {
        let mut off = ScreenDriver::new();
        with_owner_insets(&mut off);
        let off_shot = render(rig, &off);

        let mut on = ScreenDriver::new();
        with_owner_insets(&mut on);
        on.act(recorder_snapshot(FlightRecorderSwitch::On));
        on.act(badge_fact(DebugBadgeVisibility::Shown));
        on.run(SETTLE_MS);
        let on_shot = render(rig, &on);

        let (_, _, _, badge_bottom) = assert_badge_only_change(&off_shot, &on_shot, "PHOTO");
        // Ряд значков над кадром (вспышка, RAW, EV) стоит ниже значка: зазор не меньше 8 pt.
        let strip_top_px = {
            let layout = on.screen().state().layout().expect("раскладка");
            let strip = ScreenConfig::default().widgets.strip;
            ((strip.center_y_pt + layout.bottom_anchor_shift_pt() - strip.touch_size_pt * 0.5) * f64::from(PX_PER_PT))
                as u32
        };
        assert!(
            badge_bottom + (8.0 * PX_PER_PT) as u32 <= strip_top_px,
            "значок {badge_bottom} px выше ряда значков {strip_top_px} px с зазором"
        );
        check_golden("debug_badge_photo", &on_shot);
    });
}

#[test]
fn the_debug_badge_on_the_video_screen_sits_above_the_format_pill() {
    with_rig(|rig| {
        let mut off = video_idle_driver_with(|_| {});
        with_owner_insets(&mut off);
        let off_shot = render_video(rig, &off);

        // Журнал включается тем же снимком, что и формат `4K · 60 · LOG`: плашка формата остаётся прежней.
        let mut on = video_idle_driver_with(|settings| settings.debug.flight_recorder = FlightRecorderSwitch::On);
        on.act(badge_fact(DebugBadgeVisibility::Shown));
        with_owner_insets(&mut on);
        let on_shot = render_video(rig, &on);

        let (_, _, _, badge_bottom) = assert_badge_only_change(&off_shot, &on_shot, "VIDEO");
        let pill_top_px = {
            let layout = on.screen().state().layout().expect("раскладка");
            let video = ScreenConfig::default().widgets.video;
            let safe_top_pt = f64::from(OWNER_INSETS.top) / f64::from(PX_PER_PT);
            let pill = video.format_pill_visual_rect(layout.bottom_anchor_shift_pt(), safe_top_pt);
            (pill.min_y() * f64::from(PX_PER_PT)) as u32
        };
        assert!(
            badge_bottom + (8.0 * PX_PER_PT) as u32 <= pill_top_px,
            "значок {badge_bottom} px выше плашки формата {pill_top_px} px с зазором"
        );
        check_golden("debug_badge_video_idle", &on_shot);
    });
}

/// Закреп запуска `--raw-scene on` (выбор человека «выкл») рисует тот же значок на кадре, а закреп `off` при
/// выбранном «вкл» его не рисует: на экране решает слово приложения, не снимок.
#[test]
fn the_drawn_badge_follows_the_apps_word_over_the_snapshot_choice() {
    with_rig(|rig| {
        let mut quiet = ScreenDriver::new();
        with_owner_insets(&mut quiet);
        let quiet_shot = render(rig, &quiet);

        let mut pinned_on = ScreenDriver::new();
        with_owner_insets(&mut pinned_on);
        pinned_on.act(recorder_snapshot(FlightRecorderSwitch::Off));
        pinned_on.act(badge_fact(DebugBadgeVisibility::Shown));
        pinned_on.run(SETTLE_MS);
        let pinned_on_shot = render(rig, &pinned_on);

        let mut pinned_off = ScreenDriver::new();
        with_owner_insets(&mut pinned_off);
        pinned_off.act(recorder_snapshot(FlightRecorderSwitch::On));
        pinned_off.act(badge_fact(DebugBadgeVisibility::Hidden));
        pinned_off.run(SETTLE_MS);
        let pinned_off_shot = render(rig, &pinned_off);

        assert_badge_only_change(&quiet_shot, &pinned_on_shot, "PHOTO pin on");
        assert_eq!(
            changed_bounds(&quiet_shot, &pinned_off_shot),
            None,
            "закреп выключил значок: кадр тот же, что без журнала, хотя выбор человека «вкл»"
        );
    });
}

#[test]
fn the_debug_page_shows_a_yellow_switch_only_when_the_recorder_is_on() {
    with_rig(|rig| {
        let open_debug = |switch: FlightRecorderSwitch| {
            let mut driver = driver_with_page(|settings| {
                settings.debug.pause_preview = settings_contract::PausePreviewSwitch::Off;
                settings.debug.flight_recorder = switch;
            });
            driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
            driver.run(SETTLE_MS);
            driver
        };
        let off = open_debug(FlightRecorderSwitch::Off);
        let off_shot = render(rig, &off);
        let on = open_debug(FlightRecorderSwitch::On);
        let on_shot = render(rig, &on);

        assert!(margin_strip_is_black(&on_shot), "страница непрозрачна");
        assert_eq!(
            yellow_switch_centers_px(&off).len(),
            0,
            "журнал выключен — жёлтых переключателей нет"
        );
        let switches = yellow_switch_centers_px(&on);
        assert_eq!(
            switches.len(),
            1,
            "журнал включён — один жёлтый переключатель: {switches:?}"
        );
        let (switch_x, switch_y) = switches[0];
        assert!(
            on_shot.count_in(
                (
                    (switch_x - 22.0) as u32,
                    (switch_y - 22.0) as u32,
                    (switch_x + 22.0) as u32,
                    (switch_y + 22.0) as u32
                ),
                focus_yellow
            ) > 150,
            "жёлтая дорожка видна в пикселях"
        );
        assert_eq!(
            off.screen().state().settings_view().route().current(),
            Some(SettingsPage::Debug)
        );
        check_golden("settings_debug_page", &on_shot);
        let _ = off_shot;
    });
}

/// Листает страницу `Debug` настоящей протяжкой до конца: семь строк слоёв сдвинули «Clear Journals» ниже первого
/// экрана. Точки — в pt (экран 440 pt шириной), протяжка идёт снизу вверх по полосе списка.
fn scroll_page_to_the_end(driver: &mut ScreenDriver) {
    for _ in 0..3 {
        driver.drag(Point::new(220.0, 800.0), Point::new(220.0, 40.0));
        driver.run(SETTLE_MS);
    }
}

#[test]
fn the_armed_clear_row_changes_only_its_own_row() {
    with_rig(|rig| {
        let open_scrolled = || {
            let mut driver = driver_with_page(|settings| settings.debug.flight_recorder = FlightRecorderSwitch::On);
            driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
            driver.run(SETTLE_MS);
            scroll_page_to_the_end(&mut driver);
            driver
        };
        let idle = open_scrolled();
        let idle_shot = render(rig, &idle);

        let mut armed = open_scrolled();
        armed.act(ScreenAction::ClearJournalsTapped);
        armed.run(SETTLE_MS);
        let armed_shot = render(rig, &armed);

        let (x0, y0, x1, y1) = changed_bounds(&idle_shot, &armed_shot).expect("подпись строки очистки изменилась");
        assert!(
            y1 - y0 < (60.0 * PX_PER_PT) as u32,
            "изменилась одна строка, а не страница: {} px",
            y1 - y0
        );
        assert!(x1 - x0 > 0);
        assert!(
            y0 > HEIGHT_PX / 2,
            "строка очистки — в нижней половине прокрученной страницы, а изменения начались с {y0} px"
        );
        check_golden("settings_debug_page_clear_armed", &armed_shot);
    });
}

/// Страница `Debug` с настройками из `edit`, открытая и устоявшаяся. Тумблер «Pause Preview» по умолчанию включён
/// (жёлтый), а эти тесты считают жёлтые переключатели журнала, слоёв и сетки: он здесь выключен, чтобы счёт
/// оставался про их предмет. Сам тумблер проверяет `preview_pause_goldens`.
fn debug_page_with(edit: impl FnOnce(&mut settings_contract::AppSettings)) -> ScreenDriver {
    let mut driver = driver_with_page(|settings| {
        settings.debug.pause_preview = settings_contract::PausePreviewSwitch::Off;
        edit(settings);
    });
    driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
    driver.run(SETTLE_MS);
    driver
}

/// Страница `Debug` с настройками из `edit`, сдвинутая протяжкой на [`WARP_TEST_SCROLL_PT`]. Группа «Scene Sharing»
/// (`sim-04b`) подняла «Full Warp Grid» ниже первого экрана; сдвиг одинаков на всех страницах теста, поэтому
/// порядок строк друг относительно друга сохраняется, а выше сдвига остаются только выключенные строки.
fn debug_page_scrolled_with(edit: impl FnOnce(&mut settings_contract::AppSettings)) -> ScreenDriver {
    let mut driver = debug_page_with(edit);
    driver.drag(Point::new(220.0, 600.0), Point::new(220.0, 600.0 - WARP_TEST_SCROLL_PT));
    driver.run(SETTLE_MS);
    driver
}

/// На сколько pt листается страница в тесте «Full Warp Grid»: выше этого сдвига — журнал, «RAW Scene», «Share Scenes» и «Pause Preview»,
/// у которых в тесте жёлтых переключателей нет.
const WARP_TEST_SCROLL_PT: f64 = 250.0;

/// Центры жёлтых переключателей сверху вниз.
fn yellow_switch_ys_px(driver: &ScreenDriver) -> Vec<f32> {
    let mut ys: Vec<f32> = yellow_switch_centers_px(driver).into_iter().map(|(_, y)| y).collect();
    ys.sort_by(f32::total_cmp);
    ys
}

#[test]
fn all_layers_on_shows_the_all_row_and_every_layer_row_on_and_a_chosen_layer_alone_shows_only_its_row() {
    with_rig(|rig| {
        let all_on = debug_page_with(|settings| {
            settings.debug.layers = settings.debug.layers.with_all_layers(LayerSwitch::On);
        });
        let all_on_shot = render(rig, &all_on);
        let all_on_ys = yellow_switch_ys_px(&all_on);
        assert_eq!(
            all_on_ys.len(),
            8,
            "журнал выключен, но «All Layers» и все семь слоёв показаны включёнными: {all_on_ys:?}"
        );

        let chosen_only = debug_page_with(|settings| {
            settings.debug.layers = settings
                .debug
                .layers
                .with_layer(DebugLayer::ProcessingZoom, LayerSwitch::On);
        });
        let chosen_ys = yellow_switch_ys_px(&chosen_only);
        assert_eq!(chosen_ys.len(), 1, "включён только выбранный слой: {chosen_ys:?}");
        assert!(
            (chosen_ys[0] - all_on_ys[1]).abs() < 2.0,
            "единственный жёлтый переключатель — в строке слоя «Processing & Zoom» (вторая жёлтая при «All Layers»): {chosen_ys:?} / {all_on_ys:?}"
        );

        let speed_only = debug_page_with(|settings| {
            settings.debug.layers = settings
                .debug
                .layers
                .with_layer(DebugLayer::SpeedEncoder, LayerSwitch::On);
        });
        let speed_ys = yellow_switch_ys_px(&speed_only);
        assert_eq!(speed_ys.len(), 1, "включён только слой «Speed & Encoder»: {speed_ys:?}");
        assert!(
            (speed_ys[0] - all_on_ys[2]).abs() < 2.0,
            "единственный жёлтый переключатель — в строке слоя «Speed & Encoder» (третья жёлтая при «All Layers»): {speed_ys:?} / {all_on_ys:?}"
        );
        assert!(
            speed_ys[0] > chosen_ys[0] + 20.0,
            "строка «Speed & Encoder» стоит ниже строки «Processing & Zoom»: {speed_ys:?} / {chosen_ys:?}"
        );

        let stabilization_only = debug_page_with(|settings| {
            settings.debug.layers = settings
                .debug
                .layers
                .with_layer(DebugLayer::Stabilization, LayerSwitch::On);
        });
        let stabilization_ys = yellow_switch_ys_px(&stabilization_only);
        assert_eq!(
            stabilization_ys.len(),
            1,
            "включён только слой «Stabilization & Gyro»: {stabilization_ys:?}"
        );
        assert!(
            (stabilization_ys[0] - all_on_ys[3]).abs() < 2.0,
            "единственный жёлтый переключатель — в строке слоя «Stabilization & Gyro» (четвёртая жёлтая при «All Layers»): {stabilization_ys:?} / {all_on_ys:?}"
        );
        assert!(
            stabilization_ys[0] > speed_ys[0] + 20.0,
            "строка «Stabilization & Gyro» стоит ниже строки «Speed & Encoder»: {stabilization_ys:?} / {speed_ys:?}"
        );

        let denoise_only = debug_page_with(|settings| {
            settings.debug.layers = settings.debug.layers.with_layer(DebugLayer::Denoise, LayerSwitch::On);
        });
        let denoise_ys = yellow_switch_ys_px(&denoise_only);
        assert_eq!(
            denoise_ys.len(),
            1,
            "включён только слой «Denoise & Motion»: {denoise_ys:?}"
        );
        assert!(
            (denoise_ys[0] - all_on_ys[4]).abs() < 2.0,
            "единственный жёлтый переключатель — в строке слоя «Denoise & Motion» (пятая жёлтая при «All Layers»): {denoise_ys:?} / {all_on_ys:?}"
        );
        assert!(
            denoise_ys[0] > stabilization_ys[0] + 20.0,
            "строка «Denoise & Motion» стоит ниже строки «Stabilization & Gyro»: {denoise_ys:?} / {stabilization_ys:?}"
        );

        // Слои сессии 05: каждый включает ровно свою строку (шестая, седьмая и восьмая жёлтая при «All Layers»),
        // и порядок строк — Exposure, White Balance, Focus сверху вниз после «Denoise & Motion».
        let mut previous_ys = denoise_ys[0];
        for (layer, name, all_on_index) in [
            (DebugLayer::Exposure, "Exposure", 5),
            (DebugLayer::WhiteBalance, "White Balance", 6),
            (DebugLayer::Focus, "Focus", 7),
        ] {
            let only = debug_page_with(|settings| {
                settings.debug.layers = settings.debug.layers.with_layer(layer, LayerSwitch::On);
            });
            let only_ys = yellow_switch_ys_px(&only);
            assert_eq!(only_ys.len(), 1, "включён только слой «{name}»: {only_ys:?}");
            assert!(
                (only_ys[0] - all_on_ys[all_on_index]).abs() < 2.0,
                "единственный жёлтый переключатель — в строке слоя «{name}» (жёлтая №{} при «All Layers»): {only_ys:?} / {all_on_ys:?}",
                all_on_index + 1
            );
            assert!(
                only_ys[0] > previous_ys + 20.0,
                "строка «{name}» стоит ниже предыдущей строки слоя: {only_ys:?} / {previous_ys}"
            );
            previous_ys = only_ys[0];
        }
        assert!(margin_strip_is_black(&all_on_shot), "страница непрозрачна");
        check_golden("settings_debug_page_all_layers", &all_on_shot);
    });
}

/// Тумблер «Full Warp Grid» на настоящем рендере: включённая полная сетка даёт ровно один жёлтый переключатель,
/// и он стоит ниже строк слоёв (под ними, отдельной группой); при «All Layers» строки слоёв неактивны, а тумблер
/// сетки остаётся таким, каким его выбрал владелец.
#[test]
fn the_full_warp_grid_switch_is_a_single_yellow_row_below_the_layer_rows_and_independent_of_all_layers() {
    with_rig(|rig| {
        let full =
            debug_page_scrolled_with(|settings| settings.debug.warp_grid = settings_contract::WarpGridSetting::Full);
        let full_shot = render(rig, &full);
        let full_ys = yellow_switch_ys_px(&full);
        assert_eq!(
            full_ys.len(),
            1,
            "полная сетка включена — один жёлтый переключатель: {full_ys:?}"
        );

        let all_layers = debug_page_scrolled_with(|settings| {
            settings.debug.layers = settings.debug.layers.with_all_layers(LayerSwitch::On);
        });
        let all_layers_ys = yellow_switch_ys_px(&all_layers);
        assert!(
            full_ys[0] > all_layers_ys[7] + 20.0,
            "тумблер сетки стоит ниже самой нижней строки слоёв: {full_ys:?} / {all_layers_ys:?}"
        );

        let both = debug_page_scrolled_with(|settings| {
            settings.debug.warp_grid = settings_contract::WarpGridSetting::Full;
            settings.debug.layers = settings.debug.layers.with_all_layers(LayerSwitch::On);
        });
        let both_ys = yellow_switch_ys_px(&both);
        assert_eq!(
            both_ys.len(),
            9,
            "«All Layers» с семью слоями и тумблер сетки: девять жёлтых строк: {both_ys:?}"
        );
        assert!(margin_strip_is_black(&full_shot), "страница непрозрачна");
        check_golden("settings_debug_page_full_warp_grid", &full_shot);
    });
}

#[test]
fn the_grid_page_marks_the_current_side_with_an_accent_checkmark_that_follows_the_snapshot() {
    with_rig(|rig| {
        let open_grid = |side: u8| {
            let mut driver = driver_with_page(|settings| {
                settings.debug.summary_grid = SummaryGridSetting::try_from(side).expect("допустимая сторона");
            });
            driver.act(ScreenAction::SettingsPagePushed(SettingsPage::Choice(
                SettingItem::DebugSummaryGrid,
            )));
            driver.run(SETTLE_MS);
            driver
        };
        let default_grid = open_grid(4);
        let default_shot = render(rig, &default_grid);
        let eight = open_grid(8);
        let eight_shot = render(rig, &eight);

        assert!(margin_strip_is_black(&eight_shot), "подстраница непрозрачна");
        let first_check = default_grid.icon_center_px(IconId::Check).expect("галочка у 4×4");
        let second_check = eight.icon_center_px(IconId::Check).expect("галочка у 8×8");
        assert!(
            second_check.1 > first_check.1 + 20.0,
            "галочка переехала на строку ниже вслед за снимком: {first_check:?} → {second_check:?}"
        );
        let window_of = |center: (f32, f32)| {
            (
                (center.0 - 24.0) as u32,
                (center.1 - 24.0) as u32,
                (center.0 + 24.0) as u32,
                (center.1 + 24.0) as u32,
            )
        };
        assert!(
            eight_shot.count_in(window_of(second_check), focus_yellow) > 50,
            "галочка жёлтая"
        );
        assert_eq!(
            eight_shot.count_in(window_of(first_check), focus_yellow),
            0,
            "у 4×4 галочки больше нет"
        );
        let _ = default_shot;
        // FR34: четвёртая строка — «32×32»; галочка для неё стоит ещё ниже, а страница остаётся непрозрачной.
        let thirty_two = open_grid(32);
        let thirty_two_shot = render(rig, &thirty_two);
        assert!(margin_strip_is_black(&thirty_two_shot), "подстраница непрозрачна");
        let last_check = thirty_two.icon_center_px(IconId::Check).expect("галочка у 32×32");
        assert!(
            last_check.1 > second_check.1 + 20.0,
            "галочка у 32×32 ниже, чем у 8×8: {second_check:?} → {last_check:?}"
        );
        assert!(
            thirty_two_shot.count_in(window_of(last_check), focus_yellow) > 50,
            "галочка у 32×32 жёлтая"
        );
        check_golden("settings_debug_summary_grid_page", &eight_shot);
    });
}
