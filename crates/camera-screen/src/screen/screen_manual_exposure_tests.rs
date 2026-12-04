//! Интеграционные тесты экрана для ручной выдержки и ISO (сессия 08e):
//! капля у затвора (противоположная сторона от `WhiteButtonSide`), подъём затвора при карточке,
//! одновременные шкалы выдержки и ISO, кнопки `Auto`, сброс долгим нажатием, скрытие «солнца» EV
//! в режиме `M` при сохранённом AF, укороченная капсула режимов и капсула выдержки в `CALIBRATE`.

use std::num::NonZeroU64;

use camera_contract::control::{Control, ExposureTime, Iso, ManualExposureAdjustment};
use settings_contract::ThumbSide;
use shell_contract::orientation::DeviceOrientation;
use shell_contract::touch::TouchPhase;
use ui_core::geometry::Point;
use ui_kit::tokens::{TextRoleKind, UiKitTokens};

use super::manual_exposure_targets::ManualExposureTouchTargets;
use super::screen_calibration_tests::calibrating_with;
use super::test_rig::{FRAME_MS, PX_PER_PT, Rig, WIDTH_PX, text_count_of};
use crate::action::ScreenAction;
use crate::calibration::{KnobsSide, SectionCard};
use crate::config::ScreenConfig;
use crate::effect::{Effect, ScreenCameraIntent};
use crate::facts::CameraFacts;
use crate::focus::FocusIndicator;
use crate::look_test_support::look_facts;
use crate::manual_exposure_facts::{ManualExposureFacts, ManualExposureRanges, ManualExposureSupport};
use crate::modes::CaptureMode;
use crate::state::{PanelState, ShutterVisibility};
use crate::test_support::{live_facts, settings_facts};
use crate::tools::ToolId;

fn shutter(ns: u64) -> ExposureTime {
    ExposureTime::from_nonzero_nanos(NonZeroU64::new(ns).expect("ненулевая выдержка"))
}

fn iso(value: u32) -> Iso {
    Iso::new(value).expect("ненулевой ISO")
}

fn supported_facts(shutter_ctrl: Control<ExposureTime>, iso_ctrl: Control<Iso>) -> CameraFacts {
    CameraFacts {
        manual_exposure: ManualExposureFacts {
            shutter_control: shutter_ctrl,
            iso_control: iso_ctrl,
            live_shutter: Some(shutter(16_666_667)),
            live_iso: Some(iso(400)),
            support: ManualExposureSupport::Supported(ManualExposureRanges {
                min_shutter: shutter(100_000),
                max_shutter: shutter(1_000_000_000),
                min_iso: iso(100),
                max_iso: iso(6400),
            }),
        },
        ..live_facts()
    }
}

fn setup_photo(white_side: ThumbSide, facts: CameraFacts) -> Rig {
    let mut rig = Rig::new();
    rig.screen.handle_action(ScreenAction::CameraFactsChanged(facts));
    rig.screen
        .handle_action(settings_facts(|s| s.white.button_side = white_side));
    rig.run(FRAME_MS);
    rig.effects();
    rig
}

fn targets(rig: &Rig) -> ManualExposureTouchTargets {
    rig.screen.manual_exposure_touch_targets().expect("раскладка есть")
}

fn camera_intents(effects: &[Effect]) -> Vec<ScreenCameraIntent> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Camera(intent) => Some(*intent),
            _ => None,
        })
        .collect()
}

fn long_press(rig: &mut Rig, point: Point, hold_ms: i64) {
    let start = rig.now_ms;
    rig.touch(TouchPhase::Began, point, start);
    let end = start + hold_ms;
    while rig.now_ms < end {
        rig.now_ms += FRAME_MS;
        rig.frame();
    }
    rig.touch(TouchPhase::Ended, point, rig.now_ms);
    rig.now_ms += 10;
    rig.frame();
}

#[test]
fn drop_always_sits_on_opposite_side_of_white_button() {
    let mut rig = setup_photo(ThumbSide::Right, supported_facts(Control::Auto, Control::Auto));
    let shutter_x = rig.screen.node_centers("shutter")[0].x;
    let white_right = rig.screen.white_touch_targets().expect("white").button.center().x;
    let manual_left = targets(&rig).button.center().x;
    assert!(white_right > shutter_x, "белое справа");
    assert!(manual_left < shutter_x, "выдержка слева при белом справа");

    rig.screen
        .handle_action(settings_facts(|s| s.white.button_side = ThumbSide::Left));
    rig.run(FRAME_MS);
    let white_left = rig.screen.white_touch_targets().expect("white").button.center().x;
    let manual_right = targets(&rig).button.center().x;
    assert!(white_left < shutter_x, "белое слева");
    assert!(manual_right > shutter_x, "выдержка справа при белом слева");
}

#[test]
fn photo_drop_opens_dual_ruler_card_raises_active_shutter_and_drives_shutter_iso_and_auto() {
    let mut rig = setup_photo(ThumbSide::Left, supported_facts(Control::Auto, Control::Auto));
    let drop = targets(&rig).button.center();
    rig.tap(drop);
    rig.run(700);
    rig.effects();

    assert_eq!(rig.screen.state().panel(), PanelState::Submenu(ToolId::ManualExposure));
    assert_eq!(
        rig.screen.state().shutter_visibility(),
        ShutterVisibility::RaisedAboveCard
    );

    // Обе кнопки Auto рисуются иконкой волшебной палочки (стиль ББ) слева от шкал; в AUTO — обе жёлтые.
    let card = targets(&rig).card.expect("карточка открыта");
    let list = rig.frame();
    let wand_colors: Vec<_> = list
        .leaf_items()
        .filter_map(|item| match item {
            ui_draw::draw_list::DrawItem::Icon(icon)
                if icon.icon == ui_draw::icons::IconId::MagicWand && icon.opacity.get() > 0.5 =>
            {
                Some((icon.color, icon.transform.tx))
            }
            _ => None,
        })
        .collect();
    let tokens = UiKitTokens::default();
    assert_eq!(wand_colors.len(), 2, "две иконки Auto в стиле ББ");
    assert!(
        wand_colors
            .iter()
            .all(|(color, tx)| *color == tokens.colors.focus_yellow && *tx < WIDTH_PX * 0.5),
        "в AUTO обе иконки жёлтые и стоят слева от линеек: {wand_colors:?}"
    );
    assert!(
        card.shutter_auto.x < card.shutter_ruler.min_x() && card.iso_auto.x < card.iso_ruler.min_x(),
        "цели касания Auto слева от обеих шкал"
    );

    // Затвор поднят над карточкой и остаётся рабочим.
    let shutter_node = rig.screen.node_centers("shutter")[0];
    rig.tap(shutter_node);
    let capture_effects = rig.effects();
    assert!(
        capture_effects.iter().any(|e| matches!(e, Effect::Capture(_))),
        "поднятый затвор обязан снимать при открытой карточке: {capture_effects:?}"
    );

    // Тянем шкалу выдержки и шкалу ISO.
    let s_center = card.shutter_ruler.center();
    rig.drag(s_center, Point::new(s_center.x + 60.0, s_center.y), 120);
    rig.run(FRAME_MS);
    let shutter_effects = camera_intents(&rig.effects());
    assert!(
        shutter_effects.iter().any(|i| matches!(
            i,
            ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Shutter {
                value: Control::Manual(_)
            })
        )),
        "тяга верхней шкалы должна менять выдержку: {shutter_effects:?}"
    );

    let i_center = card.iso_ruler.center();
    rig.drag(i_center, Point::new(i_center.x - 60.0, i_center.y), 120);
    rig.run(FRAME_MS);
    let iso_effects = camera_intents(&rig.effects());
    assert!(
        iso_effects.iter().any(|i| matches!(
            i,
            ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Iso {
                value: Control::Manual(_)
            })
        )),
        "тяга нижней шкалы должна менять ISO: {iso_effects:?}"
    );

    // Кнопка Auto выдержки и кнопка Auto ISO.
    rig.tap(card.shutter_auto);
    let sa_effects = camera_intents(&rig.effects());
    assert!(
        sa_effects.contains(&ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Shutter {
            value: Control::Auto
        }))
    );

    rig.tap(card.iso_auto);
    let ia_effects = camera_intents(&rig.effects());
    assert!(
        ia_effects.contains(&ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Iso {
            value: Control::Auto
        }))
    );

    // Закрытие по «×» и сброс обеих осей долгим нажатием на каплю.
    rig.tap(card.close);
    rig.run(700);
    rig.effects();
    assert_eq!(rig.screen.state().panel(), PanelState::Closed);

    let resting_drop = targets(&rig).button.center();
    long_press(&mut rig, resting_drop, 650);
    let lp_effects = camera_intents(&rig.effects());
    assert!(lp_effects.contains(&ScreenCameraIntent::AdjustExposure(
        ManualExposureAdjustment::ResetToAuto
    )));
    assert_eq!(
        rig.screen.state().panel(),
        PanelState::Closed,
        "долгое нажатие не открывает карточку"
    );
    assert_eq!(rig.screen.diagnostics().invalid_manual_exposure_values, 0);
}

#[test]
fn m_mode_hides_sun_ev_slider_while_tap_still_focuses() {
    let mut rig = setup_photo(
        ThumbSide::Left,
        supported_facts(Control::Manual(shutter(10_000_000)), Control::Manual(iso(800))),
    );
    let center = Point::new(f64::from(WIDTH_PX) / (2.0 * f64::from(PX_PER_PT)), 300.0);
    rig.tap(center);
    rig.run(120);
    assert!(matches!(
        rig.screen.state().focus().indicator(),
        FocusIndicator::Shown { .. }
    ));

    // В режиме M вертикальный пан справа от рамки (где стояло бы солнце EV) игнорируется и SetExposureBias не шлётся.
    let focus_tokens = UiKitTokens::default().focus;
    let sun_spot = Point::new(
        center.x + focus_tokens.frame_width_pt * 0.5 + focus_tokens.sun_offset_right_of_frame_pt,
        center.y - focus_tokens.sun_offset_above_center_pt,
    );
    rig.touch(TouchPhase::Began, sun_spot, rig.now_ms);
    rig.now_ms += 40;
    rig.touch(TouchPhase::Moved, Point::new(sun_spot.x, sun_spot.y - 80.0), rig.now_ms);
    rig.now_ms += 40;
    rig.touch(TouchPhase::Ended, Point::new(sun_spot.x, sun_spot.y - 80.0), rig.now_ms);
    rig.run(2 * FRAME_MS);
    let effects = camera_intents(&rig.effects());
    assert!(
        !effects
            .iter()
            .any(|i| matches!(i, ScreenCameraIntent::SetExposureBias(_))),
        "в режиме M движение ползунка EV не должно слать SetExposureBias: {effects:?}"
    );
}

#[test]
fn calibrate_exposure_capsule_and_trimmed_mode_capsule_work_in_portrait_and_landscape() {
    for orientation in [
        DeviceOrientation::Portrait,
        DeviceOrientation::LandscapeLeft,
        DeviceOrientation::LandscapeRight,
    ] {
        let mut config = ScreenConfig::default();
        config.calibration.layout.knobs_side = KnobsSide::Left;
        let mut rig = calibrating_with(config, look_facts(), orientation);
        rig.screen
            .handle_action(ScreenAction::CameraFactsChanged(supported_facts(
                Control::Manual(shutter(20_000_000)),
                Control::Auto,
            )));
        rig.run(2 * FRAME_MS);
        rig.effects();

        // На экране нарисованы режим `S` и выдержка `1/50`.
        let list = rig.frame();
        assert_eq!(text_count_of(list, "S", TextRoleKind::StripUnit), 1, "{orientation:?}");
        assert_eq!(
            text_count_of(list, "1/50", TextRoleKind::StripValue),
            1,
            "{orientation:?}"
        );

        // Тап по капсуле выдержки открывает общую карточку в CALIBRATE.
        let targets = rig.screen.calibration_touch_targets().expect("цели раздела");
        let capsule = targets.exposure_capsule.expect("капсула выдержки");
        rig.tap(capsule);
        rig.run(600);
        rig.effects();
        assert_eq!(
            rig.screen.state().calibration().card(),
            SectionCard::ManualExposure,
            "{orientation:?}"
        );

        // Двигаем шкалу выдержки в разделе.
        let shutter_ruler = rig.screen.node_centers("manual_shutter_ruler")[0];
        let end_pt = match orientation {
            DeviceOrientation::Portrait => Point::new(shutter_ruler.x + 50.0, shutter_ruler.y),
            DeviceOrientation::LandscapeLeft => Point::new(shutter_ruler.x, shutter_ruler.y + 50.0),
            DeviceOrientation::LandscapeRight => Point::new(shutter_ruler.x, shutter_ruler.y - 50.0),
            DeviceOrientation::PortraitUpsideDown => Point::new(shutter_ruler.x - 50.0, shutter_ruler.y),
        };
        rig.drag(shutter_ruler, end_pt, 120);
        rig.run(FRAME_MS);
        let drag_intents = camera_intents(&rig.effects());
        assert!(
            drag_intents.iter().any(|i| matches!(
                i,
                ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Shutter {
                    value: Control::Manual(_)
                })
            )),
            "{orientation:?}: шкала в разделе должна слать AdjustExposure: {drag_intents:?}"
        );

        // Закрываем карточку и проверяем, что тап по левому краю укороченной капсулы режимов («PHOTO») возвращает в PHOTO.
        rig.act(ScreenAction::ControlsMenuCloseRequested);
        rig.run(600);
        assert_eq!(rig.screen.state().calibration().card(), SectionCard::Closed);

        let cal_layout = *rig.screen.state().calibration().layout().expect("layout");
        let full_capsule_w = ScreenConfig::default().widgets.bottom.capsule_width_pt;
        let eye_photo_point = Point::new(
            cal_layout.carousel_center().x - full_capsule_w * 0.35,
            cal_layout.carousel_center().y,
        );
        let photo_tap = cal_layout.eye_point_on_surface(eye_photo_point);
        rig.tap(photo_tap);
        rig.run(120);
        assert_eq!(
            rig.screen.state().mode(),
            CaptureMode::Photo,
            "{orientation:?}: тап по левому краю укороченной капсулы должен переключить на PHOTO"
        );
    }
}
