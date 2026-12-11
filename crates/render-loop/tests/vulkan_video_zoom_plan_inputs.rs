//! Что ещё сессия берёт из плана зума, кроме геометрии картинки (сессия `11a`, пакет `P1d`): замер AE и кадр вне книги
//! планов. Тесты идут по настоящему пути кадра на RADV: взведённая видеоцепочка, кадры RAW, сессия камеры, и читают то,
//! что сессия реально отдаёт потребителю (замер сцены AE из диагностики видоискателя, картинка и счётчики цепочки).
//!
//! * Смена плана по зуму не меняет замер сцены AE: статистика считается по полю плана (оно разное у широкого и чёткого
//!   планов), а замер идёт по окну зума. Сцена «тёмное окно, яркое окружение» это выдаёт: если замер возьмёт всё поле
//!   плана, широкий (кайма шире) увидит больше яркого окружения, чем чёткий.
//! * Кадр, которого нет в книге планов (заполнитель, повтор), при действующем чётком плане ложится в сетку соседа: тот
//!   же план, та же область, без переноса истории шумодава туда и обратно и без скачка кадрировки.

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
use camera_contract::viewfinder_crop::{CropAspect, CropCenter, ViewfinderCrop, ZoomFactor};
use render_loop::video_zoom_plan::PlanKind;
use zoom_switch_rig::metering::{SensorBox, metering_config_every_frame};
use zoom_switch_rig::{BUMP_GRID, REST_FRAMES, SceneNoise, ScenePattern, Stabilization, SwitchBench, centroid_near};

/// Полезная область сенсора стенда.
const VALID_AREA: PixelRect = PixelRect {
    left: 0,
    top: 0,
    size: PixelSize::new(512, 384),
};
/// Зум стенда: окно `256×144`, чёткий план читает 1:1.
const ZOOM: f32 = 2.0;
/// На сколько пикселей сенсора тёмная область шире окна зума (ровно на каймы, где замер не должен смотреть).
const DARK_MARGIN_PX: u32 = 16;
/// Наибольшее изменение замера сцены AE на смене плана, EV (`log2`). Замер читает 32×24 плиток; широкий и чёткий планы
/// читают их с разных сеток, поэтому ноль недостижим; без маски окна замер прыгает на десятые доли EV.
const METERED_SCENE_JUMP_LIMIT_EV: f64 = 0.05;
/// Наибольшее смещение пятна на кадре вне книги против соседей, пиксели файла.
const OUT_OF_BOOK_SEAM_LIMIT_PX: f64 = 0.05;

/// Окно зума `ZOOM` по центру в буфере сенсора.
fn zoom_window() -> PixelRect {
    ViewfinderCrop {
        aspect: CropAspect::LongToShort { long: 16, short: 9 },
        zoom: ZoomFactor::new(ZOOM).expect("зум"),
        center: CropCenter::ValidAreaCenter,
    }
    .resolve(VALID_AREA)
    .expect("окно зума")
}

/// Тёмная область сцены: окно зума и кайма `DARK_MARGIN_PX` вокруг (всё, что замер должен видеть, и запас до яркого).
fn dark_box() -> SensorBox {
    let window = zoom_window();
    SensorBox {
        left: window.left - DARK_MARGIN_PX,
        top: window.top - DARK_MARGIN_PX,
        right: window.left + window.size.width + DARK_MARGIN_PX,
        bottom: window.top + window.size.height + DARK_MARGIN_PX,
    }
}

#[test]
fn the_exposure_measurement_does_not_jump_when_the_zoom_plan_switches() {
    let Some(mut rig) = SwitchBench::start_scene_metered(
        SceneNoise::Clean,
        ScenePattern::DarkWindow(dark_box()),
        None,
        Stabilization::Off,
        Some(metering_config_every_frame()),
    ) else {
        return;
    };
    rig.frames_that_reached_output(10);
    rig.set_fixed_zoom(ZOOM, None);
    // Каждый кадр: какой план его обработал и что сессия отдала AE как замер сцены на этом кадре.
    let mut played = Vec::new();
    for _ in 0..(4 + REST_FRAMES + 12) {
        let shot = rig.frame();
        played.push((shot.kind, rig.observed_scene_log2()));
    }
    rig.finish();

    let switch = played
        .iter()
        .position(|(kind, _)| *kind == PlanKind::Sharp)
        .expect("зум устоялся: чёткий план");
    assert!(
        switch >= 4,
        "до смены плана есть кадры широкого плана на зуме: {switch}"
    );
    // Замер приходит с задержкой в несколько кадров (статистику читают после fence слота): берём устоявшиеся значения —
    // последнее перед сменой (широкий план давно держит замер) и последнее вообще (чёткий давно держит замер).
    let before = played[switch - 1].1.expect("широкий план дал замер сцены");
    let after = played.last().expect("кадры").1.expect("чёткий план дал замер сцены");
    assert!(
        (before - after).abs() <= METERED_SCENE_JUMP_LIMIT_EV,
        "замер сцены AE прыгнул на смене плана: широкий {before:.3} EV, чёткий {after:.3} EV"
    );
}

#[test]
fn a_frame_outside_the_plan_book_during_a_sharp_plan_lands_in_the_neighbour_grid() {
    let Some(mut rig) = SwitchBench::start_scene(
        SceneNoise::Clean,
        ScenePattern::Bumps(BUMP_GRID),
        None,
        Stabilization::Off,
    ) else {
        return;
    };
    rig.frames_that_reached_output(10);
    let window = rig.set_fixed_zoom(ZOOM, None).resolve(VALID_AREA).expect("окно зума");
    let settled = rig.frames_that_reached_output(4 + REST_FRAMES + 12);
    let neighbour = settled.last().expect("кадры");
    assert_eq!(neighbour.kind, PlanKind::Sharp, "зум устоялся: чёткий план");
    let carries_before = rig.denoise_grid_carries();
    let restarts_before = rig.denoise_restarts();

    rig.leave_next_frame_out_of_plan_book();
    let out_of_book = rig.frame();
    let after = rig.frame();

    assert_eq!(
        out_of_book.kind,
        PlanKind::Sharp,
        "кадр вне книги ложится в план соседа, а не в широкий"
    );
    assert_eq!(
        out_of_book.processed, neighbour.processed,
        "область обработки та же, что у соседей"
    );
    assert_eq!(
        after.kind,
        PlanKind::Sharp,
        "следующий кадр идёт по книге тем же чётким планом"
    );
    assert_eq!(
        rig.denoise_grid_carries(),
        carries_before,
        "сетка шумодава не менялась: истории не переносили ни туда, ни обратно"
    );
    assert_eq!(rig.denoise_restarts(), restarts_before, "история шумодава не сброшена");
    // Окно зума то же — пятна лежат там же, где у соседей.
    let expected = (
        (BUMP_GRID[5].x - f64::from(window.left)) * f64::from(zoom_switch_rig::FILE.width)
            / f64::from(window.size.width),
        (BUMP_GRID[5].y - f64::from(window.top)) * f64::from(zoom_switch_rig::FILE.height)
            / f64::from(window.size.height),
    );
    let at_neighbour = centroid_near(&neighbour.image, expected);
    let at_out_of_book = centroid_near(&out_of_book.image, expected);
    let shift = (at_out_of_book.0 - at_neighbour.0)
        .abs()
        .max((at_out_of_book.1 - at_neighbour.1).abs());
    assert!(
        shift <= OUT_OF_BOOK_SEAM_LIMIT_PX,
        "кадр вне книги сдвинул пятно на {shift:.3} px против соседа: {at_out_of_book:?} против {at_neighbour:?}"
    );
    rig.finish();
}

/// Панорама: на кадре шва перенос памяти шумодава чисто геометрический и одного кадра движения камеры не учитывает.
/// Тест измеряет, чего это стоит.
/// Скорость панорамы стенда, пиксели сенсора за кадр: `~3.2` px/кадр — обычная панорама рукой (`30°/с` при угле обзора
/// `80°` на ширину `512` px и `60 к/с`).
const PAN_PX_PER_FRAME: f64 = 3.0;

/// Отклонение пятна `BUMP_GRID[5]` от места, где его ставит окно зума, по X, пиксели файла, на каждом кадре панорамы;
/// панорама начинается после кадра `pan_starts_after_frame`. Видимое пятно лежит внутри окна до кадра `56`.
fn pan_lags(pan_starts_after_frame: i64) -> Option<Vec<(usize, PlanKind, f64)>> {
    let mut rig = SwitchBench::start_scene(
        SceneNoise::Clean,
        ScenePattern::PanningBumps {
            bumps: BUMP_GRID,
            px_per_frame: PAN_PX_PER_FRAME,
            pan_starts_after_frame,
        },
        None,
        Stabilization::Off,
    )?;
    let mut shots = rig.frames(10);
    let window = rig.set_fixed_zoom(ZOOM, None).resolve(VALID_AREA).expect("окно зума");
    shots.extend(rig.frames(4 + REST_FRAMES + 30));
    rig.finish();
    let bump = BUMP_GRID[5];
    Some(
        shots
            .iter()
            .enumerate()
            .take(56)
            .map(|(index, shot)| {
                let frame_number = index as i64 + 1;
                let shifted = bump.x + (frame_number - pan_starts_after_frame).max(0) as f64 * PAN_PX_PER_FRAME;
                let expected = (
                    (shifted - f64::from(window.left)) * f64::from(zoom_switch_rig::FILE.width)
                        / f64::from(window.size.width),
                    (bump.y - f64::from(window.top)) * f64::from(zoom_switch_rig::FILE.height)
                        / f64::from(window.size.height),
                );
                (index, shot.kind, centroid_near(&shot.image, expected).0 - expected.0)
            })
            .collect(),
    )
}

/// Наибольшее отставание пятна на кадре шва при панораме `PAN_PX_PER_FRAME`, пиксели файла. Замер: `0.7..1.1` px против
/// `~0.3` на обычных кадрах той же панорамы, то есть история прежнего плана тянет картинку назад примерно на четверть
/// сдвига за кадр (`3 px` сенсора на `1.25` = `3.75` px файла). Граница отсекает двойное изображение (полный сдвиг
/// `3.75` px), а не объявляет перенос безупречным: перенос памяти на кадре шва чисто геометрический (отчёт `P1d`).
const PAN_SWITCH_LAG_LIMIT_PX: f64 = 1.5;
/// Наибольшее отставание на кадрах панорамы вне шва, пиксели файла (замер `~0.5`; пятно оценивается по картинке с
/// движением, шум оценки при сдвиге `3` px за кадр выше, чем на неподвижной сцене).
const PAN_STEADY_LAG_LIMIT_PX: f64 = 0.7;

#[test]
fn the_switch_frame_during_a_pan_shows_no_double_image_and_stays_within_the_measured_lag() {
    // Панорама начинается в разные кадры до шва (он на кадре с индексом `28`): шов попадает на разный возраст панорамы.
    for start in [12, 16, 20] {
        let Some(lags) = pan_lags(start) else { return };
        let switch = lags
            .iter()
            .position(|(_, kind, _)| *kind == PlanKind::Sharp)
            .expect("зум устоялся");
        let at_switch = lags[switch].2;
        assert!(
            at_switch.abs() <= PAN_SWITCH_LAG_LIMIT_PX,
            "панорама с кадра {start}: на шве пятно отстало на {at_switch:+.3} px файла"
        );
        // Вне шва (широкий план перед ним) панорама идёт спокойно: измеренное отставание шва — вклад именно смены плана.
        let steady = lags[switch - 7..switch]
            .iter()
            .map(|(_, _, lag)| lag.abs())
            .fold(0.0_f64, f64::max);
        assert!(
            steady <= PAN_STEADY_LAG_LIMIT_PX,
            "панорама с кадра {start}: до шва пятно отстаёт на {steady:.3} px файла"
        );
    }
}
