//! Индикатор уровня в «VIDEO + Horizon» на полном экране: что нарисовано (трансформ и цвет линии), а не только
//! что посчитано. Вне Horizon и при выключенном уровне вид прежний или пустой.

use settings_contract::Aid;
use ui_draw::draw_list::{DrawItem, DrawList};
use ui_draw::shape::ShapeGeometry;
use ui_kit::tokens::{TextRoleKind, UiKitTokens};
use video_contract::StabilizationMode;

use crate::action::ScreenAction;
use crate::config::ScreenConfig;
use crate::level_horizon::{HorizonLeveling, HorizonReferenceState, VideoHorizonFacts};
use crate::modes::CaptureMode;
use crate::screen::test_rig::*;
use crate::test_support::settings_facts;

/// Допуск сравнения компонент направления линии (косинус/синус угла).
const DIRECTION_TOLERANCE: f32 = 1e-3;

/// Экран в VIDEO со стабилизацией `mode` и включённым (или выключенным) уровнем; анимации перехода дошли.
fn video_rig(mode: StabilizationMode, level: Aid) -> Rig {
    let mut rig = Rig::new();
    rig.act(settings_facts(|settings| {
        settings.video.stabilization.mode = mode;
        settings.aids.level = level;
    }));
    rig.act(ScreenAction::ModeSelected(CaptureMode::Video));
    rig.run(800);
    rig
}

fn horizon_rig() -> Rig {
    video_rig(StabilizationMode::Horizon, Aid::On)
}

/// Факты: файл повёрнут на `counter` по часовой, остаточный завал `tilt`, покадрово «ровно» или «предел».
fn facts(counter: f32, tilt: Option<f32>, leveling: HorizonLeveling) -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad: counter,
        display_zoom: 1.0,
        file_tilt_rad: tilt,
        leveling,
        reference: HorizonReferenceState::Available,
    }
}

/// Шлёт факты в текущий момент стенда и строит кадр.
fn send(rig: &mut Rig, facts: VideoHorizonFacts) {
    let at = ms(rig.now_ms);
    rig.act(ScreenAction::VideoHorizonFactsChanged { facts: Some(facts), at });
}

/// Кадры с теми же фактами каждые 16 мс на протяжении `duration_ms` (как покадровый поток из рендера).
fn stream(rig: &mut Rig, facts: VideoHorizonFacts, duration_ms: i64) {
    let end = rig.now_ms + duration_ms;
    while rig.now_ms < end {
        rig.now_ms += FRAME_MS;
        send(rig, facts);
    }
}

/// Фигуры линии уровня: прямоугольники нужной длины и толщины (px), вокруг которых ничего другого такого размера нет.
fn level_shapes(list: &DrawList, length_pt: f64) -> Vec<ui_draw::draw_list::ShapeItem> {
    let config = ScreenConfig::default();
    let overlay = &config.widgets.overlay;
    let (length_px, thickness_px) = (px(length_pt), px(overlay.level_thickness_pt));
    list.leaf_items()
        .filter_map(|item| match item {
            DrawItem::Shape(shape) => match shape.geometry {
                ShapeGeometry::RoundedRect { size, .. }
                    if near(size.width, length_px, 0.5) && near(size.height, thickness_px, 0.2) =>
                {
                    Some(shape.clone())
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Единственная сплошная линия уровня.
fn full_line(list: &DrawList) -> ui_draw::draw_list::ShapeItem {
    let length = ScreenConfig::default().widgets.overlay.level_length_pt;
    let mut shapes = level_shapes(list, length);
    assert_eq!(shapes.len(), 1, "ровно одна сплошная линия уровня: {shapes:?}");
    shapes.remove(0)
}

/// Куда на экране смотрит ось линии: `(cos θ, sin θ)` для угла θ по часовой.
fn direction(shape: &ui_draw::draw_list::ShapeItem) -> (f32, f32) {
    (shape.transform.a, shape.transform.c)
}

fn colors() -> ui_kit::tokens::ColorTokens {
    UiKitTokens::default().colors
}

fn assert_direction(actual: (f32, f32), expected: (f32, f32), why: &str) {
    assert!(
        near(actual.0, expected.0, DIRECTION_TOLERANCE) && near(actual.1, expected.1, DIRECTION_TOLERANCE),
        "{why}: линия смотрит {actual:?}, а должна {expected:?}"
    );
}

/// Независимая модель знаков (не те же формулы, что в виджете): кадр файла повёрнут на экране ПО ЧАСОВОЙ на
/// `counter`; камера, завалённая по часовой на `tilt`, видит горизонт наклонённым ПРОТИВ часовой — правый конец
/// горизонта в файле ВЫШЕ левого (y вниз: `dy < 0`), то есть вектор вдоль горизонта в файле `(cos tilt, −sin tilt)`.
/// Рамка файла на экране — поворот на `counter` по часовой: `(x, y) → (x·cos − y·sin, x·sin + y·cos)`.
fn expected_horizon_on_screen(counter: f32, tilt: f32) -> (f32, f32) {
    let (file_dx, file_dy) = (tilt.cos(), -tilt.sin());
    (
        file_dx * counter.cos() - file_dy * counter.sin(),
        file_dx * counter.sin() + file_dy * counter.cos(),
    )
}

#[test]
fn a_level_file_gives_a_line_parallel_to_the_rotated_file_frame() {
    let mut rig = horizon_rig();
    let counter = 0.35_f32;
    send(&mut rig, facts(counter, Some(0.0), HorizonLeveling::Level));
    let line = full_line(&rig.last);
    assert_direction(
        direction(&line),
        (counter.cos(), counter.sin()),
        "ровный файл — линия по рамке файла",
    );
    // Линия лежит в центре кадра.
    let center = rig.frame_center();
    assert!(near(line.transform.tx, center.x as f32 * PX_PER_PT, 0.5));
    assert!(near(line.transform.ty, center.y as f32 * PX_PER_PT, 0.5));
    assert_eq!(line.fill, colors().focus_yellow, "ровно — жёлтая");
}

#[test]
fn the_residual_tilt_sign_matches_the_geometry_of_the_file_frame() {
    let mut rig = horizon_rig();
    let counter = 0.35_f32;
    for tilt in [0.06_f32, -0.06, 0.2, -0.2] {
        send(&mut rig, facts(counter, Some(tilt), HorizonLeveling::Level));
        assert_direction(
            direction(&full_line(&rig.last)),
            expected_horizon_on_screen(counter, tilt),
            &format!("завал {tilt} рад при повороте {counter}"),
        );
    }
    // Контроль знака: завал по часовой и против часовой действительно дают РАЗНЫЕ линии.
    send(&mut rig, facts(counter, Some(0.2), HorizonLeveling::Level));
    let positive = direction(&full_line(&rig.last));
    send(&mut rig, facts(counter, Some(-0.2), HorizonLeveling::Level));
    let negative = direction(&full_line(&rig.last));
    assert!(
        (positive.1 - negative.1).abs() > 0.1,
        "знак завала должен менять наклон: {positive:?} против {negative:?}"
    );
    // ψ > 0 (кадр снят камерой, завалённой по часовой) уменьшает экранный угол: линия «положе», чем рамка файла.
    assert!(
        positive.1 < counter.sin(),
        "ψ>0 поворачивает линию против часовой относительно рамки файла"
    );
}

#[test]
fn at_limit_needs_a_sustained_residual_then_turns_the_line_to_the_warning_color_and_never_blinks() {
    let mut rig = horizon_rig();
    let at_limit = facts(0.1, Some(0.1), HorizonLeveling::AtLimit { residual_roll_rad: 0.1 });
    // Первый кадр с пределом: ещё «ровно» (жёлтая).
    send(&mut rig, at_limit);
    assert_eq!(
        full_line(&rig.last).fill,
        colors().focus_yellow,
        "один кадр не включает предел"
    );
    // Устойчивый остаток дольше 300 мс: предупреждающий цвет.
    stream(&mut rig, at_limit, 400);
    let warning = colors().warning_red;
    assert_eq!(
        full_line(&rig.last).fill,
        warning,
        "предел — предупреждающий токен, не жёлтый"
    );
    // Не мигает: пока предел держится, цвет и непрозрачность одинаковы на каждом кадре.
    for _ in 0..30 {
        stream(&mut rig, at_limit, FRAME_MS);
        let line = full_line(&rig.last);
        assert_eq!(line.fill, warning);
        assert!(near(line.opacity.get(), 1.0, 1e-6));
    }
    // Линия показывает остаток: counter − ψ = 0.1 − 0.1 = 0.
    assert_direction(direction(&full_line(&rig.last)), (1.0, 0.0), "остаток показан линией");
}

#[test]
fn leaving_the_limit_returns_the_yellow_only_after_the_exit_hold() {
    let mut rig = horizon_rig();
    let at_limit = facts(0.0, Some(0.1), HorizonLeveling::AtLimit { residual_roll_rad: 0.1 });
    stream(&mut rig, at_limit, 500);
    assert_eq!(full_line(&rig.last).fill, colors().warning_red);
    let level = facts(0.0, Some(0.0), HorizonLeveling::Level);
    stream(&mut rig, level, 300);
    assert_eq!(full_line(&rig.last).fill, colors().warning_red, "выход держится 500 мс");
    stream(&mut rig, level, 300);
    assert_eq!(full_line(&rig.last).fill, colors().focus_yellow);
}

#[test]
fn a_missing_reference_is_drawn_as_a_broken_muted_line_with_an_honest_label() {
    let mut rig = horizon_rig();
    let config = ScreenConfig::default();
    let overlay = &config.widgets.overlay;
    let counter = 0.35_f32;
    send(
        &mut rig,
        VideoHorizonFacts {
            counter_rotation_rad: counter,
            display_zoom: 1.0,
            file_tilt_rad: None,
            leveling: HorizonLeveling::Level,
            reference: HorizonReferenceState::Missing,
        },
    );
    assert!(
        level_shapes(&rig.last, overlay.level_length_pt).is_empty(),
        "сплошной линии («ровно») нет"
    );
    let segment_length = overlay.level_length_pt * overlay.level_no_reference_segment_fraction;
    let segments = level_shapes(&rig.last, segment_length);
    assert_eq!(segments.len(), 2, "два коротких отрезка по концам: {segments:?}");
    for segment in &segments {
        assert_eq!(segment.fill, colors().text_muted, "приглушённый цвет, не жёлтый");
        assert_direction(
            direction(segment),
            (counter.cos(), counter.sin()),
            "отрезки по рамке файла",
        );
    }
    // Отрезки по разные стороны от центра: расстояние между ними вдоль линии ≈ длина − один отрезок.
    let spread = ((segments[0].transform.tx - segments[1].transform.tx).powi(2)
        + (segments[0].transform.ty - segments[1].transform.ty).powi(2))
    .sqrt();
    assert!(
        near(spread, px(overlay.level_length_pt - segment_length), 1.0),
        "разнос {spread}"
    );
    assert_eq!(
        text_count_of(&rig.last, &overlay.level_no_reference_text, TextRoleKind::MenuItem),
        1,
        "честная подпись «опоры нет»"
    );
}

#[test]
fn without_facts_the_horizon_mode_draws_no_level_line() {
    let rig = horizon_rig();
    let length = ScreenConfig::default().widgets.overlay.level_length_pt;
    assert!(level_shapes(&rig.last, length).is_empty());
}

#[test]
fn the_level_setting_off_hides_the_horizon_indicator_too() {
    let mut rig = video_rig(StabilizationMode::Horizon, Aid::Off);
    assert!(!rig.screen.state().settings_view().level_is_on());
    send(&mut rig, facts(0.2, Some(0.0), HorizonLeveling::Level));
    let config = ScreenConfig::default();
    let overlay = &config.widgets.overlay;
    assert!(level_shapes(&rig.last, overlay.level_length_pt).is_empty());
    send(
        &mut rig,
        VideoHorizonFacts {
            counter_rotation_rad: 0.2,
            display_zoom: 1.0,
            file_tilt_rad: None,
            leveling: HorizonLeveling::Level,
            reference: HorizonReferenceState::Missing,
        },
    );
    assert_eq!(
        text_count_of(&rig.last, &overlay.level_no_reference_text, TextRoleKind::MenuItem),
        0
    );
    // Включили уровень — линия появилась (контроль: тест не прошёл «потому что рисовать нечего»).
    rig.act(settings_facts(|settings| {
        settings.video.stabilization.mode = StabilizationMode::Horizon;
        settings.aids.level = Aid::On;
    }));
    send(&mut rig, facts(0.2, Some(0.0), HorizonLeveling::Level));
    assert_eq!(level_shapes(&rig.last, overlay.level_length_pt).len(), 1);
}

#[test]
fn outside_horizon_the_old_gravity_level_is_drawn_and_horizon_facts_change_nothing() {
    let mut rig = video_rig(StabilizationMode::Standard, Aid::On);
    // Телефон наклонён на 3° по часовой (оси Android).
    let roll = 3.0_f32.to_radians();
    rig.act(ScreenAction::GravityChanged(shell_contract::gravity::GravityVector {
        x: -9.81 * roll.sin(),
        y: 9.81 * roll.cos(),
        z: 0.0,
    }));
    // Горизонтные факты вне Horizon игнорируются.
    send(&mut rig, facts(1.0, Some(0.5), HorizonLeveling::Level));
    rig.run(100);
    let line = full_line(&rig.last);
    // Прежнее поведение: линия повёрнута на −крен (против часовой на 3°), а не на 1,0 − 0,5 рад.
    assert_direction(
        direction(&line),
        ((-roll).cos(), (-roll).sin()),
        "гравитационный уровень",
    );
}

#[test]
fn leaving_horizon_returns_the_gravity_level_without_remembering_the_old_facts() {
    let mut rig = horizon_rig();
    send(&mut rig, facts(0.5, Some(0.0), HorizonLeveling::Level));
    assert!(
        (direction(&full_line(&rig.last)).1 - 0.5_f32.sin()).abs() < DIRECTION_TOLERANCE,
        "в Horizon линия по файлу"
    );
    rig.act(settings_facts(|settings| {
        settings.video.stabilization.mode = StabilizationMode::Standard;
        settings.aids.level = Aid::On;
    }));
    rig.act(ScreenAction::GravityChanged(shell_contract::gravity::GravityVector {
        x: 0.0,
        y: 9.81,
        z: 0.0,
    }));
    rig.run(100);
    assert_direction(
        direction(&full_line(&rig.last)),
        (1.0, 0.0),
        "после выхода из Horizon линия снова по гравитации (телефон прямо)",
    );
}
