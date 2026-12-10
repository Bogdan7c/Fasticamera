//! Тесты настроек в редьюсере (16, решения 346–357): снимок настроек, сетка/уровень, шаг и размах EV, слоты таймера,
//! формат снимка, память съёмки, пауза камеры под страницей.

use camera_contract::control::ExposureBias;
use settings_contract::{
    Aid, EvRange, EvStep, FlickerProtection, PhotoFormat, Preserve, RejectionReason, RememberedAspect, RememberedRaw,
    RestoredShooting, SettingChange, SettingItem, SettingRejected, ThumbSide, TimerSeconds, TimerSlotsDraft,
};
use shell_contract::haptics::HapticPattern;

use crate::action::ScreenAction;
use crate::effect::{Effect, ScreenCameraIntent};
use crate::exposure::ExposureRangeFact;
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, Rejection};
use crate::settings::{AspectRatio, RawCapture, TimerSetting};
use crate::settings_view::{CameraActivityWish, SettingsPage};
use crate::shutter::{PrimaryFormat, ShutterState};
use crate::state::PanelState;
use crate::test_support::{Screen, at_ms, live_facts, settings_facts, without_memory};
use crate::tools::{ToolId, ToolOption};
use crate::white_config::WhiteButtonSide;

fn bias(ev: f32) -> ExposureBias {
    ExposureBias::from_ev(ev).expect("конечное значение")
}

fn open_page(screen: &mut Screen) {
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    let opened = screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
    assert_eq!(opened.outcome, ActionOutcome::Applied);
}

fn seconds(value: u8) -> TimerSeconds {
    TimerSeconds::try_from(value).expect("допустимые секунды")
}

// ---------------------------------------------------------------- вход, пауза камеры, охрана

#[test]
fn settings_item_in_the_shade_opens_the_page_and_closes_the_shade() {
    let mut screen = Screen::ready();
    assert_eq!(screen.state.camera_activity_wish(), CameraActivityWish::Live);
    assert!(
        screen.state.menu_tools().contains(&ToolId::Settings),
        "девятый пункт шторки"
    );

    open_page(&mut screen);

    assert_eq!(screen.state.settings_view().route().current(), Some(SettingsPage::Main));
    assert_eq!(screen.state.panel(), PanelState::Closed, "шторка под страницей закрыта");
    assert_eq!(
        screen.state.camera_activity_wish(),
        CameraActivityWish::PausedForSettings
    );
}

#[test]
fn closing_the_page_returns_to_a_live_camera_with_a_closed_shade() {
    let mut screen = Screen::ready();
    open_page(&mut screen);
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Choice(
        SettingItem::Flicker,
    )));
    assert_eq!(
        screen.state.camera_activity_wish(),
        CameraActivityWish::PausedForSettings
    );

    screen.step(ScreenAction::SettingsBackRequested);
    assert_eq!(
        screen.state.settings_view().route().current(),
        Some(SettingsPage::Main),
        "«назад» с подстраницы ведёт на главную"
    );
    assert_eq!(
        screen.state.camera_activity_wish(),
        CameraActivityWish::PausedForSettings
    );

    screen.step(ScreenAction::SettingsBackRequested);
    assert!(!screen.state.is_settings_page_open());
    assert_eq!(screen.state.camera_activity_wish(), CameraActivityWish::Live);
    assert_eq!(screen.state.panel(), PanelState::Closed);
    assert_eq!(screen.state.mode(), CaptureMode::Photo);
}

#[test]
fn shutter_and_volume_keys_do_nothing_while_the_page_is_open() {
    let mut screen = Screen::ready();
    open_page(&mut screen);

    let tap = screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    let key = screen.step(ScreenAction::VolumeKey {
        phase: crate::action::KeyPhase::Pressed,
        at: at_ms(1_100),
    });
    let released = screen.step(ScreenAction::VolumeKey {
        phase: crate::action::KeyPhase::Released,
        at: at_ms(1_200),
    });

    for transition in [&tap, &key, &released] {
        assert_eq!(transition.outcome, ActionOutcome::Rejected(Rejection::SettingsPageOpen));
        assert!(transition.effects.is_empty(), "снимка нет: {:?}", transition.effects);
    }
    assert_eq!(screen.state.shutter(), ShutterState::Idle);
}

#[test]
fn viewfinder_gestures_and_the_shade_are_ignored_while_the_page_is_open() {
    let mut screen = Screen::ready();
    open_page(&mut screen);

    let tap = screen.step(ScreenAction::ViewfinderTapped {
        point: ui_core::geometry::Point::new(200.0, 400.0),
        at: at_ms(1_000),
    });
    let menu = screen.step(ScreenAction::ControlsMenuOpenRequested);

    assert_eq!(tap.outcome, ActionOutcome::Rejected(Rejection::SettingsPageOpen));
    assert_eq!(menu.outcome, ActionOutcome::Rejected(Rejection::SettingsPageOpen));
    assert_eq!(screen.state.panel(), PanelState::Closed);
}

#[test]
fn opening_the_page_cancels_a_running_countdown() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Timer));
    screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Timer(
        TimerSetting::Seconds3,
    )));
    screen.step(ScreenAction::ControlsMenuCloseRequested);
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert!(screen.state.shutter().is_counting_down());
    screen.step(ScreenAction::ControlsMenuOpenRequested);

    screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));

    assert_eq!(
        screen.state.shutter(),
        ShutterState::Idle,
        "отсчёт не переживает паузу камеры"
    );
}

#[test]
fn unknown_or_closed_page_actions_are_rejected_without_changing_anything() {
    let mut screen = Screen::ready();
    let closed = screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Advanced));
    assert_eq!(closed.outcome, ActionOutcome::Rejected(Rejection::SettingsPageClosed));
    let closed_denoise = screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Denoise));
    assert_eq!(
        closed_denoise.outcome,
        ActionOutcome::Rejected(Rejection::SettingsPageClosed)
    );
    let back = screen.step(ScreenAction::SettingsBackRequested);
    assert_eq!(back.outcome, ActionOutcome::Rejected(Rejection::SettingsPageClosed));

    open_page(&mut screen);
    let switch_page = screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Choice(
        SettingItem::Haptics,
    )));
    assert_eq!(
        switch_page.outcome,
        ActionOutcome::Rejected(Rejection::UnknownSettingsPage)
    );
    assert_eq!(screen.state.settings_view().route().depth(), 1);
}

// ---------------------------------------------------------------- единый владелец

#[test]
fn a_page_change_goes_to_the_owner_and_the_value_comes_back_only_with_a_snapshot() {
    let mut screen = Screen::ready();
    open_page(&mut screen);

    let requested = screen.step(ScreenAction::SettingChangeRequested(SettingChange::Flicker(
        FlickerProtection::Mains50Hz,
    )));

    assert_eq!(
        requested.effects,
        vec![Effect::Settings(SettingChange::Flicker(FlickerProtection::Mains50Hz))]
    );
    assert!(
        screen.state.settings_view().snapshot().is_none(),
        "экран своего значения не завёл: до снимка ничего не поменялось"
    );

    screen.step(settings_facts(|s| s.exposure.flicker = FlickerProtection::Mains50Hz));
    let snapshot = screen.state.settings_view().snapshot().expect("снимок принят");
    assert_eq!(snapshot.settings.exposure.flicker, FlickerProtection::Mains50Hz);
}

#[test]
fn a_rejected_change_keeps_the_snapshot_value_and_plays_the_failure_haptic() {
    let mut screen = Screen::ready();
    screen.step(settings_facts(|s| s.exposure.ev_step = EvStep::Half));

    let rejected = screen.step(ScreenAction::SettingRejected(SettingRejected {
        item: SettingItem::TimerSlots,
        reason: RejectionReason::TimerSlotsNotIncreasing,
    }));

    assert_eq!(rejected.effects, vec![Effect::Haptic(HapticPattern::Error)]);
    assert_eq!(screen.state.settings_view().rejected_changes(), 1);
    assert_eq!(
        screen.state.exposure_config().step_ev,
        0.5,
        "значение из снимка не тронуто"
    );
}

// ---------------------------------------------------------------- сетка и уровень

#[test]
fn shade_grid_tap_asks_the_owner_and_the_grid_is_not_drawn_until_the_snapshot_confirms() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Grid));

    let tapped = screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Grid(Aid::On)));

    assert_eq!(tapped.effects, vec![Effect::Settings(SettingChange::Grid(Aid::On))]);
    assert!(!screen.state.settings_view().grid_is_on(), "до снимка сетки нет");

    screen.step(settings_facts(|s| s.aids.grid = Aid::On));
    assert!(screen.state.settings_view().grid_is_on());
    assert!(!screen.state.settings_view().level_is_on(), "уровень не затронут");
}

// ---------------------------------------------------------------- значения из снимка

#[test]
fn the_next_shot_takes_its_primary_format_from_the_snapshot() {
    let mut screen = Screen::ready();
    let heif = screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert_eq!(
        shot_format(&heif.effects),
        PrimaryFormat::Heif,
        "до снимка — умолчание конфига"
    );
    finish_capture(&mut screen);

    screen.step(settings_facts(|s| s.photo.format = PhotoFormat::Jpeg));
    let jpeg = screen.step(ScreenAction::ShutterTapped { at: at_ms(2_000) });

    assert_eq!(shot_format(&jpeg.effects), PrimaryFormat::Jpeg);
}

fn shot_format(effects: &[Effect]) -> PrimaryFormat {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Capture(shot) => Some(shot.primary_format),
            _ => None,
        })
        .expect("снимок запрошен")
}

fn finish_capture(screen: &mut Screen) {
    let ShutterState::Capturing { request } = screen.state.shutter() else {
        panic!("снимок должен идти: {:?}", screen.state.shutter());
    };
    screen.step(ScreenAction::CaptureFinished {
        request,
        outcome: crate::shutter::CaptureOutcome::Saved,
    });
}

#[test]
fn a_page_opened_during_an_in_flight_capture_keeps_the_camera_live_until_the_frames_are_secured() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    let ShutterState::Capturing { request } = screen.state.shutter() else {
        panic!("снимок должен идти: {:?}", screen.state.shutter());
    };

    open_page(&mut screen);
    assert!(screen.state.is_settings_page_open());
    assert_eq!(
        screen.state.camera_activity_wish(),
        CameraActivityWish::Live,
        "кадры ещё не захвачены: паузой провалили бы вспышку или серию"
    );

    screen.step(ScreenAction::CaptureSecured { request });
    assert_eq!(
        screen.state.camera_activity_wish(),
        CameraActivityWish::PausedForSettings,
        "кадры захвачены, сохранение камеры не требует"
    );
}

#[test]
fn a_page_opened_with_no_capture_pauses_the_camera_at_once() {
    let mut screen = Screen::ready();
    open_page(&mut screen);
    assert_eq!(
        screen.state.camera_activity_wish(),
        CameraActivityWish::PausedForSettings
    );
}

#[test]
fn timer_slots_from_the_snapshot_drive_the_countdown_length() {
    let mut screen = Screen::ready();
    screen.step(settings_facts(|s| {
        s.timer = settings_contract::TimerSlots::try_from(TimerSlotsDraft {
            short: seconds(2),
            medium: seconds(5),
            long: seconds(20),
        })
        .expect("порядок верный");
    }));
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Timer));
    screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Timer(
        TimerSetting::Seconds10,
    )));
    screen.step(ScreenAction::ControlsMenuCloseRequested);

    screen.step(ScreenAction::ShutterTapped { at: at_ms(10_000) });

    assert_eq!(
        screen.state.shutter(),
        ShutterState::Countdown { ends_at: at_ms(30_000) },
        "длинный слот — 20 с из снимка, а не 10 из конфига"
    );
}

#[test]
fn white_button_side_follows_the_snapshot() {
    let mut screen = Screen::ready();
    assert_eq!(screen.state.settings_view().white_button_side(), WhiteButtonSide::Right);

    screen.step(settings_facts(|s| s.white.button_side = ThumbSide::Left));

    assert_eq!(screen.state.settings_view().white_button_side(), WhiteButtonSide::Left);
}

#[test]
fn a_new_ev_step_requantizes_the_bias_and_tells_the_camera() {
    let mut screen = Screen::ready();
    // Первый снимок настроек: свежий экран заявляет взвод видео (в PHOTO — снятие, D1/P2); дальше — тема теста.
    screen.step(settings_facts(|_| {}));
    screen.step(ScreenAction::ExposureDragged {
        requested: bias(2.0 / 3.0),
        at: at_ms(0),
    });
    assert_eq!(screen.state.exposure().steps(), 2);

    let changed = screen.step(settings_facts(|s| s.exposure.ev_step = EvStep::Whole));

    assert_eq!(
        screen.state.exposure().steps(),
        1,
        "2/3 EV при шаге 1 EV округляется до одного шага"
    );
    assert_eq!(
        without_memory(&changed.effects),
        vec![Effect::Camera(ScreenCameraIntent::SetExposureBias(bias(1.0)))],
        "камера получает округлённое значение, иначе экран и камера разойдутся"
    );
    assert!(
        changed.effects.iter().any(|e| matches!(e, Effect::RememberShooting(_))),
        "EV изменился — память съёмки обновляется"
    );
}

#[test]
fn an_unchanged_bias_is_not_resent_when_only_the_step_name_changes() {
    let mut screen = Screen::ready();
    // Первый снимок настроек: свежий экран заявляет взвод видео (в PHOTO — снятие, D1/P2); дальше — тема теста.
    screen.step(settings_facts(|_| {}));
    screen.step(ScreenAction::ExposureDragged {
        requested: bias(1.0),
        at: at_ms(0),
    });

    let changed = screen.step(settings_facts(|s| s.exposure.ev_step = EvStep::Half));

    assert!(changed.effects.is_empty(), "1 EV остался 1 EV: {:?}", changed.effects);
    assert_eq!(screen.state.exposure().steps(), 2);
}

#[test]
fn a_wider_ev_range_lets_the_ruler_reach_plus_three_when_the_camera_allows() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::CameraFactsChanged(crate::facts::CameraFacts {
        exposure_range: ExposureRangeFact::Supported {
            min_ev: -4.0,
            max_ev: 4.0,
        },
        ..live_facts()
    }));
    assert_eq!(screen.state.exposure().limits().max_steps(), 6, "±2 по умолчанию");

    screen.step(settings_facts(|s| s.exposure.ev_range = EvRange::ThreeStops));
    assert_eq!(
        screen.state.exposure().limits().max_steps(),
        9,
        "+3 EV = 9 шагов по 1/3"
    );

    screen.step(ScreenAction::ExposureDragged {
        requested: bias(3.0),
        at: at_ms(0),
    });
    assert_eq!(screen.state.exposure().steps(), 9);
}

#[test]
fn a_narrower_range_pulls_the_bias_back_and_tells_the_camera() {
    let mut screen = Screen::ready();
    screen.step(settings_facts(|s| s.exposure.ev_range = EvRange::ThreeStops));
    screen.step(ScreenAction::ExposureDragged {
        requested: bias(3.0),
        at: at_ms(0),
    });

    let narrowed = screen.step(settings_facts(|s| s.exposure.ev_range = EvRange::TwoStops));

    assert_eq!(screen.state.exposure().steps(), 6);
    assert_eq!(
        without_memory(&narrowed.effects),
        vec![Effect::Camera(ScreenCameraIntent::SetExposureBias(bias(2.0)))]
    );
}

// ---------------------------------------------------------------- память съёмки

#[test]
fn changing_the_aspect_asks_to_remember_the_new_aspect() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Aspect));

    let changed = screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Aspect(
        AspectRatio::Square,
    )));

    let memory = remembered(&changed.effects);
    assert_eq!(memory.aspect, RememberedAspect::Square);
    assert_eq!(memory.raw, RememberedRaw::Off);
}

#[test]
fn toggling_raw_asks_to_remember_it_and_an_unchanged_choice_does_not() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::StripToolTapped(ToolId::Raw));
    assert_eq!(screen.state.settings().raw, RawCapture::On);

    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Raw));
    let same = screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Raw(RawCapture::On)));
    assert!(
        !same.effects.iter().any(|e| matches!(e, Effect::RememberShooting(_))),
        "значение не изменилось — помнить нечего"
    );

    let off = screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Raw(RawCapture::Off)));
    assert_eq!(remembered(&off.effects).raw, RememberedRaw::Off);
}

#[test]
fn dragging_exposure_asks_to_remember_the_new_bias() {
    let mut screen = Screen::ready();

    let dragged = screen.step(ScreenAction::ExposureDragged {
        requested: bias(1.0),
        at: at_ms(0),
    });

    assert!((remembered(&dragged.effects).exposure_bias.value() - 1.0).abs() < 1e-6);
}

fn remember_count(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::RememberShooting(_)))
        .count()
}

#[test]
fn turning_a_preserve_toggle_on_remembers_the_current_value_once() {
    let mut screen = Screen::ready();
    // Снимок с выключенными тумблерами уже принят; RAW включён до того, как человек включил «Сохранять RAW».
    screen.step(settings_facts(|_| {}));
    screen.step(ScreenAction::StripToolTapped(ToolId::Raw));
    assert_eq!(screen.state.settings().raw, RawCapture::On);

    let toggled = screen.step(settings_facts(|settings| settings.preserve.raw = Preserve::Keep));
    assert_eq!(
        remember_count(&toggled.effects),
        1,
        "ровно одна запись: {:?}",
        toggled.effects
    );
    assert_eq!(remembered(&toggled.effects).raw, RememberedRaw::On);

    let again = screen.step(settings_facts(|settings| settings.preserve.raw = Preserve::Keep));
    assert_eq!(remember_count(&again.effects), 0, "тумблер уже был включён");

    let off = screen.step(settings_facts(|_| {}));
    assert_eq!(
        remember_count(&off.effects),
        0,
        "выключение тумблера ничего не запоминает"
    );
}

#[test]
fn the_first_snapshot_with_a_kept_toggle_does_not_overwrite_the_stored_memory() {
    let mut screen = Screen::ready();
    let first = screen.step(settings_facts(|settings| settings.preserve.raw = Preserve::Keep));
    assert_eq!(
        remember_count(&first.effects),
        0,
        "на старте живое состояние умолчательное: запись затёрла бы сохранённое"
    );
}

fn remembered(effects: &[Effect]) -> settings_contract::ShootingMemory {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::RememberShooting(memory) => Some(*memory),
            _ => None,
        })
        .unwrap_or_else(|| panic!("RememberShooting не выдан: {effects:?}"))
}

#[test]
fn restoring_applies_aspect_raw_and_bias_without_asking_to_remember_them_again() {
    let mut screen = Screen::ready();

    let restored = screen.step(ScreenAction::ShootingRestored(RestoredShooting {
        aspect: Some(RememberedAspect::SixteenByNine),
        raw: Some(RememberedRaw::On),
        exposure_bias: Some(settings_contract::ExposureBiasEv::try_from(1.0).expect("EV")),
    }));

    assert_eq!(screen.state.settings().aspect, AspectRatio::SixteenByNine);
    assert_eq!(screen.state.settings().raw, RawCapture::On);
    assert_eq!(screen.state.exposure().steps(), 3);
    assert!(
        restored.effects.iter().any(|e| matches!(e, Effect::Viewfinder(_))),
        "рендер получает кадрирование восстановленного aspect: {:?}",
        restored.effects
    );
    assert!(
        restored
            .effects
            .contains(&Effect::Camera(ScreenCameraIntent::SetExposureBias(bias(1.0)))),
        "камера получает восстановленный EV"
    );
    assert!(
        !restored
            .effects
            .iter()
            .any(|e| matches!(e, Effect::RememberShooting(_))),
        "восстановление не пишет память обратно: {:?}",
        restored.effects
    );
}

#[test]
fn restoring_only_present_fields_leaves_the_rest_untouched_and_flash_and_timer_stay_off() {
    let mut screen = Screen::ready();

    screen.step(ScreenAction::ShootingRestored(RestoredShooting {
        raw: Some(RememberedRaw::On),
        ..RestoredShooting::default()
    }));

    assert_eq!(screen.state.settings().raw, RawCapture::On);
    assert_eq!(screen.state.settings().aspect, AspectRatio::FourByThree);
    assert_eq!(screen.state.exposure().steps(), 0);
    assert_eq!(screen.state.settings().flash, crate::settings::FlashMode::Off);
    assert_eq!(screen.state.settings().timer, TimerSetting::Off);
}

#[test]
fn an_empty_restore_changes_nothing() {
    let mut screen = Screen::ready();
    let restored = screen.step(ScreenAction::ShootingRestored(RestoredShooting::default()));
    assert!(restored.effects.is_empty(), "{:?}", restored.effects);
}
