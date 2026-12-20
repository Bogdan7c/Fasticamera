//! Страница настроек на живом экране (16, решения 354–357): настоящие касания → сцена → список рисования.

use settings_contract::{
    Aid, FlickerProtection, Haptics, PhotoFormat, SettingChange, SettingsWarning, StartupPreset, UserPresetKey,
};
use ui_core::geometry::Point;
use ui_draw::color::DisplayColor;
use ui_draw::draw_list::{DrawItem, DrawList};
use ui_draw::icons::IconId;
use ui_draw::shape::ShapeGeometry;
use ui_kit::tokens::TextRoleKind;

use super::test_rig::*;
use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::settings_view::{CameraActivityWish, SettingsPage};
use crate::test_support::settings_facts;

/// Открывает шторку и нажимает девятый (последний) круглый пункт «Settings» настоящим пальцем.
pub(super) fn open_settings_page(rig: &mut Rig) {
    rig.act(ScreenAction::ControlsMenuOpenRequested);
    rig.run(700);
    let last_slot = rig.screen.state().menu_tools().len() - 1;
    assert_eq!(
        rig.screen.state().menu_tools().last(),
        Some(&crate::tools::ToolId::Settings)
    );
    let center = rig.center_with(|geometry| geometry.menu_item(last_slot));
    rig.tap(center);
    rig.run(100);
}

pub(super) fn now(rig: &Rig) -> shell_contract::clock::MonotonicNanos {
    ms(rig.now_ms)
}

pub(super) fn row_center(rig: &Rig, label: &str) -> Point {
    rig.screen
        .settings_row_frame(label)
        .unwrap_or_else(|| panic!("строки «{label}» нет на странице"))
        .center()
}

pub(super) fn tap_row(rig: &mut Rig, label: &str) {
    let center = row_center(rig, label);
    rig.tap(center);
    rig.run(100);
}

/// Пальцем листает страницу до конца (последние группы на первом экране не помещаются).
pub(super) fn scroll_to_bottom(rig: &mut Rig) {
    for _ in 0..3 {
        rig.drag(Point::new(220.0, 800.0), Point::new(220.0, 40.0), 120);
    }
    rig.run(3_000);
}

pub(super) fn route_current(rig: &Rig) -> Option<SettingsPage> {
    rig.screen.state().settings_view().route().current()
}

pub(super) fn settings_effects(effects: &[Effect]) -> Vec<SettingChange> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Settings(change) => Some(change.clone()),
            _ => None,
        })
        .collect()
}

/// Есть ли в списке текст `text` роли `role`.
fn shows(list: &DrawList, text: &str, role: TextRoleKind) -> bool {
    text_count_of(list, text, role) > 0
}

#[test]
fn tapping_the_ninth_shade_item_opens_an_opaque_page_with_a_title_and_the_camera_paused() {
    let mut rig = Rig::new();

    open_settings_page(&mut rig);

    assert_eq!(route_current(&rig), Some(SettingsPage::Main));
    assert_eq!(
        rig.screen.state().camera_activity_wish(),
        CameraActivityWish::PausedForSettings
    );
    let list = &rig.last;
    assert!(
        shows(list, "Settings", TextRoleKind::NavigationTitle),
        "заголовок страницы"
    );
    assert!(
        shows(list, "Camera", TextRoleKind::ListBody),
        "«назад» подписано «Camera»"
    );
    // Первая нарисованная фигура — непрозрачный фон на весь экран: кадр видоискателя под страницей не виден.
    let first = list.leaf_items().find_map(|item| match item {
        DrawItem::Shape(shape) => Some(shape),
        _ => None,
    });
    let backdrop = first.expect("фон страницы");
    assert_eq!(backdrop.fill, DisplayColor::BLACK);
    assert_eq!(backdrop.opacity.get(), 1.0);
    let ShapeGeometry::RoundedRect { size, .. } = backdrop.geometry else {
        panic!("фон — прямоугольник");
    };
    assert!(
        near(size.width, WIDTH_PX, 1.0) && near(size.height, HEIGHT_PX, 1.0),
        "{size:?}"
    );
    assert!(shutter_rings(list).is_empty(), "затвор под страницей не рисуется");
}

#[test]
fn the_shutter_does_nothing_under_the_page_even_when_pressed_in_its_place() {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);
    rig.effects();

    let shutter = rig.shutter_center();
    rig.tap(shutter);
    rig.run(100);

    let effects = rig.effects();
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Capture(_) | Effect::PlayShutterSound)),
        "снимка нет: {effects:?}"
    );
    assert!(
        route_current(&rig).is_some(),
        "страница перехватила касание и осталась открыта"
    );
}

#[test]
fn rows_show_the_snapshot_values_and_follow_a_new_snapshot() {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);
    assert!(shows(&rig.last, "HEIF", TextRoleKind::ListBody));

    rig.act(settings_facts(|s| s.photo.format = PhotoFormat::Jpeg));
    rig.run(50);

    assert!(shows(&rig.last, "JPEG", TextRoleKind::ListBody));
    assert!(
        !shows(&rig.last, "HEIF", TextRoleKind::ListBody),
        "старого значения не осталось"
    );
}

#[test]
fn a_choice_row_opens_its_subpage_and_the_checkmark_follows_the_snapshot_not_the_tap() {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);

    tap_row(&mut rig, "Flicker protection");
    assert_eq!(
        route_current(&rig),
        Some(SettingsPage::Choice(settings_contract::SettingItem::Flicker))
    );
    assert!(shows(&rig.last, "50 Hz", TextRoleKind::ListBody));
    let off_row_y = rig.screen.settings_row_frame("Off").expect("строка Off").center().y;
    let checks = icons_of(&rig.last, IconId::Check);
    assert_eq!(checks.len(), 1, "галочка одна: у текущего значения");
    assert!(near(checks[0].transform.ty, px(off_row_y), 2.0), "галочка у «Off»");

    rig.effects();
    tap_row(&mut rig, "50 Hz");

    assert_eq!(
        settings_effects(&rig.effects()),
        [SettingChange::Flicker(FlickerProtection::Mains50Hz)],
        "нажатие отправило просьбу владельцу"
    );
    assert_eq!(
        route_current(&rig),
        Some(SettingsPage::Choice(settings_contract::SettingItem::Flicker)),
        "остаёмся на подстранице, как в iOS"
    );
    let still = icons_of(&rig.last, IconId::Check);
    assert!(
        near(still[0].transform.ty, px(off_row_y), 2.0),
        "снимка нет — галочка осталась у «Off»"
    );

    rig.act(settings_facts(|s| s.exposure.flicker = FlickerProtection::Mains50Hz));
    rig.run(50);
    let confirmed = icons_of(&rig.last, IconId::Check);
    let fifty_y = rig.screen.settings_row_frame("50 Hz").expect("строка 50 Hz").center().y;
    assert_eq!(confirmed.len(), 1);
    assert!(
        near(confirmed[0].transform.ty, px(fifty_y), 2.0),
        "снимок пришёл — галочка у «50 Hz»"
    );
}

#[test]
fn the_back_button_pops_a_subpage_then_closes_the_page_and_the_camera_wakes_up() {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);
    tap_row(&mut rig, "Flicker protection");
    assert!(
        shows(&rig.last, "Settings", TextRoleKind::ListBody),
        "на подстранице «назад» называется «Settings»"
    );

    let back = rig.screen.settings_back_frame().expect("кнопка назад").center();
    rig.tap(back);
    rig.run(100);
    assert_eq!(route_current(&rig), Some(SettingsPage::Main));
    assert!(shows(&rig.last, "Settings", TextRoleKind::NavigationTitle));

    let back = rig.screen.settings_back_frame().expect("кнопка назад").center();
    rig.tap(back);
    rig.run(100);

    assert_eq!(route_current(&rig), None);
    assert_eq!(rig.screen.state().camera_activity_wish(), CameraActivityWish::Live);
    assert!(rig.screen.settings_page_content().is_none(), "страница снята со сцены");
    assert_eq!(
        rig.screen.state().panel(),
        crate::state::PanelState::Closed,
        "шторка закрыта"
    );
    assert!(!shutter_rings(&rig.last).is_empty(), "экран PHOTO вернулся");
}

#[test]
fn a_switch_row_asks_for_the_toggle_and_the_knob_moves_only_when_the_snapshot_confirms() {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);
    scroll_to_bottom(&mut rig);
    assert_eq!(
        rig.screen.settings_knob_progress("Haptics", now(&rig)),
        Some(1.0),
        "вибро включено по умолчанию"
    );
    rig.effects();

    tap_row(&mut rig, "Haptics");
    rig.run(400);

    assert_eq!(settings_effects(&rig.effects()), [SettingChange::Haptics(Haptics::Off)]);
    assert_eq!(
        rig.screen.settings_knob_progress("Haptics", now(&rig)),
        Some(1.0),
        "снимка нет — ползунок не поехал"
    );

    rig.act(settings_facts(|s| s.feedback.haptics = Haptics::Off));
    rig.run(400);
    assert_eq!(
        rig.screen.settings_knob_progress("Haptics", now(&rig)),
        Some(0.0),
        "снимок пришёл — ползунок доехал"
    );
}

#[test]
fn dragging_scrolls_the_rows_and_a_press_that_turns_into_a_scroll_activates_nothing() {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);
    let before = rig.screen.settings_row_frame("Format").expect("строка").min_y();
    rig.effects();

    // Палец ложится на строку «Format» и уводит страницу вверх: это прокрутка, а не нажатие.
    let from = row_center(&rig, "Format");
    rig.drag(from, Point::new(from.x, from.y - 180.0), 160);
    rig.run(800);

    assert!(
        rig.screen.settings_scroll_offset(now(&rig)).expect("страница") > 20.0,
        "страница прокрутилась"
    );
    let after = rig.screen.settings_row_frame("Format").expect("строка").min_y();
    assert!(
        after < before - 20.0,
        "строки поехали вверх: было {before}, стало {after}"
    );
    assert!(
        settings_effects(&rig.effects()).is_empty(),
        "ни одна строка не сработала"
    );
    assert_eq!(
        route_current(&rig),
        Some(SettingsPage::Main),
        "подстраница не открылась"
    );
}

#[test]
fn a_page_taller_than_the_screen_cannot_be_scrolled_past_the_last_row_after_the_band_settles() {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);
    let from = Point::new(220.0, 800.0);
    rig.drag(from, Point::new(220.0, 40.0), 120);
    rig.drag(Point::new(220.0, 800.0), Point::new(220.0, 40.0), 120);
    rig.drag(Point::new(220.0, 800.0), Point::new(220.0, 40.0), 120);
    rig.run(3_000);

    let advanced = rig.screen.settings_row_frame("Photo folder");
    assert!(advanced.is_none(), "на главной странице нет «Photo folder»");
    let advanced_row = rig.screen.settings_row_frame("Advanced").expect("последняя строка");
    let screen_height_pt = f64::from(HEIGHT_PX) * 440.0 / f64::from(WIDTH_PX);
    assert!(
        advanced_row.max_y() <= screen_height_pt + 1.0,
        "последняя строка вошла в экран: {advanced_row:?}"
    );
    assert!(
        advanced_row.max_y() > screen_height_pt * 0.5,
        "и не уехала за верх: {advanced_row:?}"
    );
}

#[test]
fn a_long_value_is_ellipsized_instead_of_overflowing() {
    let mut rig = Rig::new();
    let mut facts = crate::look_test_support::look_facts();
    let long = look_contract::PresetName::new("A very very very long preset name for the startup row")
        .unwrap_or_else(|_| look_contract::PresetName::new("A very very long preset name for the row").expect("имя"));
    facts.presets.push(look_contract::PresetEntry {
        id: look_contract::PresetId::User(look_contract::UserPresetId(77)),
        name: long.clone(),
        kind: look_contract::PresetKind::User,
    });
    rig.act(ScreenAction::LookFactsChanged(Box::new(facts)));
    rig.act(settings_facts(|s| {
        s.look.startup = StartupPreset::User(UserPresetKey(77))
    }));
    open_settings_page(&mut rig);

    assert_eq!(
        text_count_of(&rig.last, long.as_str(), TextRoleKind::ListBody),
        0,
        "полное имя не уместилось и не нарисовано"
    );
    let value_share = ui_kit::tokens::UiKitTokens::default().list.value_max_share;
    let widest_value = rig
        .last
        .leaf_items()
        .filter_map(|item| match item {
            DrawItem::Text(text) if text.transform.tx > px(440.0 * 0.45) => Some(text.run.advance_px),
            _ => None,
        })
        .fold(0.0_f32, f32::max);
    assert!(
        widest_value <= px(440.0 * value_share) + 1.0,
        "значение укорочено до доли строки: {widest_value} px"
    );
}

#[test]
fn warnings_appear_as_a_notice_group_only_when_the_snapshot_has_them() {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);
    assert!(!shows(&rig.last, "NOTICE", TextRoleKind::ListCaption));

    let mut snapshot = (*crate::test_support::settings_snapshot(|_| {})).clone();
    snapshot.warnings.push(SettingsWarning::SaveFailed {
        reason: "disk".to_owned(),
    });
    rig.act(ScreenAction::SettingsFactsChanged(std::sync::Arc::new(snapshot)));
    rig.run(50);

    assert!(shows(&rig.last, "NOTICE", TextRoleKind::ListCaption));
    assert!(shows(&rig.last, "Settings were not saved", TextRoleKind::ListBody));
}

#[test]
fn the_startup_preset_subpage_sends_the_right_preset_for_a_user_row() {
    let mut rig = Rig::new();
    rig.act(ScreenAction::LookFactsChanged(Box::new(
        crate::look_test_support::look_facts(),
    )));
    open_settings_page(&mut rig);
    tap_row(&mut rig, "Startup preset");
    rig.effects();

    tap_row(&mut rig, "Sunset");

    assert_eq!(
        settings_effects(&rig.effects()),
        [SettingChange::StartupPreset(StartupPreset::User(UserPresetKey(
            crate::look_test_support::SUNSET.0
        )))]
    );
}

#[test]
fn a_new_ev_step_while_the_exposure_card_is_open_rebuilds_nothing_visible_and_keeps_the_value() {
    let mut rig = Rig::new();
    rig.act(ScreenAction::StripToolTapped(crate::tools::ToolId::Exposure));
    rig.run(700);
    rig.act(settings_facts(|s| {
        s.exposure.ev_step = settings_contract::EvStep::Whole
    }));
    rig.run(500);

    assert_eq!(rig.screen.diagnostics().frame_failures, 0);
    assert_eq!(rig.screen.state().exposure_config().step_ev, 1.0);
    assert!(rig.screen.slider_value_ev().abs() < 1e-6, "EV остался нулём");
}

#[test]
fn grid_follows_the_snapshot_and_the_shade_toggle_only_asks() {
    let mut rig = Rig::new();
    let grid_lines = |rig: &Rig| grid_line_count(&rig.last);
    assert_eq!(grid_lines(&rig), 0);

    rig.act(ScreenAction::ControlsMenuOpenRequested);
    rig.act(ScreenAction::ControlsItemSelected(crate::tools::ToolId::Grid));
    rig.act(ScreenAction::SubmenuOptionSelected(crate::tools::ToolOption::Grid(
        Aid::On,
    )));
    rig.run(400);
    assert!(settings_effects(&rig.effects()).contains(&SettingChange::Grid(Aid::On)));
    assert_eq!(grid_lines(&rig), 0, "до снимка сетки нет");

    rig.act(settings_facts(|s| s.aids.grid = Aid::On));
    rig.run(400);
    assert!(grid_lines(&rig) > 0, "снимок подтвердил — сетка нарисована");
}

/// Сколько тонких длинных линий (сетка 3 × 3 — четыре) нарисовано поверх кадра.
fn grid_line_count(list: &DrawList) -> usize {
    let thickness = px(f64::from(
        crate::ScreenConfig::default().widgets.overlay.grid_line_width_pt as f32,
    ));
    list.leaf_items()
        .filter(|item| match item {
            DrawItem::Shape(shape) => match shape.geometry {
                ShapeGeometry::RoundedRect { size, .. } => {
                    size.width.min(size.height) <= thickness + 0.5 && size.width.max(size.height) > px(200.0)
                }
                _ => false,
            },
            _ => false,
        })
        .count()
}

#[test]
fn the_timer_card_shows_the_slots_from_the_snapshot() {
    let mut rig = Rig::new();
    rig.act(settings_facts(|s| {
        s.timer = settings_contract::TimerSlots::try_from(settings_contract::TimerSlotsDraft {
            short: settings_contract::TimerSeconds::try_from(2).expect("секунды"),
            medium: settings_contract::TimerSeconds::try_from(5).expect("секунды"),
            long: settings_contract::TimerSeconds::try_from(20).expect("секунды"),
        })
        .expect("порядок");
    }));
    rig.act(ScreenAction::ControlsMenuOpenRequested);
    rig.act(ScreenAction::ControlsItemSelected(crate::tools::ToolId::Timer));
    rig.run(700);

    for seconds in ["2", "5", "20"] {
        assert!(
            shows(&rig.last, seconds, TextRoleKind::CardOption),
            "в карточке таймера нет «{seconds}»"
        );
    }
    assert!(
        !shows(&rig.last, "10", TextRoleKind::CardOption),
        "умолчание конфига уже не показывается"
    );
}

#[test]
fn the_white_button_moves_to_the_left_when_the_snapshot_says_left() {
    let mut rig = Rig::new();
    rig.run(100);
    let right = rig.screen.white_touch_targets().expect("цели белого").button.center();

    rig.act(settings_facts(|s| {
        s.white.button_side = settings_contract::ThumbSide::Left
    }));
    rig.run(100);
    let left = rig.screen.white_touch_targets().expect("цели белого").button.center();

    assert!(right.x > rig.shutter_center().x, "по умолчанию справа от затвора");
    assert!(left.x < rig.shutter_center().x, "по снимку слева от затвора");
}

#[test]
fn video_settings_slider_supports_horizontal_drag_value_pill_keyboard_and_in_place_sync() {
    use shell_contract::text_input::TextPurpose;
    use video_contract::{StabilizationMode, StabilizationSensitivity};

    let mut rig = Rig::new();
    rig.act(settings_facts(|s| {
        s.video.stabilization.mode = StabilizationMode::Standard;
        s.video.stabilization.sensitivity = StabilizationSensitivity::try_from(35).unwrap();
    }));
    open_settings_page(&mut rig);
    tap_row(&mut rig, "Video");
    assert_eq!(route_current(&rig), Some(SettingsPage::Video));

    // На экране достаточно места, при необходимости аккуратно подкрутим, но проверяем видимость рамки в окне.
    let sens_rect = rig
        .screen
        .settings_row_frame("Sensitivity")
        .expect("строка Sensitivity должна быть построена");
    assert!(
        sens_rect.min_y() >= 100.0 && sens_rect.max_y() <= 780.0,
        "строка Sensitivity должна лежать в видимом окне: {sens_rect:?}"
    );
    let offset_before = rig.screen.settings_scroll_offset(now(&rig)).expect("смещение страницы");

    // 1. Тап по плашке значения в правом верхнем углу строки открывает цифровую клавиатуру.
    let pill_point = Point::new(sens_rect.max_x() - 36.0, sens_rect.min_y() + 20.0);
    let _ = rig.effects();
    rig.tap(pill_point);
    rig.run(100);
    assert!(
        rig.effects().iter().any(|effect| matches!(
            effect,
            Effect::RequestText {
                purpose: TextPurpose::VideoStabilizationSensitivity,
                ..
            }
        )),
        "тап по плашке значения должен открыть цифровую клавиатуру"
    );

    // 2. Горизонтальный пан по дорожке: ручка идёт за пальцем, а настройка уходит ОДИН раз — по отпусканию.
    //    Конец жеста правее дорожки — доля 1.0, то есть ровно 100%.
    let track_y = sens_rect.max_y() - 18.0;
    rig.drag(
        Point::new(sens_rect.min_x() + 60.0, track_y),
        Point::new(sens_rect.max_x() - 5.0, track_y),
        120,
    );
    rig.run(100);
    let slider_changes: Vec<_> = settings_effects(&rig.effects())
        .into_iter()
        .filter(|c| matches!(c, SettingChange::VideoStabilizationSensitivity(_)))
        .collect();
    assert_eq!(
        slider_changes,
        [SettingChange::VideoStabilizationSensitivity(
            StabilizationSensitivity::try_from(100).unwrap()
        )],
        "одно изменение со значением под пальцем в момент отпускания"
    );
    assert!(
        shows(&rig.last, "100%", TextRoleKind::ListBody),
        "до подтверждения страница показывает отправленное значение, а не старые 35%"
    );
    assert!(!shows(&rig.last, "35%", TextRoleKind::ListBody));

    // 3. Подтверждение снимком с отправленным значением снимает ожидание; следующий снимок обновляет плашку «90%»
    //    на месте, не сбрасывая смещение прокрутки.
    rig.act(settings_facts(|s| {
        s.video.stabilization.sensitivity = StabilizationSensitivity::try_from(100).unwrap();
    }));
    rig.run(100);
    rig.act(settings_facts(|s| {
        s.video.stabilization.sensitivity = StabilizationSensitivity::try_from(90).unwrap();
    }));
    rig.run(100);
    let offset_after = rig
        .screen
        .settings_scroll_offset(now(&rig))
        .expect("смещение после обновления");
    assert!(
        (offset_before - offset_after).abs() < 1.0,
        "обновление слайдера на месте не должно сбрасывать скролл"
    );
    assert!(shows(&rig.last, "90%", TextRoleKind::ListBody));
}

/// Страница `Settings → Video ›` со стабилизацией `Standard` и чувствительностью `percent`; рамка строки Sensitivity.
fn open_video_page_with_sensitivity(rig: &mut Rig, percent: u8) -> ui_core::geometry::Rect {
    use video_contract::{StabilizationMode, StabilizationSensitivity};

    rig.act(settings_facts(|s| {
        s.video_defaults.stabilization = StabilizationMode::Standard;
        s.video.stabilization.mode = StabilizationMode::Standard;
        s.video.stabilization.sensitivity = StabilizationSensitivity::try_from(percent).unwrap();
    }));
    open_settings_page(rig);
    tap_row(rig, "Video");
    rig.screen
        .settings_row_frame("Sensitivity")
        .expect("строка Sensitivity должна быть построена")
}

#[test]
fn tapping_the_slider_label_leaves_the_value_unchanged() {
    let mut rig = Rig::new();
    let sens_rect = open_video_page_with_sensitivity(&mut rig, 35);
    let _ = rig.effects();
    // Название строки: левый верх, выше дорожки и левее плашки значения.
    rig.tap(Point::new(sens_rect.min_x() + 40.0, sens_rect.min_y() + 18.0));
    rig.run(100);
    let effects = rig.effects();
    assert!(
        settings_effects(&effects).is_empty(),
        "тап по названию ничего не меняет: {effects:?}"
    );
    assert!(!effects.iter().any(|e| matches!(e, Effect::RequestText { .. })));
    assert!(shows(&rig.last, "35%", TextRoleKind::ListBody));
}

#[test]
fn a_repeat_tap_on_the_track_after_a_keyboard_edit_is_sent_again() {
    use video_contract::StabilizationSensitivity;

    let mut rig = Rig::new();
    let sens_rect = open_video_page_with_sensitivity(&mut rig, 35);
    // За правым концом дорожки, но в полосе касания (она шире дорожки на радиус ручки): доля 1.0 → 100%.
    let track_end = Point::new(sens_rect.max_x() - 20.0, sens_rect.max_y() - 18.0);
    let hundred = SettingChange::VideoStabilizationSensitivity(StabilizationSensitivity::try_from(100).unwrap());

    let _ = rig.effects();
    rig.tap(track_end);
    rig.run(100);
    assert_eq!(settings_effects(&rig.effects()), std::slice::from_ref(&hundred));

    // Снимок подтвердил 100, затем клавиатура поставила 20 (снимок 20) — тот же тап снова должен уйти.
    for percent in [100, 20] {
        rig.act(settings_facts(|s| {
            s.video_defaults.stabilization = video_contract::StabilizationMode::Standard;
            s.video.stabilization.mode = video_contract::StabilizationMode::Standard;
            s.video.stabilization.sensitivity = StabilizationSensitivity::try_from(percent).unwrap();
        }));
        rig.run(100);
    }
    assert!(shows(&rig.last, "20%", TextRoleKind::ListBody));
    let _ = rig.effects();
    rig.tap(track_end);
    rig.run(100);
    assert_eq!(settings_effects(&rig.effects()), [hundred]);
}

#[path = "screen_settings_slider_tests.rs"]
mod slider_gesture_tests;

#[path = "screen_debug_tests.rs"]
mod screen_debug_tests;

#[path = "screen_raw_scene_debug_tests.rs"]
mod screen_raw_scene_debug_tests;

// Тумблер «Share Scenes» (`sim-04b`) — отдельный файл, но в этом же модуле: помощники страницы (`open_settings_page`,
// `tap_row`, …) общие, а у `screen/mod.rs` нет места на ещё одну строку (жёсткий предел 800).
#[cfg(test)]
#[path = "screen_scene_sharing_tests.rs"]
mod screen_scene_sharing_tests;

// Пауза превью ради раздачи (FR106): тот же довод, что у тумблера «Share Scenes» (общие помощники страницы).
#[cfg(test)]
#[path = "screen_preview_pause_tests.rs"]
mod screen_preview_pause_tests;
