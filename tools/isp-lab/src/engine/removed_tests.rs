//! Тесты среза мозаики и вида «что убрано» на настоящем GPU (полная validation): синтетическая серия через
//! `SeriesWriter`, кадр идёт тем же `run_frame`, что в окне.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение о провале"
)]

use gpu_vulkan::kit_test_support::read_storage_image_rgba;
use lab_stages::stages::passthrough::STAGE as PASSTHROUGH;
use lab_stages::stages::teaching_neighbour_mean::STAGE as NEIGHBOUR_MEAN;

use super::api::{Comparison, IspPath, SettingsSlot, SideSource};
use super::core_tests::{assert_no_validation_errors, defaults, echo, enabled, kit_or_skip, open, plan, side_pixels};
use super::frame_job::{OpenSeries, run_compose_only, run_frame};
use crate::gpu::mosaic_tap::{AfterPlane, TapDemand};
use crate::removed_gain::RemovedGain;
use crate::test_series::{HEIGHT, TestDir, WIDTH, WRITTEN_SEQUENCES, raw_of};
use crate::view::{ComparisonLayout, Side};

const SET_A_ONLY: [SideSource; 1] = [SideSource::SetA];
/// Допуск сравнения с fp16 картинкой: шаг fp16 около 0,5 — 2^-11 ≈ 4,9e-4.
const FP16_TOLERANCE: f32 = 1.0e-3;

/// Сравнение «только вид „что убрано“ набора A на всё окно».
fn removed_a_comparison() -> Comparison {
    Comparison {
        left: SideSource::Product,
        right: SideSource::Removed(SettingsSlot::A),
        layout: ComparisonLayout::Single(Side::Right),
    }
}

/// Пиксели картинки вида «что убрано» набора A (полная точность fp16).
fn removed_pixels(series: &OpenSeries) -> Vec<[f32; 4]> {
    let (image, last_use) = series
        .sides
        .existing_removed(SettingsSlot::A)
        .expect("вид «что убрано» создан")
        .picture()
        .expect("разность записана");
    read_storage_image_rgba(image, last_use).unwrap()
}

/// Кадр `index` с показом вида «что убрано» набора A при усилении `gain`.
fn run_removed_frame(
    kit: &mut super::frame_job::GpuKit,
    series: &mut OpenSeries,
    index: u64,
    reset_memory: bool,
    gain: RemovedGain,
) -> super::frame_job::FrameOutcome {
    series.sides.set_tap_demand(SettingsSlot::A, TapDemand::Wanted);
    let mut frame_plan = plan(removed_a_comparison(), 1 + index);
    frame_plan.removed_gain = gain;
    run_frame(
        kit,
        series,
        index,
        reset_memory,
        Some(frame_plan),
        &SET_A_ONLY,
        IspPath::Quality,
    )
    .unwrap()
}

#[test]
fn removed_view_of_an_empty_or_passthrough_set_is_exactly_grey_everywhere() {
    for (label, set) in [("passthrough", enabled(PASSTHROUGH.id)), ("no-stages", defaults())] {
        let dir = TestDir::new(&format!("removed-grey-{label}"));
        let Some(mut kit) = kit_or_skip(dir.path()) else { return };
        let mut series = open(&dir, [set, defaults()]);
        let outcome = run_removed_frame(&mut kit, &mut series, 0, true, RemovedGain::default());
        let pixels = removed_pixels(&series);
        assert_eq!(pixels.len(), (WIDTH * HEIGHT) as usize);
        let off_grey = pixels.iter().filter(|pixel| **pixel != [0.5, 0.5, 0.5, 1.0]).count();
        assert_eq!(off_grey, 0, "{label}: пикселей не ровно серых: {off_grey}");
        // До окна серый тоже дошёл: картинка окна одноцветна (вид собран тем же compose).
        let composed = outcome.composed.expect("картинка окна собрана");
        let first = &composed.picture.rgba8[0..3];
        assert!(
            composed
                .picture
                .rgba8
                .chunks_exact(4)
                .all(|pixel| &pixel[0..3] == first),
            "{label}: картинка окна не одноцветна"
        );
        assert_no_validation_errors(&kit);
    }
}

#[test]
fn removed_view_equals_the_gained_difference_of_the_taps_and_the_echo_formula_holds() {
    let dir = TestDir::new("removed-echo");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let weight = 0.5_f32;
    let mut series = open(&dir, [echo(f64::from(weight)), defaults()]);
    let gain = RemovedGain::try_new(16.0).unwrap();

    // Кадр 0: память эха пуста — «после» равно «до».
    run_removed_frame(&mut kit, &mut series, 0, true, gain);
    let tap = series.sides.existing_quality(SideSource::SetA).unwrap().tap().unwrap();
    let before_first = tap.read_before_blocking().unwrap();
    assert_eq!(
        tap.read_after_blocking().unwrap(),
        before_first,
        "первый кадр эха проходит нетронутым"
    );
    assert!(removed_pixels(&series).iter().all(|pixel| pixel[0] == 0.5));

    // Кадр 1: эхо смешивает кадр с памятью (память = выход прошлого кадра = «до» кадра 0).
    run_removed_frame(&mut kit, &mut series, 1, false, gain);
    let tap = series.sides.existing_quality(SideSource::SetA).unwrap().tap().unwrap();
    let before = tap.read_before_blocking().unwrap();
    let after = tap.read_after_blocking().unwrap();
    assert_eq!(tap.planes().unwrap().after_kind, AfterPlane::Separate);
    // Формула эха считается независимо от обеих копий: выход = текущий + w · (память − текущий).
    let mut max_formula_error = 0.0_f32;
    for ((current, remembered), echoed) in before.iter().zip(&before_first).zip(&after) {
        let expected = current + weight * (remembered - current);
        max_formula_error = max_formula_error.max((expected - echoed).abs());
    }
    assert!(
        max_formula_error < 1.0e-5,
        "«после» разошлось с формулой эха на {max_formula_error}"
    );
    // Вид — это 0,5 + (до − после) · усиление по каждому отсчёту.
    let removed = removed_pixels(&series);
    let mut nonzero = 0_usize;
    for ((pixel, before), after) in removed.iter().zip(&before).zip(&after) {
        let expected = gain.shown_level(before - after);
        // Яркие пиксели выходят за 0…1 только при очень больших разностях: сравниваем в рабочем диапазоне fp16.
        assert!(
            (pixel[0] - expected).abs() <= FP16_TOLERANCE.max(expected.abs() * 1.0e-3),
            "вид {} против формулы {expected}",
            pixel[0]
        );
        assert_eq!(pixel[0], pixel[1]);
        assert_eq!(pixel[0], pixel[2]);
        if (pixel[0] - 0.5).abs() > FP16_TOLERANCE {
            nonzero += 1;
        }
    }
    assert!(
        nonzero > removed.len() / 10,
        "эхо убрало заметное: ненулевых отсчётов {nonzero}"
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn changing_the_gain_recomposes_from_the_retained_taps_without_a_new_frame() {
    let dir = TestDir::new("removed-gain");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [echo(0.5), defaults()]);
    run_removed_frame(&mut kit, &mut series, 0, true, RemovedGain::default());
    run_removed_frame(&mut kit, &mut series, 1, false, RemovedGain::try_new(2.0).unwrap());
    let weak = removed_pixels(&series);
    let tap = series.sides.existing_quality(SideSource::SetA).unwrap().tap().unwrap();
    let before = tap.read_before_blocking().unwrap();
    let after = tap.read_after_blocking().unwrap();

    let mut strong_plan = plan(removed_a_comparison(), 99);
    strong_plan.removed_gain = RemovedGain::try_new(32.0).unwrap();
    run_compose_only(&mut kit, &mut series, strong_plan).unwrap();
    let strong = removed_pixels(&series);
    // Тот же кадр, другое усиление: каждый отсчёт пересчитан из тех же срезов.
    for (index, pixel) in strong.iter().enumerate() {
        let expected = strong_plan.removed_gain.shown_level(before[index] - after[index]);
        assert!(
            (pixel[0] - expected).abs() <= FP16_TOLERANCE.max(expected.abs() * 1.0e-3),
            "отсчёт {index}: {} против {expected}",
            pixel[0]
        );
    }
    assert_ne!(weak, strong, "усиление ×2 и ×32 дали одну картинку");
    assert_no_validation_errors(&kit);
}

#[test]
fn the_before_tap_is_the_levels_plane_the_stage_sees_and_passthrough_leaves_it_bit_identical() {
    let dir = TestDir::new("tap-before");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [enabled(PASSTHROUGH.id), defaults()]);
    run_removed_frame(&mut kit, &mut series, 0, true, RemovedGain::default());
    let tap = series.sides.existing_quality(SideSource::SetA).unwrap().tap().unwrap();
    let before = tap.read_before_blocking().unwrap();
    let after = tap.read_after_blocking().unwrap();
    assert_eq!(before, after, "пустая стадия не меняет плоскость");
    assert_eq!(before.len(), (WIDTH * HEIGHT) as usize);

    // Независимая проверка по исходным кодам RAW: плоскость = (код − 64) / 959 · коэффициент канала, причём
    // коэффициент (баланс белого, виньетирования у синтетики нет) один на позицию в квадрате 2×2.
    let raw = raw_of(WRITTEN_SEQUENCES[0]);
    let mut factors: [Option<f32>; 4] = [None; 4];
    let mut checked = 0_usize;
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let code = raw.samples[(y * WIDTH + x) as usize];
            if !(120..=500).contains(&code) {
                continue;
            }
            let level = f32::from(code - 64) / 959.0;
            let factor = before[(y * WIDTH + x) as usize] / level;
            let slot = &mut factors[((y & 1) * 2 + (x & 1)) as usize];
            match slot {
                None => *slot = Some(factor),
                Some(first) => assert!(
                    (*first - factor).abs() <= first.abs() * 1.0e-4,
                    "в ({x},{y}) коэффициент {factor}, на этой позиции был {first}"
                ),
            }
            checked += 1;
        }
    }
    assert!(checked > 1000, "проверено отсчётов: {checked}");
    // Баланс белого — усиления «телефона» (кадр BGGR: в квадрате 2×2 синий, зелёный, зелёный, красный): плоскость
    // совпадает со значением по формуле в абсолюте, а не только с точностью до общего множителя.
    let [red, green_even, green_odd, blue] = crate::test_series::PHONE_GAINS;
    let expected = [blue, green_even, green_odd, red];
    for (slot, (found, wanted)) in factors.iter().zip(expected).enumerate() {
        let found = found.expect("позиция в квадрате встретилась");
        assert!(
            (found - wanted).abs() <= wanted * 1.0e-4,
            "позиция {slot}: коэффициент {found}, ожидался {wanted}"
        );
    }
    assert_no_validation_errors(&kit);
}

/// Эталон учебной стадии «среднее соседей» (сила 1) на CPU: одноцветные соседи 3×3 с шагом 2, только внутри кадра,
/// тот же порядок сложения, что в шейдере `lab-stages`.
fn neighbour_mean(plane: &[f32]) -> Vec<f32> {
    let (width, height) = (i64::from(WIDTH), i64::from(HEIGHT));
    let mut result = Vec::with_capacity(plane.len());
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0_f32;
            let mut count = 0_u16;
            for (dx, dy) in [-2_i64, 0, 2]
                .into_iter()
                .flat_map(|dy| [(-2_i64, dy), (0, dy), (2, dy)])
            {
                let (nx, ny) = (x + dx, y + dy);
                if (0..width).contains(&nx) && (0..height).contains(&ny) {
                    sum += plane[(ny * width + nx) as usize];
                    count += 1;
                }
            }
            let current = plane[(y * width + x) as usize];
            result.push(current + 1.0 * (sum / f32::from(count) - current));
        }
    }
    result
}

#[test]
fn with_a_neighbour_stage_the_before_tap_is_the_levels_plane_and_the_after_tap_is_the_neighbour_mean() {
    // Режим шва «чтение соседей»: «до» читается не из мозаики, а из отдельной плоскости выхода уровней.
    let levels_dir = TestDir::new("tap-neighbours-levels");
    let Some(mut kit) = kit_or_skip(levels_dir.path()) else {
        return;
    };
    let mut levels_series = open(&levels_dir, [enabled(PASSTHROUGH.id), defaults()]);
    run_removed_frame(&mut kit, &mut levels_series, 0, true, RemovedGain::default());
    let levels = levels_series
        .sides
        .existing_quality(SideSource::SetA)
        .unwrap()
        .tap()
        .unwrap()
        .read_before_blocking()
        .unwrap();

    let dir = TestDir::new("tap-neighbours");
    let mut series = open(&dir, [enabled(NEIGHBOUR_MEAN.id), defaults()]);
    run_removed_frame(&mut kit, &mut series, 0, true, RemovedGain::default());
    let tap = series.sides.existing_quality(SideSource::SetA).unwrap().tap().unwrap();
    let before = tap.read_before_blocking().unwrap();
    let after = tap.read_after_blocking().unwrap();
    assert_eq!(tap.planes().unwrap().after_kind, AfterPlane::Separate);
    assert_eq!(before, levels, "«до» — не выход уровней");
    let expected = neighbour_mean(&before);
    let error = after
        .iter()
        .zip(&expected)
        .map(|(found, wanted)| (found - wanted).abs())
        .fold(0.0_f32, f32::max);
    assert!(error <= 2.0e-6, "«после» разошлось со средним соседей на {error}");
    assert_ne!(before, after, "среднее соседей ничего не изменило");
    assert_no_validation_errors(&kit);
}

#[test]
fn without_enabled_stages_the_after_tap_is_the_before_tap_by_definition_and_no_second_buffer_is_made() {
    let dir = TestDir::new("tap-same");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open(&dir, [defaults(), defaults()]);
    run_removed_frame(&mut kit, &mut series, 0, true, RemovedGain::default());
    let tap = series.sides.existing_quality(SideSource::SetA).unwrap().tap().unwrap();
    assert_eq!(tap.planes().unwrap().after_kind, AfterPlane::SameAsBefore);
    // Картинка набора без стадий равна продуктовой, срез её не тронул.
    let picture_with_tap = side_pixels(&series, SideSource::SetA);
    let mut plain = open(&TestDir::new("tap-same-plain"), [defaults(), defaults()]);
    run_frame(&mut kit, &mut plain, 0, true, None, &SET_A_ONLY, IspPath::Quality).unwrap();
    assert_eq!(
        picture_with_tap,
        side_pixels(&plain, SideSource::SetA),
        "срез изменил картинку стороны"
    );
    assert!(
        plain
            .sides
            .existing_quality(SideSource::SetA)
            .unwrap()
            .tap()
            .unwrap()
            .planes()
            .is_none()
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn removed_sources_use_the_sets_own_side_instead_of_a_second_chain() {
    use crate::engine::sides::Sides;
    let comparison = removed_a_comparison();
    assert_eq!(Sides::needed(IspPath::Quality, &comparison), vec![SideSource::SetA]);
    assert_eq!(
        Sides::removed_slots(IspPath::Quality, &comparison),
        vec![SettingsSlot::A]
    );
    assert!(Sides::removed_slots(IspPath::Viewfinder, &comparison).is_empty());
    assert!(Sides::removed_slots(IspPath::Quality, &Comparison::before_after()).is_empty());
}

/// Снимок вида «что убрано» на настоящей серии: кадр 1 серии `ISP_LAB_REAL_SERIES` с эхом 0,7, картинка окна
/// пишется в файл `ISP_LAB_DUMP_PPM` (формат PPM). Для просмотра глазами; обычный прогон его пропускает.
#[test]
#[ignore = "нужна настоящая серия и путь файла: ISP_LAB_REAL_SERIES, ISP_LAB_DUMP_PPM"]
fn real_series_removed_view_is_dumped_for_a_look() {
    let (Ok(series_dir), Ok(target)) = (std::env::var("ISP_LAB_REAL_SERIES"), std::env::var("ISP_LAB_DUMP_PPM")) else {
        panic!("ISP_LAB_REAL_SERIES и ISP_LAB_DUMP_PPM не заданы");
    };
    let dir = TestDir::new("removed-real");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = OpenSeries::open(
        std::path::Path::new(&series_dir),
        [echo(0.7), defaults()],
        isp_vulkan::quality::StreamGeneration(1),
    )
    .unwrap()
    .0;
    run_removed_frame(&mut kit, &mut series, 0, true, RemovedGain::default());
    let outcome = run_removed_frame(&mut kit, &mut series, 1, false, RemovedGain::try_new(32.0).unwrap());
    let picture = outcome.composed.unwrap().picture;
    let mut bytes = format!("P6\n{} {}\n255\n", picture.extent.width, picture.extent.height).into_bytes();
    for pixel in picture.rgba8.chunks_exact(4) {
        bytes.extend_from_slice(&pixel[0..3]);
    }
    std::fs::write(target, bytes).unwrap();
}
