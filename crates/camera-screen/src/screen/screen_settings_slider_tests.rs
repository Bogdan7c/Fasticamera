//! Ползунки страницы `Settings → Video ›` настоящими касаниями (`handle_slider_pan`): отправленное, но ещё не
//! подтверждённое значение не теряется при быстром переходе к соседнему ползунку, при возврате к старому значению
//! и при чужих снимках настроек, а перестройка страницы посреди жеста жест не ломает.

use settings_contract::{RejectionReason, SettingChange, SettingItem, SettingRejected};
use shell_contract::touch::TouchPhase;
use ui_core::geometry::{Point, Rect};
use ui_kit::tokens::TextRoleKind;
use video_contract::{
    AudioPipelineMode, BitratePreset, ManualBitrateMbps, StabilizationMode, StabilizationSensitivity,
};

use super::*;

/// Подпись строки ползунка чувствительности и ручного битрейта на странице.
const SENSITIVITY: &str = "Sensitivity";
const BITRATE: &str = "Manual bitrate";

/// Край дорожки, к которому ведут палец: значение там — граница диапазона (0 % / 100 %, 1 / 220 Мбит/с).
#[derive(Clone, Copy)]
enum TrackEnd {
    Left,
    Right,
}

fn sensitivity(percent: u8) -> StabilizationSensitivity {
    StabilizationSensitivity::try_from(percent).expect("в диапазоне")
}

fn sensitivity_change(percent: u8) -> SettingChange {
    SettingChange::VideoStabilizationSensitivity(sensitivity(percent))
}

/// Действие «пришёл снимок»: стабилизация `Standard` с чувствительностью `percent`, ручной битрейт `mbps`;
/// `edit` — ещё правки (чужие настройки, перестройка страницы).
fn snapshot(percent: u8, mbps: u16, edit: impl FnOnce(&mut settings_contract::AppSettings)) -> ScreenAction {
    settings_facts(|settings| {
        settings.video_defaults.stabilization = StabilizationMode::Standard;
        settings.video.stabilization.mode = StabilizationMode::Standard;
        settings.video.stabilization.sensitivity = sensitivity(percent);
        settings.video.bitrate_preset =
            BitratePreset::ManualMbps(ManualBitrateMbps::try_from(mbps).expect("в диапазоне"));
        edit(settings);
    })
}

/// Страница `Settings → Video ›` со снимком `(percent, mbps)`.
fn rig_on_video_page(percent: u8, mbps: u16) -> Rig {
    let mut rig = Rig::new();
    rig.act(snapshot(percent, mbps, |_| {}));
    open_settings_page(&mut rig);
    tap_row(&mut rig, "Video");
    assert_eq!(route_current(&rig), Some(SettingsPage::Video));
    let _ = rig.effects();
    rig
}

fn frame_of(rig: &Rig, label: &str) -> Rect {
    rig.screen
        .settings_row_frame(label)
        .unwrap_or_else(|| panic!("строки «{label}» нет на странице"))
}

/// Точка дорожки строки: середина (куда ставят палец) или край (куда его ведут).
fn track_point(rig: &Rig, label: &str, end: Option<TrackEnd>) -> Point {
    let frame = frame_of(rig, label);
    let x = match end {
        None => frame.center().x,
        Some(TrackEnd::Left) => frame.min_x() + 1.0,
        Some(TrackEnd::Right) => frame.max_x() - 1.0,
    };
    Point::new(x, frame.max_y() - 18.0)
}

/// Палец ложится на середину дорожки `label` и ведёт к краю `end`; отпускания нет.
fn press_and_move(rig: &mut Rig, label: &str, end: TrackEnd) {
    let from = track_point(rig, label, None);
    let to = track_point(rig, label, Some(end));
    let start = rig.now_ms;
    rig.touch(TouchPhase::Began, from, start);
    for step in 1..=6 {
        let t = f64::from(step) / 6.0;
        let point = Point::new(from.x + (to.x - from.x) * t, from.y);
        rig.touch(TouchPhase::Moved, point, start + i64::from(step) * 16);
    }
    rig.now_ms = start + 120;
    rig.frame();
}

/// Палец отпущен в точке `label`/`end`.
fn release(rig: &mut Rig, label: &str, end: TrackEnd) {
    let at = track_point(rig, label, Some(end));
    let now = rig.now_ms;
    rig.touch(TouchPhase::Ended, at, now + 16);
    rig.now_ms = now + 40;
    rig.frame();
}

/// Целый жест: взяли дорожку `label`, довели до края `end`, отпустили. Возвращает отправленные изменения.
fn drag_track(rig: &mut Rig, label: &str, end: TrackEnd) -> Vec<SettingChange> {
    let _ = rig.effects();
    press_and_move(rig, label, end);
    release(rig, label, end);
    rig.run(100);
    settings_effects(&rig.effects())
}

fn shows_percent(rig: &Rig, percent: u8) -> bool {
    shows(&rig.last, &format!("{percent}%"), TextRoleKind::ListBody)
}

#[test]
fn releasing_one_slider_and_touching_another_keeps_the_first_awaiting_value() {
    let mut rig = rig_on_video_page(50, 50);

    let first = drag_track(&mut rig, SENSITIVITY, TrackEnd::Right);
    assert_eq!(first, [sensitivity_change(100)]);
    assert!(shows_percent(&rig, 100), "ждём снимок: показано отправленное");

    // Не дожидаясь снимка, берём соседний ползунок и отпускаем его.
    let second = drag_track(&mut rig, BITRATE, TrackEnd::Left);
    assert_eq!(
        second,
        [SettingChange::VideoBitratePreset(BitratePreset::ManualMbps(
            ManualBitrateMbps::MIN
        ))]
    );
    assert!(shows_percent(&rig, 100), "ожидание первого ползунка не затёрто вторым");
    assert!(!shows_percent(&rig, 50));
}

#[test]
fn cancelling_a_second_slider_drag_does_not_drop_the_first_awaiting_value() {
    let mut rig = rig_on_video_page(50, 50);
    drag_track(&mut rig, SENSITIVITY, TrackEnd::Right);
    assert!(shows_percent(&rig, 100));

    press_and_move(&mut rig, BITRATE, TrackEnd::Left);
    let at = track_point(&rig, BITRATE, Some(TrackEnd::Left));
    let now = rig.now_ms;
    rig.touch(TouchPhase::Cancelled, at, now + 16);
    rig.now_ms = now + 40;
    rig.run(100);

    assert!(
        settings_effects(&rig.effects()).is_empty(),
        "отменённый жест ничего не отправил"
    );
    assert!(
        shows_percent(&rig, 100),
        "отмена второго жеста не сбросила показ первого"
    );
}

#[test]
fn dragging_back_to_the_stale_snapshot_value_before_the_snapshot_arrives_is_still_sent() {
    // Подтверждено 0 %: тянем до 100 %, отпускаем, и до прихода снимка возвращаем к 0 %.
    let mut rig = rig_on_video_page(0, 50);

    assert_eq!(
        drag_track(&mut rig, SENSITIVITY, TrackEnd::Right),
        [sensitivity_change(100)]
    );
    assert_eq!(
        drag_track(&mut rig, SENSITIVITY, TrackEnd::Left),
        [sensitivity_change(0)],
        "владелец держит 100 %, значит возврат к 0 % должен уйти, хоть снимок ещё показывает 0 %"
    );
    assert!(shows_percent(&rig, 0), "показывается последнее отправленное");

    // Ответ на первую отправку (100 %) не должен вернуть ручку: ждём ответ на вторую.
    rig.act(snapshot(100, 50, |_| {}));
    rig.run(100);
    assert!(
        shows_percent(&rig, 0),
        "снимок со старой отправкой не затирает последнюю"
    );
    rig.act(snapshot(0, 50, |_| {}));
    rig.run(100);
    assert!(shows_percent(&rig, 0));
    // Ожидание снято: следующий снимок показывает своё значение.
    rig.act(snapshot(65, 50, |_| {}));
    rig.run(100);
    assert!(shows_percent(&rig, 65));
}

#[test]
fn an_unrelated_snapshot_does_not_drop_the_awaiting_value_but_the_matching_one_and_a_rejection_do() {
    let mut rig = rig_on_video_page(50, 50);
    assert_eq!(
        drag_track(&mut rig, SENSITIVITY, TrackEnd::Right),
        [sensitivity_change(100)]
    );

    // Чужая правка (другое значение ползунка в снимке) ожидание не снимает.
    rig.act(snapshot(50, 50, |settings| {
        settings.video.low_space_warning = video_contract::LowSpaceWarningThreshold::Gb10;
    }));
    rig.run(100);
    assert!(
        shows_percent(&rig, 100),
        "снимок без отправленного значения не снимает ожидание"
    );

    // Снимок с отправленным значением — ожидание снято, дальше показывается снимок.
    rig.act(snapshot(100, 50, |_| {}));
    rig.run(100);
    rig.act(snapshot(70, 50, |_| {}));
    rig.run(100);
    assert!(shows_percent(&rig, 70));

    // Отказ владельца снимает ожидание отправленного.
    assert_eq!(
        drag_track(&mut rig, SENSITIVITY, TrackEnd::Right),
        [sensitivity_change(100)]
    );
    assert!(shows_percent(&rig, 100));
    rig.act(ScreenAction::SettingRejected(SettingRejected {
        item: SettingItem::VideoStabilizationSensitivity,
        reason: RejectionReason::TimerSlotsNotIncreasing,
    }));
    rig.run(100);
    assert!(
        shows_percent(&rig, 70),
        "после отказа ручка возвращается к подтверждённому"
    );
}

#[test]
fn a_page_rebuild_in_the_middle_of_a_drag_forgets_the_drag_without_sending_and_the_next_drag_works() {
    let mut rig = rig_on_video_page(0, 50);

    press_and_move(&mut rig, SENSITIVITY, TrackEnd::Right);
    assert!(shows_percent(&rig, 100), "ручка идёт за пальцем");
    assert!(rig.screen.settings_row_frame("Input gain").is_some());
    // Посреди жеста приходит снимок, убирающий из страницы строку усиления звука: страница перестраивается.
    rig.act(snapshot(0, 50, |settings| {
        settings.video.audio.pipeline = AudioPipelineMode::Vendor;
    }));
    rig.run(50);
    assert!(
        rig.screen.settings_row_frame("Input gain").is_none(),
        "страница перестроена"
    );

    // Строки жеста уже нет: значение под пальцем забывается, наружу ничего не уходит, ручка на подтверждённом.
    release(&mut rig, SENSITIVITY, TrackEnd::Right);
    rig.run(100);
    assert!(settings_effects(&rig.effects()).is_empty());
    assert!(shows_percent(&rig, 0), "после сорванного жеста показано подтверждённое");
    assert!(!shows_percent(&rig, 100));

    // Новый жест на перестроенной странице работает как обычно.
    assert_eq!(
        drag_track(&mut rig, SENSITIVITY, TrackEnd::Right),
        [sensitivity_change(100)]
    );
    assert!(shows_percent(&rig, 100));
}
