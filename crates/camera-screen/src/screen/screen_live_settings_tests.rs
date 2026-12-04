//! Настройки с моментом применения «сразу» и «со следующего снимка» на живом экране: новый снимок приходит
//! БЕЗ перестройки сцены, и результат (рисунок, подписи, зоны касания, эффекты) обязан поменяться уже на
//! следующем кадре. Класс дефекта: значение, считанное при построении виджета и не обновляемое после.

use settings_contract::{Aid, EvRange, ThumbSide, TimerSeconds, TimerSlots, TimerSlotsDraft};
use shell_contract::gravity::GravityVector;
use ui_core::geometry::Point;
use ui_kit::tokens::TextRoleKind;

use super::test_rig::*;
use super::white_test_support::*;
use crate::action::ScreenAction;
use crate::settings::TimerSetting;
use crate::state::PanelState;
use crate::test_support::settings_facts;
use crate::tools::{ToolId, ToolOption};

const WHITE_CARD: PanelState = PanelState::Submenu(ToolId::White);
/// Диаметр кнопки белого, pt.
const BUTTON_DIAMETER_PT: f64 = 44.0;

/// Нарисована ли стеклянная кнопка и подпись единицы «K» белого с центром по x ≈ `center_x_pt`.
fn white_button_drawn_at(rig: &Rig, center_x_pt: f64) -> bool {
    let has_circle = element_members(&rig.last).into_iter().any(|(geometry, x, _)| {
        matches!(
            geometry,
            ui_draw::shape::ShapeGeometry::Circle { diameter }
                if (diameter - px(BUTTON_DIAMETER_PT)).abs() < 1.0 && (x - px(center_x_pt)).abs() < 1.0
        )
    });
    let has_kelvin_unit = texts_of(&rig.last, crate::white_display::KELVIN_UNIT, TextRoleKind::StripUnit)
        .into_iter()
        .any(|text| (text.transform.tx - px(center_x_pt)).abs() < px(20.0));
    has_circle && has_kelvin_unit
}

#[test]
fn white_button_side_change_moves_the_drawn_button_and_its_touch_zone_without_a_rebuild() {
    let mut rig = Rig::new();
    rig.act(settings_facts(|s| s.white.button_side = ThumbSide::Right));
    rig.run(300);
    let shutter = rig.shutter_center();
    let right_spot = Point::new(shutter.x + 92.0, shutter.y);
    let left_spot = Point::new(shutter.x - 92.0, shutter.y);
    assert!(white_button_drawn_at(&rig, right_spot.x), "справа нарисована");
    rig.tap(right_spot);
    rig.run(700);
    assert_eq!(rig.screen.state().panel(), WHITE_CARD, "тап справа открывает карточку");
    rig.act(ScreenAction::WhiteButtonTapped);
    rig.run(700);
    assert_ne!(rig.screen.state().panel(), WHITE_CARD, "карточка закрыта");

    // Новый снимок без пересоздания экрана: размер поверхности тот же, сцена не перестраивается.
    rig.act(settings_facts(|s| s.white.button_side = ThumbSide::Left));
    rig.run(300);
    assert!(white_button_drawn_at(&rig, left_spot.x), "слева нарисована");
    assert!(!white_button_drawn_at(&rig, right_spot.x), "справа больше нет");
    assert!(
        (targets(&rig).button.center().x - left_spot.x).abs() < 1e-6,
        "цель касаний слева"
    );

    rig.tap(right_spot);
    rig.run(700);
    assert_eq!(
        rig.screen.state().panel(),
        PanelState::Submenu(ToolId::ManualExposure),
        "справа теперь кнопка выдержки/ISO, а не белого"
    );
    rig.act(ScreenAction::ManualExposureButtonTapped);
    rig.run(700);
    assert_eq!(rig.screen.state().panel(), PanelState::Closed);

    rig.tap(left_spot);
    rig.run(700);
    assert_eq!(rig.screen.state().panel(), WHITE_CARD, "тап слева открывает карточку");
}

#[test]
fn level_toggle_from_a_snapshot_draws_or_removes_the_level_line_on_the_next_frame() {
    let mut rig = Rig::new();
    let tilt = 12.0_f32.to_radians();
    rig.act(ScreenAction::GravityChanged(GravityVector {
        x: -9.81 * tilt.sin(),
        y: 9.81 * tilt.cos(),
        z: 0.0,
    }));
    rig.run(100);
    let without = rig.last.leaf_items().count();
    rig.act(settings_facts(|s| s.aids.level = Aid::On));
    rig.run(100);
    assert_eq!(rig.last.leaf_items().count(), without + 1, "линия уровня появилась");
    rig.act(settings_facts(|_| {}));
    rig.run(100);
    assert_eq!(rig.last.leaf_items().count(), without, "и исчезла");
}

#[test]
fn ev_range_from_a_snapshot_lets_the_live_exposure_drag_reach_plus_three() {
    let mut rig = Rig::new();
    rig.act(settings_facts(|s| s.exposure.ev_range = EvRange::TwoStops));
    rig.act(ScreenAction::ExposureDragged {
        requested: camera_contract::control::ExposureBias::from_ev(3.0).expect("EV"),
        at: ms(rig.now_ms),
    });
    rig.run(100);
    assert!(
        (rig.screen
            .state()
            .exposure()
            .bias(&rig.screen.state().exposure_config())
            .ev()
            - 2.0)
            .abs()
            < 1e-6
    );

    rig.act(settings_facts(|s| s.exposure.ev_range = EvRange::ThreeStops));
    rig.run(100);
    rig.act(ScreenAction::ExposureDragged {
        requested: camera_contract::control::ExposureBias::from_ev(3.0).expect("EV"),
        at: ms(rig.now_ms),
    });
    rig.run(100);
    assert!(
        (rig.screen
            .state()
            .exposure()
            .bias(&rig.screen.state().exposure_config())
            .ev()
            - 3.0)
            .abs()
            < 1e-6
    );
}

fn slots(short: u8, medium: u8, long: u8) -> TimerSlots {
    let seconds = |value| TimerSeconds::try_from(value).expect("секунды");
    TimerSlots::try_from(TimerSlotsDraft {
        short: seconds(short),
        medium: seconds(medium),
        long: seconds(long),
    })
    .expect("порядок")
}

#[test]
fn timer_slots_from_a_snapshot_change_the_top_bar_badge_and_the_open_card_without_a_rebuild() {
    let mut rig = Rig::new();
    // Таймер включён на коротком слоте: значок в верхнем ряду показывает его секунды.
    rig.act(ScreenAction::ControlsMenuOpenRequested);
    rig.act(ScreenAction::ControlsItemSelected(ToolId::Timer));
    rig.act(ScreenAction::SubmenuOptionSelected(ToolOption::Timer(
        TimerSetting::Seconds3,
    )));
    rig.run(700);
    assert!(
        text_count_of(&rig.last, "3", TextRoleKind::Caption) > 0,
        "подпись «3» в верхнем ряду"
    );

    rig.act(settings_facts(|s| s.timer = slots(2, 5, 20)));
    rig.run(300);
    assert!(
        text_count_of(&rig.last, "2", TextRoleKind::Caption) > 0,
        "подпись обновилась до «2»"
    );
    assert_eq!(text_count_of(&rig.last, "3", TextRoleKind::Caption), 0);
}
