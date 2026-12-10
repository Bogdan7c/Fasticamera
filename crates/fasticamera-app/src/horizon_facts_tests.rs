//! Тесты фактов горизонта для экрана: маппер типов и наблюдатель за статусом рендера.

use std::sync::Arc;

use camera_screen::{HorizonLeveling, HorizonReferenceState, VideoHorizonFacts as ScreenHorizonFacts};
use render_loop::viewfinder::{
    AppliedDisplayRoll, HorizonLeveling as RenderLeveling, HorizonReport, VideoHorizonFacts as RenderHorizonFacts,
    VideoPathPhase, VideoProbeSinkDiagnostics,
};

use super::*;
use crate::gpu_services::{RenderStatusSource, ValidationState};
use crate::gpu_test_support::{FakeRenderStatus, presenting_status};

const DEGREE: f64 = std::f64::consts::PI / 180.0;

fn level_facts(counter_rotation_rad: f64) -> RenderHorizonFacts {
    RenderHorizonFacts {
        counter_rotation_rad,
        file_tilt_rad: Some(0.0),
        leveling: RenderLeveling::Level,
        missing_reference: false,
    }
}

fn at_limit_facts(counter_rotation_rad: f64, residual_deg: f64) -> RenderHorizonFacts {
    RenderHorizonFacts {
        counter_rotation_rad,
        file_tilt_rad: Some(residual_deg * DEGREE),
        leveling: RenderLeveling::AtLimit {
            residual_roll_rad: residual_deg * DEGREE,
        },
        missing_reference: false,
    }
}

fn applied(screen_clockwise_rad: f64) -> AppliedDisplayRoll {
    AppliedDisplayRoll {
        screen_clockwise_rad: screen_clockwise_rad as f32,
        zoom: 1.2,
    }
}

#[test]
fn a_level_frame_maps_to_level_facts_with_the_roll_that_reached_the_display() {
    let render = level_facts(10.0 * DEGREE);
    let mapped = screen_horizon_facts(&render, Some(&applied(10.0 * DEGREE))).expect("факты пригодны");
    assert_eq!(mapped.leveling, HorizonLeveling::Level);
    assert_eq!(mapped.reference, HorizonReferenceState::Available);
    assert!((f64::from(mapped.counter_rotation_rad) - 10.0 * DEGREE).abs() < 1e-6);
    assert_eq!(mapped.file_tilt_rad, Some(0.0));
}

#[test]
fn an_at_limit_frame_keeps_the_signed_residual_as_f32() {
    let render = at_limit_facts(-0.2, 7.5);
    let mapped = screen_horizon_facts(&render, Some(&applied(-0.2))).expect("факты пригодны");
    match mapped.leveling {
        HorizonLeveling::AtLimit { residual_roll_rad } => {
            assert!(
                (f64::from(residual_roll_rad) - 7.5 * DEGREE).abs() < 1e-6,
                "остаток дошёл со знаком"
            );
        }
        HorizonLeveling::Level => panic!("предел превратился в «ровно»"),
    }
    assert!((f64::from(mapped.file_tilt_rad.expect("наклон есть")) - 7.5 * DEGREE).abs() < 1e-6);
}

#[test]
fn a_missing_reference_is_its_own_state_not_level() {
    let render = RenderHorizonFacts {
        counter_rotation_rad: 0.0,
        file_tilt_rad: None,
        leveling: RenderLeveling::Level,
        missing_reference: true,
    };
    let mapped = screen_horizon_facts(&render, None).expect("факты пригодны");
    assert_eq!(mapped.reference, HorizonReferenceState::Missing);
    assert_eq!(mapped.file_tilt_rad, None, "наклон без опоры не выдумывается");
}

#[test]
fn a_display_without_roll_reports_no_rotation_of_the_file_frame() {
    // Dual-Cam или удержанный кадр: рендер горизонт посчитал, но на экран ничего не повернул.
    let mapped = screen_horizon_facts(&level_facts(0.3), None).expect("факты пригодны");
    assert_eq!(
        mapped.counter_rotation_rad, 0.0,
        "индикатор не врёт о повороте, которого нет"
    );
}

#[test]
fn a_mirrored_display_flips_the_tilt_and_residual_signs_but_not_a_straight_one() {
    let render = at_limit_facts(0.3, 5.0);
    // Показ с зеркалом: компоновщик получил угол с обратным знаком.
    let mirrored = screen_horizon_facts(&render, Some(&applied(-0.3))).expect("факты пригодны");
    assert!(mirrored.file_tilt_rad.expect("наклон есть") < 0.0);
    assert!(matches!(
        mirrored.leveling,
        HorizonLeveling::AtLimit { residual_roll_rad } if residual_roll_rad < 0.0
    ));
    assert!(
        mirrored.counter_rotation_rad < 0.0,
        "угол показа берётся ровно как отдан компоновщику"
    );
    let straight = screen_horizon_facts(&render, Some(&applied(0.3))).expect("факты пригодны");
    assert!(straight.file_tilt_rad.expect("наклон есть") > 0.0);
    assert!(matches!(
        straight.leveling,
        HorizonLeveling::AtLimit { residual_roll_rad } if residual_roll_rad > 0.0
    ));
}

#[test]
fn display_mirror_detection_needs_a_noticeable_opposite_angle() {
    assert_eq!(DisplayMirror::of(0.3, Some(&applied(-0.3))), DisplayMirror::Mirrored);
    assert_eq!(DisplayMirror::of(0.3, Some(&applied(0.3))), DisplayMirror::Straight);
    assert_eq!(DisplayMirror::of(0.3, None), DisplayMirror::Straight);
    assert_eq!(
        DisplayMirror::of(0.0, Some(&applied(0.0))),
        DisplayMirror::Straight,
        "нулевой угол знака не имеет"
    );
}

#[test]
fn facts_with_a_non_finite_angle_are_rejected_instead_of_reaching_the_screen() {
    assert_eq!(
        screen_horizon_facts(&level_facts(f64::NAN), Some(&applied(f64::NAN))),
        None
    );
    let mut render = at_limit_facts(0.1, 3.0);
    render.leveling = RenderLeveling::AtLimit {
        residual_roll_rad: f64::INFINITY,
    };
    assert_eq!(screen_horizon_facts(&render, Some(&applied(0.1))), None);
}

fn render_with(
    phase: VideoPathPhase,
    horizon: Option<RenderHorizonFacts>,
    roll: Option<AppliedDisplayRoll>,
) -> Arc<FakeRenderStatus> {
    let render = FakeRenderStatus::live(presenting_status(), ValidationState::Disabled);
    publish(&render, phase, horizon, roll);
    render
}

/// Рендер публикует на доску новую диагностику видеопробы: отчёт собирается ТЕМ ЖЕ кодом рендера, что и в потоке
/// (`HorizonReport::from_probe`), поэтому «путь снят» и «стабилизатор фактов не дал» значат здесь то же, что на телефоне.
fn publish(
    render: &FakeRenderStatus,
    phase: VideoPathPhase,
    horizon: Option<RenderHorizonFacts>,
    roll: Option<AppliedDisplayRoll>,
) {
    let probe = VideoProbeSinkDiagnostics {
        phase,
        horizon,
        display_roll: roll,
        ..VideoProbeSinkDiagnostics::default()
    };
    render
        .horizon_facts_board()
        .publish(HorizonReport::from_probe(Some(&probe)));
}

fn expected(render: &RenderHorizonFacts, roll: &AppliedDisplayRoll) -> ScreenHorizonFacts {
    screen_horizon_facts(render, Some(roll)).expect("факты пригодны")
}

#[test]
fn the_watcher_reports_each_change_once_and_follows_what_render_published() {
    let first = at_limit_facts(0.2, 6.0);
    let roll = applied(0.2);
    let render = render_with(VideoPathPhase::Armed, Some(first), Some(roll));
    let mut watcher = HorizonFactsWatcher::new(render.horizon_facts_board());
    assert_eq!(
        watcher.poll(HorizonIndicator::Wanted),
        HorizonFactsUpdate::Facts(expected(&first, &roll))
    );
    for _ in 0..10 {
        assert_eq!(
            watcher.poll(HorizonIndicator::Wanted),
            HorizonFactsUpdate::Unchanged,
            "то же значение второй раз не отправляется"
        );
    }
    // Рендер сообщил другое — отправляется именно оно (значение дошло из рендера, а не залипло).
    let second = level_facts(0.2);
    publish(&render, VideoPathPhase::Armed, Some(second), Some(roll));
    assert_eq!(
        watcher.poll(HorizonIndicator::Wanted),
        HorizonFactsUpdate::Facts(expected(&second, &roll))
    );
    assert_eq!(watcher.counters().facts_sent, 2);
    assert_eq!(watcher.counters().lost_sent, 0);
}

#[test]
fn facts_are_lost_when_the_path_is_disarmed_the_render_is_gone_or_the_indicator_is_not_wanted() {
    let facts = level_facts(0.1);
    let roll = applied(0.1);
    let render = render_with(VideoPathPhase::Recording, Some(facts), Some(roll));
    let mut watcher = HorizonFactsWatcher::new(render.horizon_facts_board());
    assert!(matches!(
        watcher.poll(HorizonIndicator::Wanted),
        HorizonFactsUpdate::Facts(_)
    ));

    // Путь снят: рендер мог оставить старые факты в статусе, экрану они уже не нужны.
    publish(&render, VideoPathPhase::Disarmed, Some(facts), Some(roll));
    assert_eq!(watcher.poll(HorizonIndicator::Wanted), HorizonFactsUpdate::Lost);
    assert_eq!(
        watcher.poll(HorizonIndicator::Wanted),
        HorizonFactsUpdate::Unchanged,
        "потеря сообщается один раз"
    );

    // Путь вернулся — факты снова идут; индикатор не нужен — «факты потеряны» ровно один раз.
    publish(&render, VideoPathPhase::Armed, Some(facts), Some(roll));
    assert!(matches!(
        watcher.poll(HorizonIndicator::Wanted),
        HorizonFactsUpdate::Facts(_)
    ));
    assert_eq!(watcher.poll(HorizonIndicator::NotWanted), HorizonFactsUpdate::Lost);
    assert_eq!(watcher.poll(HorizonIndicator::NotWanted), HorizonFactsUpdate::Unchanged);

    // Стабилизации нет (рендер не публикует факты): тоже потеря.
    publish(&render, VideoPathPhase::Armed, None, None);
    assert_eq!(
        watcher.poll(HorizonIndicator::Wanted),
        HorizonFactsUpdate::Unchanged,
        "экран уже знает «нет»"
    );
}

#[test]
fn an_unavailable_render_and_a_silent_watcher_never_produce_facts() {
    let mut gone = HorizonFactsWatcher::new(FakeRenderStatus::unavailable("рендер не поднялся").horizon_facts_board());
    assert_eq!(gone.poll(HorizonIndicator::Wanted), HorizonFactsUpdate::Unchanged);
    let mut silent = HorizonFactsWatcher::silent();
    assert_eq!(silent.poll(HorizonIndicator::Wanted), HorizonFactsUpdate::Unchanged);
    assert_eq!(silent.counters(), HorizonFactsCounters::default());
}

#[test]
fn a_non_finite_frame_is_counted_and_makes_the_facts_lost() {
    let good = level_facts(0.1);
    let roll = applied(0.1);
    let render = render_with(VideoPathPhase::Armed, Some(good), Some(roll));
    let mut watcher = HorizonFactsWatcher::new(render.horizon_facts_board());
    assert!(matches!(
        watcher.poll(HorizonIndicator::Wanted),
        HorizonFactsUpdate::Facts(_)
    ));
    let mut broken = level_facts(0.1);
    broken.file_tilt_rad = Some(f64::NAN);
    publish(&render, VideoPathPhase::Armed, Some(broken), Some(roll));
    assert_eq!(watcher.poll(HorizonIndicator::Wanted), HorizonFactsUpdate::Lost);
    assert_eq!(watcher.counters().non_finite_dropped, 1);
}

#[test]
fn the_watcher_never_takes_the_full_render_status_in_a_steady_horizon_session() {
    let first = at_limit_facts(0.2, 6.0);
    let roll = applied(0.2);
    let render = render_with(VideoPathPhase::Armed, Some(first), Some(roll));
    let mut watcher = HorizonFactsWatcher::new(render.horizon_facts_board());
    for frame in 0..120 {
        let update = watcher.poll(HorizonIndicator::Wanted);
        assert_eq!(
            update == HorizonFactsUpdate::Unchanged,
            frame > 0,
            "факты уходят экрану один раз, дальше кадры тихие"
        );
    }
    // Рендер сменил факты — они доходят, и всё это без единого полного снимка статуса (клон под замком на каждый кадр).
    publish(&render, VideoPathPhase::Armed, Some(level_facts(0.2)), Some(roll));
    assert!(matches!(
        watcher.poll(HorizonIndicator::Wanted),
        HorizonFactsUpdate::Facts(_)
    ));
    assert_eq!(
        render.observe_count(),
        0,
        "наблюдатель читает узкую доску, а не `observe()`"
    );
}

#[test]
fn the_display_zoom_of_the_applied_roll_reaches_the_screen_and_a_display_without_roll_has_none() {
    let rolled = screen_horizon_facts(&level_facts(0.2), Some(&applied(0.2))).expect("факты пригодны");
    assert!(
        (rolled.display_zoom - 1.2).abs() < 1e-6,
        "увеличение компоновщика дошло до экрана"
    );
    let straight = screen_horizon_facts(&level_facts(0.2), None).expect("факты пригодны");
    assert_eq!(straight.display_zoom, 1.0, "без поворота на экране нет и увеличения");
}

#[test]
fn the_screen_tap_math_agrees_with_what_the_compositor_actually_shows() {
    // Перевод тапа в кадр (camera-screen) обязан совпасть с эталоном шейдера (gpu-vulkan) — иначе знак или увеличение
    // разошлись бы молча: экран ничего не знает о компоновщике.
    for (degrees, destination) in [(10.0_f64, [1280_u32, 720]), (-25.0, [1280, 720]), (40.0, [720, 1280])] {
        let radians = degrees * DEGREE;
        let compositor_roll = gpu_vulkan::display_roll::DisplayRoll::new(radians as f32).expect("угол в пределах");
        let zoom = compositor_roll.zoom_for(destination[0], destination[1]);
        let applied_by_render = AppliedDisplayRoll {
            screen_clockwise_rad: radians as f32,
            zoom,
        };
        let facts = screen_horizon_facts(&level_facts(radians), Some(&applied_by_render)).expect("факты пригодны");
        let screen_roll = camera_screen::DisplayRoll::from_applied(facts.counter_rotation_rad, facts.display_zoom);
        let (width, height) = (f64::from(destination[0]), f64::from(destination[1]));
        for relative in [[0.5_f32, 0.5], [0.8, 0.5], [0.3, 0.9], [0.95, 0.05]] {
            let expected = compositor_roll.source_relative(relative, destination);
            let offset = (
                (f64::from(relative[0]) - 0.5) * width,
                (f64::from(relative[1]) - 0.5) * height,
            );
            let (frame_dx, frame_dy) = screen_roll.frame_offset_of_screen(offset);
            let actual = [(frame_dx / width + 0.5) as f32, (frame_dy / height + 0.5) as f32];
            assert!(
                (actual[0] - expected[0]).abs() < 1e-4 && (actual[1] - expected[1]).abs() < 1e-4,
                "{degrees}° {destination:?} {relative:?}: экран считает {actual:?}, шейдер показывает {expected:?}"
            );
            // И обратная сторона: квадрат фокуса возвращается ровно под палец.
            let (back_x, back_y) = screen_roll.screen_offset_of_frame((frame_dx, frame_dy));
            assert!((back_x - offset.0).abs() < 1e-3 && (back_y - offset.1).abs() < 1e-3);
        }
    }
}
