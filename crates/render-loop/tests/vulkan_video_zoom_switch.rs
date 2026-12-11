//! Смена плана зума видеоцепочки не видна в файле (сессия `11a`, пакет `P1c`, решение владельца № 5).
//!
//! Тесты идут по настоящему пути кадра до файла: взведённая видеоцепочка на RADV, кадры RAW сцены с шумом по модели
//! шума, картинка читается с выхода цепочки (то, что уходит в кодер). «Чистый» прогон (кадры без шума) — эталон:
//! ошибка шумного прогона против него на том же кадре и есть то, что видно в файле.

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

use render_loop::video_zoom_plan::PlanKind;
use zoom_switch_rig::{
    FLAT_BOX, FLAT_BOX_WIDE, PATCH_BOX, STRIPES_BOX, SceneNoise, Stabilization, SwitchBench, SwitchRun, error_at,
    image_shift,
};

/// Во сколько раз шум на кадре смены может превышать плато чёткого плана (сложенного за много кадров). Без переноса
/// истории замер давал `3.5×`; с переносом — около `0.9×`.
const SWITCH_FRAME_NOISE_LIMIT: f64 = 1.15;
/// То же при смене обратно на широкий план: в нём часть поля шире поля чёткого плана, а предел переноса (8 кадров)
/// ниже полного накопления (16), поэтому шумит чуть больше плато. Без переноса замер давал `3.8×`.
const BACK_SWITCH_NOISE_LIMIT: f64 = 1.5;
/// Во сколько раз мелкая деталь на кадре смены может отличаться от плато: смаз от истории широкого плана поднял бы
/// ошибку до контраста самой детали (на порядок выше).
const DETAIL_LIMIT: f64 = 1.5;
/// Шум одиночного кадра чёткого плана (кадра без истории) на этом стенде: замер `~0.008` в гладкой области.
const SINGLE_FRAME_SHARP_NOISE: f64 = 0.008;
/// Наибольшая ошибка на месте исчезнувшей плашки: два шума одиночного кадра; утёкший след плашки дал бы `0.1` и выше.
const GHOST_ERROR_LIMIT: f64 = SINGLE_FRAME_SHARP_NOISE * 2.0;
/// Кадров плато чёткого плана для среднего шума (хвост прогона).
const PLATEAU_FRAMES: usize = 20;

fn flat_plateau(noisy: &SwitchRun, clean: &SwitchRun) -> f64 {
    let end = noisy.shots.len();
    (end - PLATEAU_FRAMES..end)
        .map(|index| error_at(noisy, clean, index, FLAT_BOX))
        .sum::<f64>()
        / PLATEAU_FRAMES as f64
}

#[test]
fn switching_to_the_sharp_plan_carries_the_noise_history_so_the_first_sharp_frame_is_not_noisier_than_steady_state() {
    let Some(clean) = SwitchRun::play(SceneNoise::Clean, None) else {
        return;
    };
    let noisy = SwitchRun::play(SceneNoise::Noisy, None).expect("gpu");
    let switch = noisy.first_sharp_index();
    assert_eq!(switch, clean.first_sharp_index(), "кадр смены не зависит от шума");
    assert!(switch > 0, "до смены были кадры широкого плана");

    // История переехала, а не началась заново: ни одного нового перезапуска, ровно один перенос.
    assert_eq!(
        noisy.restarts_at_end, noisy.restarts_before_zoom,
        "на смене плана память шумодава не сбрасывается"
    );
    assert_eq!(noisy.carries_at_end, 1, "одна смена плана — один перенос памяти");

    // Шум в гладкой области на кадре смены не хуже плато чёткого плана (без переноса — в разы хуже).
    let plateau = flat_plateau(&noisy, &clean);
    let on_switch = error_at(&noisy, &clean, switch, FLAT_BOX);
    assert!(
        on_switch <= plateau * SWITCH_FRAME_NOISE_LIMIT,
        "кадр смены шумит {on_switch:.5} при плато {plateau:.5}: история не перенесена"
    );
    // Мелкая деталь, которой нет в истории широкого плана, не смазана этой историей.
    let detail_plateau = (noisy.shots.len() - PLATEAU_FRAMES..noisy.shots.len())
        .map(|index| error_at(&noisy, &clean, index, STRIPES_BOX))
        .sum::<f64>()
        / PLATEAU_FRAMES as f64;
    let detail_on_switch = error_at(&noisy, &clean, switch, STRIPES_BOX);
    assert!(
        detail_on_switch <= detail_plateau * DETAIL_LIMIT,
        "мелкая деталь на кадре смены {detail_on_switch:.5} при плато {detail_plateau:.5}: смаз от истории"
    );
    // И шумодав работает: плато заметно ниже шума одиночного кадра.
    let first_frame = error_at(&noisy, &clean, 0, FLAT_BOX);
    assert!(
        plateau < first_frame * 0.5,
        "плато {plateau:.5} не ниже половины шума первого кадра {first_frame:.5}"
    );
}

#[test]
fn history_of_an_object_that_left_before_the_switch_does_not_ghost_into_the_sharp_plan() {
    let Some(probe) = SwitchRun::play(SceneNoise::Clean, None) else {
        return;
    };
    // Плашка есть на всех кадрах широкого плана и исчезает ровно на кадре смены: память ею «заряжена».
    let last_frame_with_patch = i64::try_from(probe.first_sharp_index()).expect("индекс кадра");
    let clean = SwitchRun::play(SceneNoise::Clean, Some(last_frame_with_patch)).expect("gpu");
    let noisy = SwitchRun::play(SceneNoise::Noisy, Some(last_frame_with_patch)).expect("gpu");
    let switch = noisy.first_sharp_index();
    assert_eq!(switch, probe.first_sharp_index());

    // Двоение — светлый след плашки (0.85 против фона 0.4): утёкшая в кадр история дала бы ошибку в разы выше шума.
    // Ячейки плашки справедливо отвергают старую историю и показывают шум одного кадра (там он выше, чем в гладкой
    // области, где история переехала): предел — два шума одиночного кадра чёткого плана.
    let flat = error_at(&noisy, &clean, switch, FLAT_BOX);
    let patch = error_at(&noisy, &clean, switch, PATCH_BOX);
    assert!(
        patch <= GHOST_ERROR_LIMIT,
        "на месте исчезнувшей плашки ошибка {patch:.5}: след истории (в гладкой области {flat:.5})"
    );
    assert!(
        flat <= SINGLE_FRAME_SHARP_NOISE * 0.5,
        "в гладкой области история должна была переехать: ошибка {flat:.5}"
    );
    assert_eq!(noisy.restarts_at_end, noisy.restarts_before_zoom, "перенос, а не сброс");
}

#[test]
fn switching_back_to_the_wide_plan_carries_the_history_too() {
    let Some((clean, back)) = SwitchRun::play_round_trip(SceneNoise::Clean) else {
        return;
    };
    let (noisy, noisy_back) = SwitchRun::play_round_trip(SceneNoise::Noisy).expect("gpu");
    assert_eq!(back, noisy_back);
    // Два переноса: на чёткий и обратно на широкий; перезапуск один — первый кадр потока.
    assert_eq!(
        noisy.restarts_at_end, noisy.restarts_before_zoom,
        "обратная смена не сбрасывает историю"
    );
    assert_eq!(noisy.carries_at_end, 2, "туда и обратно — два переноса");
    // Первые кадры широкого плана после обратной смены (там часть поля нового плана шире памяти чёткого).
    let end = noisy.shots.len();
    let plateau = (end - PLATEAU_FRAMES..end)
        .map(|index| error_at(&noisy, &clean, index, FLAT_BOX_WIDE))
        .sum::<f64>()
        / PLATEAU_FRAMES as f64;
    let worst_after_switch = (back + 1..back + 4)
        .map(|index| error_at(&noisy, &clean, index, FLAT_BOX_WIDE))
        .fold(0.0_f64, f64::max);
    assert_eq!(
        noisy.shots[back + 1].kind,
        PlanKind::Wide,
        "после зума назад — широкий план"
    );
    assert!(
        worst_after_switch <= plateau * BACK_SWITCH_NOISE_LIMIT,
        "после смены на широкий шум {worst_after_switch:.5} при плато {plateau:.5}: история не перенесена"
    );
}

/// Наибольший сдвиг картинки между соседними кадрами у неподвижной камеры и устоявшегося зума вне шва, пиксели файла.
const STEADY_SHIFT_LIMIT: f64 = 0.05;
/// Наибольший сдвиг картинки на кадре шва, пиксели файла (центр кадра, оценка по сумме квадратов разностей). До
/// исправления `P1d` шов давал `~0.35` px (`2×`): планы читали плоскость с разной фазой выборки и положение узлов варпа
/// считалось по округлённой «виртуальной» области. Теперь шов не больше доли пикселя; точный замер по пятнам — в
/// `vulkan_video_zoom_geometry.rs`.
const SEAM_SHIFT_LIMIT: f64 = 0.05;

fn largest_shift(shots: &[zoom_switch_rig::FrameShot], range: std::ops::Range<usize>) -> f64 {
    range
        .map(|index| {
            let (dx, dy) = image_shift(&shots[index - 1].image, &shots[index].image);
            dx.abs().max(dy.abs())
        })
        .fold(0.0_f64, f64::max)
}

#[test]
fn a_still_camera_and_still_zoom_keep_the_picture_in_place_through_the_plan_switch_with_and_without_stabilization() {
    for stabilization in [Stabilization::Off, Stabilization::StandardWithStillGyro] {
        // Сцена — гладкие пятна: оценка сдвига по сумме квадратов разностей на текстуре с мелкой деталью врёт на `~0.2` px
        // между планами (чёткий видит деталь, широкий усредняет её), и это не геометрия; на гладких пятнах оценка
        // откалибрована до `~0.01` px.
        let Some(mut rig) = SwitchBench::start_scene(
            SceneNoise::Clean,
            zoom_switch_rig::ScenePattern::Bumps(zoom_switch_rig::BUMP_GRID),
            None,
            stabilization,
        ) else {
            return;
        };
        let mut shots = rig.frames_that_reached_output(10);
        rig.set_zoom(2.0);
        shots.extend(rig.frames_that_reached_output(4 + zoom_switch_rig::REST_FRAMES + 20));
        rig.finish();
        let switch = shots
            .iter()
            .position(|shot| shot.kind == PlanKind::Sharp)
            .expect("зум устоялся: чёткий план");
        assert!(switch >= 8, "до шва есть кадры для сравнения ({stabilization:?})");
        // Вне шва картинка неподвижна у обоих планов: трактовка границ стабилизатора и сетки шумодава её не двигает.
        // Кадры сразу после команды зума (скачок увеличения) в сравнение не входят: берём покой перед швом.
        let before = largest_shift(&shots, switch - 6..switch);
        let after = largest_shift(&shots, switch + 1..shots.len());
        assert!(
            before <= STEADY_SHIFT_LIMIT && after <= STEADY_SHIFT_LIMIT,
            "{stabilization:?}: сдвиг вне шва {before:.3} / {after:.3} px"
        );
        // На шве картинка тоже не двигается.
        let seam = largest_shift(&shots, switch..switch + 1);
        assert!(
            seam <= SEAM_SHIFT_LIMIT,
            "{stabilization:?}: на шве картинка прыгнула на {seam:.3} px (допуск {SEAM_SHIFT_LIMIT})"
        );
    }
}

#[test]
fn the_switch_frame_costs_no_more_cells_and_no_more_denoiser_memory_than_a_regular_frame() {
    let Some(mut rig) = SwitchBench::start_with(SceneNoise::Noisy, None, Stabilization::Off) else {
        return;
    };
    let mut shots = rig.frames_that_reached_output(10);
    rig.set_zoom(2.0);
    shots.extend(rig.frames_that_reached_output(4 + zoom_switch_rig::REST_FRAMES + 10));
    let restarts_at_end = rig.denoise_restarts();
    let carries_at_end = rig.denoise_grid_carries();
    rig.finish();
    let switch = shots
        .iter()
        .position(|shot| shot.kind == PlanKind::Sharp)
        .expect("чёткий план");
    let cells = |shot: &zoom_switch_rig::FrameShot| u64::from(shot.processed.0) * u64::from(shot.processed.1) / 4;
    let wide_cells = cells(&shots[switch - 1]);
    let sharp_cells = cells(&shots[switch]);
    assert!(
        sharp_cells <= wide_cells,
        "чёткий план ({sharp_cells} ячеек) не дороже широкого ({wide_cells})"
    );
    // Память шумодава у обоих планов одного размера: смена не выделяет и не копит видеопамять.
    assert!(
        shots
            .iter()
            .all(|shot| shot.denoise_gpu_bytes == shots[0].denoise_gpu_bytes),
        "видеопамять шумодава не менялась на всём прогоне"
    );
    // Кадр смены — обычный шаг шумодава: ни перезапуска (лишнего прохода «начать заново»), ни второй отправки.
    assert_eq!((restarts_at_end, carries_at_end), (1, 1));
}
