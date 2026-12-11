//! Смена плана зума не двигает картинку: соответствие «точка сенсора — точка файла» непрерывно (сессия `11a`, пакет
//! `P1d`, решение владельца № 5: «зум чёткий и бесшовный»).
//!
//! Сцена — решётка гладких ярких пятен (гауссианы) в известных точках сенсора. Тесты идут по настоящему пути кадра до
//! файла: взведённая видеоцепочка на RADV, кадры RAW, картинка читается с выхода цепочки. Для каждого пятна считается
//! центр тяжести в файле и сравнивается с тем, где оно ДОЛЖНО лечь (окно зума растянуто на файл), и с тем, где оно лежит
//! у соседнего плана. Оценка центра откалибрована тестом на известном сдвиге сцены (точность `~0.01` px файла).
//!
//! Разница двух планов до исправления: широкий читал фазы Байера уменьшенной плоскости так, будто они лежат на один пиксель
//! плоскости друг от друга (на деле усреднённый блок сводит их к центру ячейки), а хвост ISP считал положение пикселей по
//! округлённой «виртуальной» области, а не по тому началу и шагу, с которыми плоскость прочитана с сенсора. На зуме `2×`
//! это давало `0.35` px, на `1.5×` — до `0.6` px по X и `1.8` px по Y (шаг чёткого плана `1.0625`, дробный).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;
mod zoom_switch_rig;

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use render_loop::video_zoom_plan::PlanKind;
use render_loop::vulkan_backend::ViewfinderReadback;
use zoom_switch_rig::{
    BUMP_GRID, Channel, FILE, FrameShot, REST_FRAMES, SceneNoise, ScenePattern, SensorBump, Stabilization, SwitchBench,
    centroid_near, centroid_near_of,
};

/// Полезная область сенсора стенда.
const VALID_AREA: PixelRect = PixelRect {
    left: 0,
    top: 0,
    size: PixelSize::new(512, 384),
};
/// Наибольший сдвиг пятна между широким и чётким планом, пиксели файла. Шум оценки центра — `~0.012` (калибровка
/// ниже), замер после исправления — не больше `0.025`; до исправления — `0.35..1.8`.
const SEAM_LIMIT_PX: f64 = 0.05;
/// Наибольшая ошибка положения пятна против окна зума у любого из планов, пиксели файла. Остаток `~0.17` — не планы, а
/// окно: оно растягивается на файл разными `340×192 → 320×180` по осям (`1.5×`), общий у обоих планов.
const ABSOLUTE_LIMIT_PX: f64 = 0.25;
/// Наибольший разброс положения каналов `R`, `G`, `B` одного пятна у одного плана, пиксели файла: до исправления широкий
/// план держал `R` на `1.5` px от `B`.
const CHANNEL_SPREAD_LIMIT_PX: f64 = 0.35;
/// Точки, где стоят пятна для калибровки оценки (центр, углы кадра зума `2×`).
const CALIBRATION_TARGETS: [(f64, f64); 3] = [(152.5, 87.5), (65.0, 37.5), (240.0, 137.5)];

/// Где центры пятен должны лечь в файле при окне зума `window`; только те, что целиком видны в файле.
fn expected_positions(window: PixelRect) -> Vec<(f64, f64)> {
    let margin = 24.0;
    let mut expected: Vec<(f64, f64)> = BUMP_GRID
        .iter()
        .map(|bump| {
            (
                (bump.x - f64::from(window.left)) * f64::from(FILE.width) / f64::from(window.size.width),
                (bump.y - f64::from(window.top)) * f64::from(FILE.height) / f64::from(window.size.height),
            )
        })
        .filter(|(x, y)| {
            *x > margin && *x < f64::from(FILE.width) - margin && *y > margin && *y < f64::from(FILE.height) - margin
        })
        .collect();
    // Порядок вывода: строками сверху вниз.
    expected.sort_by(|a, b| {
        (a.1 / 20.0)
            .floor()
            .total_cmp(&(b.1 / 20.0).floor())
            .then(a.0.total_cmp(&b.0))
    });
    expected
}

/// Окно зума `crop` в буфере сенсора стенда.
fn window_of(crop: ViewfinderCrop) -> PixelRect {
    crop.resolve(VALID_AREA).expect("окно зума")
}

/// Номер (с нуля) первого кадра чёткого плана.
fn first_sharp(shots: &[FrameShot]) -> usize {
    shots
        .iter()
        .position(|shot| shot.kind == PlanKind::Sharp)
        .expect("зум устоялся: чёткий план")
}

/// Кадры стенда до смены плана: `10` на `1×`, затем зум `ratio` (вокруг `center` или по центру) и кадры покоя до чёткого
/// плана и ещё несколько. Возвращает кадры и окно зума.
fn play_to_sharp(
    stabilization: Stabilization,
    ratio: f32,
    center: Option<(f32, f32)>,
) -> Option<(Vec<FrameShot>, PixelRect)> {
    let mut rig = SwitchBench::start_scene(SceneNoise::Clean, ScenePattern::Bumps(BUMP_GRID), None, stabilization)?;
    let mut shots = rig.frames_that_reached_output(10);
    let window = window_of(rig.set_fixed_zoom(ratio, center));
    shots.extend(rig.frames_that_reached_output(4 + REST_FRAMES + 12));
    rig.finish();
    Some((shots, window))
}

/// Самый большой разброс положения каналов `R`, `G`, `B` пятна `target` на картинке, пиксели файла.
fn channel_spread(image: &ViewfinderReadback, target: (f64, f64)) -> f64 {
    let positions =
        [Channel::Red, Channel::Green, Channel::Blue].map(|channel| centroid_near_of(image, target, channel));
    let spread = |pick: fn(&(f64, f64)) -> f64| {
        let values = positions.iter().map(pick).collect::<Vec<_>>();
        values.iter().copied().fold(f64::MIN, f64::max) - values.iter().copied().fold(f64::MAX, f64::min)
    };
    spread(|position| position.0).max(spread(|position| position.1))
}

/// Что показал стенд на одном зуме: наибольшие значения по всем пятнам.
#[derive(Debug, Default)]
struct SeamReport {
    seam: f64,
    wide_error: f64,
    sharp_error: f64,
    wide_channel_spread: f64,
    sharp_channel_spread: f64,
}

fn measure_seam(shots: &[FrameShot], window: PixelRect) -> SeamReport {
    let switch = first_sharp(shots);
    let (wide, sharp) = (&shots[switch - 1].image, &shots[switch].image);
    let mut report = SeamReport::default();
    for target in expected_positions(window) {
        let (wide_at, sharp_at) = (centroid_near(wide, target), centroid_near(sharp, target));
        report.seam = report
            .seam
            .max((sharp_at.0 - wide_at.0).abs())
            .max((sharp_at.1 - wide_at.1).abs());
        report.wide_error = report
            .wide_error
            .max((wide_at.0 - target.0).abs())
            .max((wide_at.1 - target.1).abs());
        report.sharp_error = report
            .sharp_error
            .max((sharp_at.0 - target.0).abs())
            .max((sharp_at.1 - target.1).abs());
        report.wide_channel_spread = report.wide_channel_spread.max(channel_spread(wide, target));
        report.sharp_channel_spread = report.sharp_channel_spread.max(channel_spread(sharp, target));
    }
    report
}

/// Без стабилизации: окно зума известно, поэтому проверяется и абсолютное положение каждого пятна у обоих планов, и
/// разброс каналов. Зумы: дробный шаг чёткого плана (`1.5×`), целый (`2×`), и два, у которых окно не кратно файлу.
#[test]
fn the_plan_switch_keeps_every_sensor_point_in_place_at_every_zoom_and_window_centre() {
    for (ratio, center) in [
        (1.5, None),
        (2.0, None),
        (2.1, None),
        // Окно смещено от центра сенсора: чёткое поле лежит не по центру, а начало округляется к ячейке.
        (2.0, Some((300.0, 210.0))),
    ] {
        let Some((shots, window)) = play_to_sharp(Stabilization::Off, ratio, center) else {
            return;
        };
        let report = measure_seam(&shots, window);
        assert!(
            report.seam <= SEAM_LIMIT_PX,
            "зум {ratio}× центр {center:?}: пятно прыгнуло на {:.3} px на смене плана ({report:?})",
            report.seam
        );
        assert!(
            report.wide_error <= ABSOLUTE_LIMIT_PX && report.sharp_error <= ABSOLUTE_LIMIT_PX,
            "зум {ratio}× центр {center:?}: пятно лежит не там, где окно зума ({report:?})"
        );
        assert!(
            report.wide_channel_spread <= CHANNEL_SPREAD_LIMIT_PX
                && report.sharp_channel_spread <= CHANNEL_SPREAD_LIMIT_PX,
            "зум {ratio}× центр {center:?}: каналы R, G, B одного пятна разъехались ({report:?})"
        );
    }
}

/// Со стабилизацией окно файла шире кадрирования приложения (запас стабилизатора), поэтому абсолютное положение здесь
/// не проверяется — только то, что смена плана пятна не двигает. Гироскоп неподвижен.
#[test]
fn the_plan_switch_keeps_every_sensor_point_in_place_with_stabilization() {
    for (ratio, center) in [(1.5, None), (2.0, None)] {
        let Some((shots, window)) = play_to_sharp(Stabilization::StandardWithStillGyro, ratio, center) else {
            return;
        };
        let report = measure_seam(&shots, window);
        assert!(
            report.seam <= SEAM_LIMIT_PX,
            "стабилизация, зум {ratio}×: пятно прыгнуло на {:.3} px на смене плана ({report:?})",
            report.seam
        );
    }
}

/// Окно зума `2×` ровно `256×144` — продукт не доводит его до формата файла, поэтому ожидаемое положение пятна точное.
const EXACT_WINDOW_ZOOM: f32 = 2.0;
/// Наибольшая ошибка положения при точном окне, пиксели файла (замер — не больше `0.07`).
const EXACT_WINDOW_LIMIT_PX: f64 = 0.1;

/// Обратное направление: на чётком плане окно зума уезжает — первый кадр идёт широким планом (с историей шумодава,
/// перенесённой из чёткой сетки) и обязан лечь там, где окно, и там же, где потом ляжет устоявшийся чёткий план. Окно
/// каждый раз смещается за допуск покоя, поэтому план сразу широкий, а потом снова чёткий.
#[test]
fn the_first_wide_frame_after_a_sharp_plan_lands_where_the_new_window_says_and_where_the_next_sharp_plan_lands() {
    let Some(mut rig) = SwitchBench::start_scene(
        SceneNoise::Clean,
        ScenePattern::Bumps(BUMP_GRID),
        None,
        Stabilization::Off,
    ) else {
        return;
    };
    rig.frames_that_reached_output(10);
    rig.set_fixed_zoom(EXACT_WINDOW_ZOOM, None);
    let settled = rig.frames_that_reached_output(4 + REST_FRAMES + 12);
    assert_eq!(settled.last().expect("кадры").kind, PlanKind::Sharp, "зум устоялся");
    for center in [Some((290.0, 200.0)), None] {
        let window = window_of(rig.set_fixed_zoom(EXACT_WINDOW_ZOOM, center));
        let first_wide = rig.frame();
        assert_eq!(
            first_wide.kind,
            PlanKind::Wide,
            "окно сдвинулось за допуск — широкий план сразу"
        );
        let settled = rig.frames_that_reached_output(4 + REST_FRAMES + 12);
        let next_sharp = settled.last().expect("кадры");
        assert_eq!(next_sharp.kind, PlanKind::Sharp, "окно устоялось — чёткий план");
        for target in expected_positions(window) {
            let wide_at = centroid_near(&first_wide.image, target);
            let sharp_at = centroid_near(&next_sharp.image, target);
            let seam = (sharp_at.0 - wide_at.0).abs().max((sharp_at.1 - wide_at.1).abs());
            let wide_error = (wide_at.0 - target.0).abs().max((wide_at.1 - target.1).abs());
            assert!(
                seam <= SEAM_LIMIT_PX,
                "центр окна {center:?}, пятно {target:?}: широкий и чёткий планы разошлись на {seam:.3} px"
            );
            assert!(
                wide_error <= EXACT_WINDOW_LIMIT_PX,
                "центр окна {center:?}, пятно {target:?}: первый широкий кадр лежит в {wide_at:?}, окно ставит его в {target:?}"
            );
        }
    }
    rig.finish();
}

/// Калибровка оценки центра: сцена сдвинута на известные `0.4` px сенсора — оценка в файле обязана дать
/// `0.4 · 1.25 = 0.5` px у ОБОИХ планов (иначе пороги выше ничего не доказывают).
#[test]
fn the_centre_estimator_resolves_a_known_sub_pixel_shift_at_both_plans() {
    let shifted: &'static [SensorBump] = Box::leak(
        BUMP_GRID
            .iter()
            .map(|bump| SensorBump {
                x: bump.x + 0.4,
                y: bump.y - 0.4,
                sigma: bump.sigma,
            })
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let mut runs = Vec::new();
    for grid in [BUMP_GRID, shifted] {
        let Some(mut rig) =
            SwitchBench::start_scene(SceneNoise::Clean, ScenePattern::Bumps(grid), None, Stabilization::Off)
        else {
            return;
        };
        let mut shots = rig.frames_that_reached_output(10);
        rig.set_zoom(2.0);
        shots.extend(rig.frames_that_reached_output(4 + REST_FRAMES + 12));
        rig.finish();
        runs.push(shots);
    }
    let switch = first_sharp(&runs[0]);
    for (name, index) in [("широкий", switch - 1), ("чёткий", switch)] {
        for target in CALIBRATION_TARGETS {
            let before = centroid_near(&runs[0][index].image, target);
            let after = centroid_near(&runs[1][index].image, target);
            let (dx, dy) = (after.0 - before.0, after.1 - before.1);
            assert!(
                (dx - 0.5).abs() <= 0.03 && (dy + 0.5).abs() <= 0.03,
                "{name} план, пятно {target:?}: сдвиг сцены (+0.4, -0.4) px сенсора оценён как ({dx:.3}, {dy:.3}) px файла"
            );
        }
    }
}
