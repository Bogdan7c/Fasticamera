//! Тесты вида «Совмещение» на настоящем GPU и в потоке движка: синтетическая серия с известным сдвигом, кадр идёт тем
//! же `run_frame`, что в окне, картинка читается обратно и сверяется с формулой шейдера по каждому пикселю.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение о провале"
)]

use std::time::{Duration, Instant};

use gpu_vulkan::kit_test_support::read_storage_image_rgba;
use isp_vulkan::quality::StreamGeneration;

use super::alignment::motion_series::{HEIGHT, MotionSeriesSpec, WIDTH, test_profile, write_motion_series};
use super::alignment_api::{AlignmentDisplay, AlignmentOutcome, NoPreviousReason, PreviousFrameOrigin};
use super::api::{Comparison, EngineCommand, EngineSnapshot, IspPath, SideSource};
use super::core_tests::{assert_no_validation_errors, config, defaults, kit_or_skip, plan};
use super::frame_job::{ComposePlan, FrameOutcome, GpuKit, OpenSeries, run_compose_only, run_frame};
use super::sides::Sides;
use crate::playback::PlaybackCommand;
use crate::removed_gain::RemovedGain;
use crate::test_series::TestDir;
use crate::view::{ComparisonLayout, PixelExtent, Side, ViewTransform};

/// Допуск сравнения с fp16 картинкой: шаг fp16 около 0,5 — 2^-11 ≈ 4,9e-4.
const FP16_TOLERANCE: f32 = 1.0e-3;
/// Окно сборки: меньше кадра, чтобы тест не копил мегапиксели.
const VIEWPORT: PixelExtent = PixelExtent {
    width: 384,
    height: 288,
};

/// Сдвиги окон кадров 0…3: кадр 1 лёг на 0 со сдвигом (8, 4), кадр 2 на 1 — (−2, 2), кадр 3 — как 2.
const OFFSETS: [(i32, i32); 4] = [(0, 0), (8, 4), (6, 6), (6, 6)];

fn comparison(left: AlignmentDisplay, right: AlignmentDisplay, layout: ComparisonLayout) -> Comparison {
    Comparison {
        left: SideSource::Alignment(left),
        right: SideSource::Alignment(right),
        layout,
    }
}

/// Показ одного варианта на всё окно.
fn single(display: AlignmentDisplay) -> Comparison {
    comparison(display, display, ComparisonLayout::Single(Side::Right))
}

fn frame_plan(comparison: Comparison, generation: u64, gain: RemovedGain) -> ComposePlan {
    let frame = PixelExtent {
        width: WIDTH,
        height: HEIGHT,
    };
    let mut frame_plan = plan(comparison, generation);
    frame_plan.viewport = VIEWPORT;
    frame_plan.view = ViewTransform::fit(frame);
    frame_plan.removed_gain = gain;
    frame_plan.probe = None;
    frame_plan
}

fn open_motion(dir: &TestDir, offsets: &[(i32, i32)]) -> OpenSeries {
    let series_dir = write_motion_series(
        dir.path(),
        "20261130-120000_cam2",
        &MotionSeriesSpec::with_offsets(offsets),
    );
    OpenSeries::open_with_motion(
        &series_dir,
        [defaults(), defaults()],
        StreamGeneration(1),
        &test_profile(dir.path()),
        &crate::engine::stage_facts::noise::load_noise_table(&crate::config::default_noise_table_path()),
    )
    .unwrap()
    .0
}

fn run_alignment_frame(
    kit: &mut GpuKit,
    series: &mut OpenSeries,
    index: u64,
    comparison: Comparison,
    gain: RemovedGain,
) -> FrameOutcome {
    let plan = frame_plan(comparison, 1 + index, gain);
    // Сторон ISP вид не требует: список пуст.
    assert!(Sides::needed(IspPath::Quality, &plan.comparison).is_empty());
    run_frame(kit, series, index, index == 0, Some(plan), &[], IspPath::Quality).unwrap()
}

fn picture(series: &OpenSeries, display: AlignmentDisplay) -> Vec<[f32; 4]> {
    let (image, last_use) = series.alignment.picture(display).expect("картинка варианта записана");
    read_storage_image_rgba(image, last_use).unwrap()
}

fn within(actual: f32, expected: f32) -> bool {
    (actual - expected).abs() <= FP16_TOLERANCE.max(expected.abs() * 1.0e-3)
}

/// Средняя |пиксель − 0,5| картинки: сколько в ней «не серого».
fn mean_off_grey(pixels: &[[f32; 4]]) -> f64 {
    pixels
        .iter()
        .map(|pixel| f64::from((pixel[0] - 0.5).abs()))
        .sum::<f64>()
        / pixels.len() as f64
}

#[test]
fn the_first_frame_is_exactly_grey_and_the_next_one_shows_the_difference_by_the_shader_formula() {
    let dir = TestDir::new("alignment-gpu");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_motion(&dir, &OFFSETS);
    let gain = RemovedGain::try_new(8.0).unwrap();
    let shutter = comparison(
        AlignmentDisplay::Unaligned,
        AlignmentDisplay::Aligned,
        ComparisonLayout::Shutter { split: 0.5 },
    );

    // Кадр 0: прошлого нет — обе картинки ровно серые, до окна серый тоже дошёл.
    let first = run_alignment_frame(&mut kit, &mut series, 0, shutter, gain);
    for display in [AlignmentDisplay::Aligned, AlignmentDisplay::Unaligned] {
        let pixels = picture(&series, display);
        assert_eq!(pixels.len(), (WIDTH * HEIGHT) as usize);
        let off_grey = pixels.iter().filter(|pixel| **pixel != [0.5, 0.5, 0.5, 1.0]).count();
        assert_eq!(off_grey, 0, "{display:?}: не серых пикселей {off_grey}");
    }
    let composed = first.composed.as_ref().expect("картинка окна собрана");
    assert_eq!(composed.picture.extent, VIEWPORT);
    let report = series.alignment.report().unwrap();
    assert_eq!(
        report.outcome,
        AlignmentOutcome::NoPreviousFrame(NoPreviousReason::FirstFrameOfSeries)
    );
    // Серому кадру плоскости не нужны: буферы-заглушки на один отсчёт, а не на сетку кадра.
    assert_eq!(series.alignment.gpu().and_then(|gpu| gpu.plane_grid()), Some((1, 1)));

    // Кадр 1: обе картинки — формула шейдера по плоскостям CPU в каждом пикселе.
    let second = run_alignment_frame(&mut kit, &mut series, 1, shutter, gain);
    let planes = series
        .alignment
        .tracker()
        .latest()
        .and_then(|result| result.planes.clone())
        .expect("плоскости кадра 1");
    let aligned = picture(&series, AlignmentDisplay::Aligned);
    let unaligned = picture(&series, AlignmentDisplay::Unaligned);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let plane_index = ((y / 2) * planes.width + x / 2) as usize;
            let pixel = (y * WIDTH + x) as usize;
            let with = gain.shown_level(planes.current[plane_index] - planes.previous_aligned[plane_index]);
            let without = gain.shown_level(planes.current[plane_index] - planes.previous_unaligned[plane_index]);
            assert!(
                within(aligned[pixel][0], with),
                "с совмещением ({x}, {y}): {} против {with}",
                aligned[pixel][0]
            );
            assert!(
                within(unaligned[pixel][0], without),
                "без совмещения ({x}, {y}): {} против {without}",
                unaligned[pixel][0]
            );
            assert_eq!(aligned[pixel][0], aligned[pixel][1], "серая разность: R = G");
        }
    }
    // Сдвиг заложен: без совмещения контуров на порядок больше, чем с ним.
    let (with_means, without_means) = (mean_off_grey(&aligned), mean_off_grey(&unaligned));
    assert!(
        with_means * 3.0 < without_means,
        "с совмещением {with_means}, без {without_means}"
    );
    // Картинка окна поменялась: шторка показывает обе половины, а не одну серую заливку.
    assert_ne!(
        first.composed.map(|c| c.picture.rgba8),
        second.composed.map(|c| c.picture.rgba8)
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn the_overlay_puts_the_previous_frame_in_magenta_and_the_current_in_green() {
    let dir = TestDir::new("alignment-overlay");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_motion(&dir, &OFFSETS);
    let gain = RemovedGain::default();
    run_alignment_frame(&mut kit, &mut series, 0, single(AlignmentDisplay::Overlay), gain);
    run_alignment_frame(&mut kit, &mut series, 1, single(AlignmentDisplay::Overlay), gain);
    let planes = series.alignment.tracker().latest().unwrap().planes.clone().unwrap();
    let overlay = picture(&series, AlignmentDisplay::Overlay);
    for y in (0..HEIGHT).step_by(3) {
        for x in (0..WIDTH).step_by(3) {
            let plane_index = ((y / 2) * planes.width + x / 2) as usize;
            let [red, green, blue, alpha] = overlay[(y * WIDTH + x) as usize];
            assert!(
                within(red, planes.previous_aligned[plane_index]),
                "R = прошлый ({x}, {y})"
            );
            assert!(
                within(blue, planes.previous_aligned[plane_index]),
                "B = прошлый ({x}, {y})"
            );
            assert!(within(green, planes.current[plane_index]), "G = текущий ({x}, {y})");
            assert_eq!(alpha, 1.0);
        }
    }
    assert_no_validation_errors(&kit);
}

#[test]
fn a_gain_change_rebuilds_the_picture_from_the_stored_planes_without_a_new_answer() {
    let dir = TestDir::new("alignment-gain");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_motion(&dir, &OFFSETS);
    let aligned_only = single(AlignmentDisplay::Aligned);
    run_alignment_frame(
        &mut kit,
        &mut series,
        0,
        aligned_only,
        RemovedGain::try_new(2.0).unwrap(),
    );
    run_alignment_frame(
        &mut kit,
        &mut series,
        1,
        aligned_only,
        RemovedGain::try_new(2.0).unwrap(),
    );
    let generation_before = series.alignment.tracker().latest().unwrap().generation;
    let weak = picture(&series, AlignmentDisplay::Aligned);

    let strong_gain = RemovedGain::try_new(32.0).unwrap();
    run_compose_only(&mut kit, &mut series, frame_plan(aligned_only, 10, strong_gain)).unwrap();
    let strong = picture(&series, AlignmentDisplay::Aligned);
    let planes = series.alignment.tracker().latest().unwrap().planes.clone().unwrap();
    assert_eq!(
        series.alignment.tracker().latest().unwrap().generation,
        generation_before,
        "смена усиления не пересчитывает совмещение"
    );
    assert!(
        mean_off_grey(&strong) > 8.0 * mean_off_grey(&weak),
        "усиление ×16 должно усилить разность"
    );
    for (index, pixel) in strong.iter().enumerate().step_by(7) {
        let (x, y) = (index as u32 % WIDTH, index as u32 / WIDTH);
        let plane_index = ((y / 2) * planes.width + x / 2) as usize;
        let expected = strong_gain.shown_level(planes.current[plane_index] - planes.previous_aligned[plane_index]);
        assert!(within(pixel[0], expected), "({x}, {y}): {} против {expected}", pixel[0]);
    }
    assert_no_validation_errors(&kit);
}

#[test]
fn a_seek_reads_the_previous_frame_from_disk_and_the_view_still_shows_the_difference() {
    let dir = TestDir::new("alignment-seek");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_motion(&dir, &OFFSETS);
    let gain = RemovedGain::default();
    run_alignment_frame(&mut kit, &mut series, 0, single(AlignmentDisplay::Aligned), gain);
    run_alignment_frame(&mut kit, &mut series, 1, single(AlignmentDisplay::Aligned), gain);
    // Перемотка на кадр 3: кадры подряд не шли.
    run_alignment_frame(&mut kit, &mut series, 3, single(AlignmentDisplay::Aligned), gain);
    let report = series.alignment.report().unwrap();
    let previous = report.previous.expect("прошлый кадр прочитан");
    assert_eq!(
        (previous.index, previous.origin),
        (2, PreviousFrameOrigin::ReadFromDisk)
    );
    assert!(
        matches!(report.outcome, AlignmentOutcome::Measured(_)),
        "{:?}",
        report.outcome
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn the_alignment_view_is_not_computed_while_it_is_not_shown() {
    let dir = TestDir::new("alignment-lazy");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_motion(&dir, &OFFSETS);
    // Обычное сравнение: стороны ISP считаются, вид «Совмещение» — нет (ни отчёта, ни памяти, ни картинки).
    let sides = [SideSource::Product, SideSource::SetA];
    let plan = frame_plan(Comparison::before_after(), 1, RemovedGain::default());
    run_frame(&mut kit, &mut series, 0, true, Some(plan), &sides, IspPath::Quality).unwrap();
    assert!(
        series.alignment.report().is_none(),
        "вид не показан — совмещение не считалось"
    );
    assert_eq!(series.alignment.tracker().remembered_frame(), None);
    assert!(series.alignment.picture(AlignmentDisplay::Aligned).is_err());
    assert_no_validation_errors(&kit);
}

// ---- Поток движка ----

/// Ждёт состояния движка; ошибка движка проваливает тест сразу.
fn wait_until(engine: &super::EngineHandle, mut condition: impl FnMut(&EngineSnapshot) -> bool) -> EngineSnapshot {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let snapshot = engine.snapshot();
        if condition(&snapshot) {
            return snapshot;
        }
        assert!(snapshot.error.is_none(), "движок сообщил ошибку: {:?}", snapshot.error);
        assert!(Instant::now() < deadline, "не дождались состояния: {snapshot:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_engine_thread_shows_alignment_numbers_for_a_known_shift_and_forgets_them_when_the_view_is_left() {
    let dir = TestDir::new("alignment-engine");
    if kit_or_skip(dir.path()).is_none() {
        return;
    }
    let series_dir = write_motion_series(
        dir.path(),
        "20261130-130000_cam2",
        &MotionSeriesSpec::with_offsets(&OFFSETS),
    );
    test_profile(dir.path()).expect("тестовый профиль читается");
    let mut engine_config = config(dir.path());
    engine_config.motion_profile = dir.path().join("camera-motion-test.json");
    let engine = super::EngineHandle::spawn(engine_config, Box::new(|| {})).unwrap();
    engine.send(EngineCommand::SetViewport(VIEWPORT));
    engine.send(EngineCommand::OpenSeries(series_dir));
    // Обычное сравнение: числа совмещения не публикуются.
    let shown = wait_until(&engine, |snapshot| {
        snapshot.frame.as_ref().is_some_and(|frame| frame.index == 0)
    });
    assert!(shown.alignment.is_none());

    // Включили вид на паузе: кадр пересчитывается и картинка с цифрами приходит без ошибки (кадр 0 — «нет прошлого»).
    engine.send(EngineCommand::SetComparison(single(AlignmentDisplay::Aligned)));
    let first = wait_until(&engine, |snapshot| snapshot.alignment.is_some());
    assert_eq!(
        first.alignment.unwrap().outcome,
        AlignmentOutcome::NoPreviousFrame(NoPreviousReason::FirstFrameOfSeries)
    );

    // Шаг вперёд: ответ с заложенным сдвигом (8, 4).
    engine.send(EngineCommand::Playback(PlaybackCommand::StepForward));
    let second = wait_until(&engine, |snapshot| {
        snapshot.frame.as_ref().is_some_and(|frame| frame.index == 1)
            && snapshot
                .alignment
                .as_ref()
                .is_some_and(|report| report.frame_index == 1)
    });
    let report = second.alignment.unwrap();
    let AlignmentOutcome::Measured(numbers) = report.outcome else {
        panic!("ждали ответ, а вышло {:?}", report.outcome);
    };
    assert!((numbers.final_center_shift.dx - 8.0).abs() < 0.1 && (numbers.final_center_shift.dy - 4.0).abs() < 0.1);
    assert!(numbers.difference.aligned_percent * 3.0 < numbers.difference.unaligned_percent);
    assert!(second.picture.is_some());

    // Перемотка: прошлый кадр прочитан с диска, ответ снова есть.
    engine.send(EngineCommand::Playback(PlaybackCommand::Seek(3)));
    let sought = wait_until(&engine, |snapshot| {
        snapshot
            .alignment
            .as_ref()
            .is_some_and(|report| report.frame_index == 3)
    });
    let previous = sought.alignment.unwrap().previous.unwrap();
    assert_eq!(
        (previous.index, previous.origin),
        (2, PreviousFrameOrigin::ReadFromDisk)
    );

    // Ушли из вида: числа пропали, картинка осталась.
    engine.send(EngineCommand::SetComparison(Comparison::before_after()));
    let left = wait_until(&engine, |snapshot| snapshot.alignment.is_none());
    assert!(left.picture.is_some());
    assert_eq!(left.error, None);
}

#[test]
fn a_series_without_a_motion_profile_shows_a_named_reason_instead_of_failing() {
    let dir = TestDir::new("alignment-no-profile");
    if kit_or_skip(dir.path()).is_none() {
        return;
    }
    let series_dir = write_motion_series(
        dir.path(),
        "20261130-140000_cam2",
        &MotionSeriesSpec::with_offsets(&OFFSETS[..2]),
    );
    let mut engine_config = config(dir.path());
    engine_config.motion_profile = dir.path().join("нет-такого-профиля.json");
    let engine = super::EngineHandle::spawn(engine_config, Box::new(|| {})).unwrap();
    engine.send(EngineCommand::SetViewport(VIEWPORT));
    engine.send(EngineCommand::SetComparison(single(AlignmentDisplay::Aligned)));
    engine.send(EngineCommand::OpenSeries(series_dir));
    let shown = wait_until(&engine, |snapshot| snapshot.alignment.is_some());
    match shown.alignment.unwrap().outcome {
        AlignmentOutcome::Unavailable(super::alignment_api::AlignmentUnavailable::ProfileNotLoaded(text)) => {
            assert!(text.contains("нет-такого-профиля.json"), "{text}");
        }
        other => panic!("{other:?}"),
    }
    assert!(
        shown.picture.is_some(),
        "вид без профиля — серая картинка, а не пустое окно"
    );
    assert_eq!(shown.error, None);
}

#[test]
fn leaving_the_view_releases_its_memory_and_coming_back_reads_the_previous_frame_from_disk() {
    let dir = TestDir::new("alignment-release");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_motion(&dir, &OFFSETS);
    let gain = RemovedGain::default();
    run_alignment_frame(&mut kit, &mut series, 0, single(AlignmentDisplay::Aligned), gain);
    run_alignment_frame(&mut kit, &mut series, 1, single(AlignmentDisplay::Aligned), gain);
    assert!(series.alignment.holds_memory());
    assert!(
        series.alignment.tracker().side_reader_is_open(),
        "гироскоп пары читается вторым читателем"
    );

    // Ушли на обычное сравнение: память вида отпущена (пирамида, плоскости, буферы GPU, второй читатель).
    let sides = [SideSource::Product, SideSource::SetA];
    let plan = frame_plan(Comparison::before_after(), 20, gain);
    run_frame(&mut kit, &mut series, 2, false, Some(plan), &sides, IspPath::Quality).unwrap();
    assert!(
        !series.alignment.holds_memory(),
        "память вида живёт, хотя он не показан"
    );
    assert!(series.alignment.report().is_none());
    assert!(
        !series.alignment.tracker().side_reader_is_open(),
        "второй читатель серии держит файлы, хотя вид не показан"
    );

    // Вернулись на кадре 3: память пуста, прошлый кадр 2 читается с диска, ответ верный (сдвиг 2→3 нулевой).
    run_alignment_frame(&mut kit, &mut series, 3, single(AlignmentDisplay::Aligned), gain);
    let report = series.alignment.report().unwrap();
    assert_eq!(report.previous.unwrap().origin, PreviousFrameOrigin::ReadFromDisk);
    let AlignmentOutcome::Measured(numbers) = &report.outcome else {
        panic!("{:?}", report.outcome);
    };
    assert!(numbers.final_center_shift.length() < 0.1);
    assert_no_validation_errors(&kit);
}

#[test]
fn a_recompose_after_the_view_gpu_was_discarded_restores_the_same_picture() {
    let dir = TestDir::new("alignment-restore");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let mut series = open_motion(&dir, &OFFSETS);
    let gain = RemovedGain::default();
    let aligned = single(AlignmentDisplay::Aligned);
    run_alignment_frame(&mut kit, &mut series, 0, aligned, gain);
    run_alignment_frame(&mut kit, &mut series, 1, aligned, gain);
    let before = picture(&series, AlignmentDisplay::Aligned);
    kit.context.wait_idle().unwrap();
    series.alignment.discard_gpu();
    run_compose_only(&mut kit, &mut series, frame_plan(aligned, 30, gain)).unwrap();
    assert_eq!(picture(&series, AlignmentDisplay::Aligned), before);
    assert_no_validation_errors(&kit);
}

#[test]
fn a_windowless_snapshot_of_the_alignment_view_writes_a_png_of_the_requested_size_and_a_text_with_the_status() {
    use crate::config::StartView;
    use crate::png_writer::tests::decode_rgba8;
    use crate::snapshot::{SnapshotJob, capture, write_files};
    use crate::ui::snapshot_comparison;

    let dir = TestDir::new("alignment-snapshot");
    if kit_or_skip(dir.path()).is_none() {
        return;
    }
    let series_dir = write_motion_series(
        dir.path(),
        "20261130-150000_cam2",
        &MotionSeriesSpec::with_offsets(&OFFSETS),
    );
    test_profile(dir.path()).expect("тестовый профиль читается");
    let mut engine_config = config(dir.path());
    engine_config.motion_profile = dir.path().join("camera-motion-test.json");
    let engine = super::EngineHandle::spawn(engine_config, Box::new(|| {})).unwrap();
    let job = SnapshotJob {
        series: series_dir,
        comparison: snapshot_comparison(StartView::Alignment),
        size: PixelExtent {
            width: 320,
            height: 240,
        },
        zoom: None,
        center: None,
        frame: Some(1),
        path: crate::engine::api::IspPath::Quality,
        set_a: None,
        set_b: None,
        demosaic_a: crate::engine::api::LabDemosaic::Menon,
        demosaic_b: crate::engine::api::LabDemosaic::Menon,
        warmup_frames: 3,
        run_measures: false,
    };
    let (snapshot, speed) = capture(&engine, &job).unwrap();
    let output = dir.path().join("view.png");
    let run = crate::ui::SnapshotRun {
        comparison: job.comparison,
        speed: Some(speed),
    };
    write_files(&output, &snapshot, &run).unwrap();

    let (width, height, pixels) = decode_rgba8(&std::fs::read(&output).unwrap());
    assert_eq!((width, height), (320, 240));
    assert_eq!(
        pixels,
        snapshot.picture.as_ref().unwrap().rgba8,
        "PNG — та же картинка, что у движка"
    );
    // Кадр 1 сдвинут относительно кадра 0: разность не серая заливка.
    assert!(
        pixels.chunks_exact(4).any(|pixel| pixel[0] != pixels[0]),
        "картинка вида — одноцветная заливка"
    );
    let text = std::fs::read_to_string(dir.path().join("view.png.txt")).unwrap();
    assert!(text.contains("Совмещение: Ответ получен"), "{text}");
    assert!(
        text.contains("Сдвиг у оси: итог: 8,9"),
        "сдвиг (8, 4) = 8,9 px по длине: {text}"
    );
    assert!(text.contains("Кадры: 1 и прошлый 0"), "{text}");
}
