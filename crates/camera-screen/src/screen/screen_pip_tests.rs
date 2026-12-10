//! Арена жестов `Stage` для плавающей карточки `Dual-Cam` PiP (`PipTouchWidget`).
//!
//! Проверяет сквозные касания по сцене: одиночный тап по карточке PiP не проваливается в фокус
//! видоискателя, двойной тап меняет камеры местами, перетаскивание двигает карточку без смены
//! режима/шторки, а щипок двумя пальцами меняет её масштаб (`18%..45%`) без зума основной камеры.

use shell_contract::touch::TouchPhase;
use ui_core::geometry::Point;
use video_contract::{DualCamWindowSource, MIN_PIP_SCALE};

use super::test_rig::{FRAME_MS, Rig};
use crate::action::ScreenAction;
use crate::effect::{DualCamRenderIntent, Effect, ScreenCameraIntent};

fn pip_center(rig: &Rig) -> Point {
    rig.screen
        .state()
        .pip_rect_in_surface()
        .expect("карточка PiP должна быть активна")
        .center()
}

#[test]
fn stage_touch_on_pip_absorbs_tap_and_handles_double_tap_drag_and_pinch() {
    let mut rig = Rig::new();
    rig.act(ScreenAction::DualCamToggled(video_contract::DualCamToggle::On));
    rig.frame();
    let _ = rig.effects();

    // 1. Одиночный тап по центру PiP не порождает `FocusAndExposeAt`.
    let center = pip_center(&rig);
    rig.tap(center);
    // Подождём окно двойного тапа, чтобы одиночный тап разрешился окончательно.
    rig.run(350);
    let effects_after_single_tap = rig.effects();
    assert!(
        !effects_after_single_tap
            .iter()
            .any(|e| matches!(e, Effect::Camera(ScreenCameraIntent::FocusAndExposeAt(_)))),
        "одиночный тап по карточке PiP провалился в фокус фона: {effects_after_single_tap:?}"
    );

    // 2. Двойной тап по карточке PiP свапает `FrontInPip -> RearInPip`.
    let center = pip_center(&rig);
    let t0 = rig.now_ms;
    rig.touch(TouchPhase::Began, center, t0);
    rig.touch(TouchPhase::Ended, center, t0 + 30);
    rig.run(40);
    let t1 = rig.now_ms;
    rig.touch(TouchPhase::Began, center, t1);
    rig.touch(TouchPhase::Ended, center, t1 + 30);
    rig.run(FRAME_MS);
    let swap_effects = rig.effects();
    assert_eq!(
        rig.screen.state().pip().geometry().window_source,
        DualCamWindowSource::RearInPip
    );
    assert!(swap_effects.iter().any(|e| matches!(
        e,
        Effect::UpdateDualCamRender(DualCamRenderIntent { pip, .. })
            if pip.window_source == DualCamWindowSource::RearInPip
    )));

    // 3. Перетаскивание по диагонали двигает центр карточки и не меняет режим съёмки.
    let from = pip_center(&rig);
    let start_x = rig.screen.state().pip().geometry().center_x.value();
    let start_y = rig.screen.state().pip().geometry().center_y.value();
    let to = Point::new(from.x - 100.0, from.y + 120.0);
    rig.drag(from, to, 120);
    rig.run(450);
    let moved_x = rig.screen.state().pip().geometry().center_x.value();
    let moved_y = rig.screen.state().pip().geometry().center_y.value();
    assert!(moved_x < start_x - 0.05, "moved_x={moved_x}, start_x={start_x}");
    assert!(moved_y > start_y + 0.05, "moved_y={moved_y}, start_y={start_y}");

    // 4. Сведение двух пальцев внутри увеличенной до ~45% карточки уменьшает её без зума основной камеры.
    rig.act(ScreenAction::PipPinchBegan {
        at: super::test_rig::ms(rig.now_ms),
    });
    rig.act(ScreenAction::PipPinchChanged {
        scale: 1.5,
        at: super::test_rig::ms(rig.now_ms),
    });
    rig.act(ScreenAction::PipPinchEnded {
        at: super::test_rig::ms(rig.now_ms),
    });
    rig.frame();
    let _ = rig.effects();

    let center = pip_center(&rig);
    let p0_start = Point::new(center.x - 36.0, center.y);
    let p1_start = Point::new(center.x + 36.0, center.y);
    let p0_end = Point::new(center.x - 14.0, center.y);
    let p1_end = Point::new(center.x + 14.0, center.y);
    rig.touch_pointer(0, TouchPhase::Began, p0_start, rig.now_ms);
    rig.touch_pointer(1, TouchPhase::Began, p1_start, rig.now_ms);
    rig.run(FRAME_MS);
    rig.touch_pointer(0, TouchPhase::Moved, p0_end, rig.now_ms);
    rig.touch_pointer(1, TouchPhase::Moved, p1_end, rig.now_ms);
    rig.run(FRAME_MS);
    rig.touch_pointer(0, TouchPhase::Ended, p0_end, rig.now_ms);
    rig.touch_pointer(1, TouchPhase::Ended, p1_end, rig.now_ms);
    rig.run(FRAME_MS);

    let pinch_effects = rig.effects();
    assert!(
        !pinch_effects.iter().any(|e| matches!(e, Effect::Lens(_))),
        "щипок на карточке PiP не должен менять зум основной камеры"
    );
    let final_scale = rig.screen.state().pip().geometry().width_fraction.value();
    assert!(
        (MIN_PIP_SCALE..0.30).contains(&final_scale),
        "ожидалось уменьшение масштаба PiP щипком (MIN_PIP_SCALE..0.30), получили {final_scale}"
    );
}
