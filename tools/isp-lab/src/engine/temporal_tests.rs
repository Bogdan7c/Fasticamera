//! Стадии временного слоя в движке стенда на настоящем GPU: факты кадра (модель шума из таблицы репозитория, движение
//! из модуля движения по синтетической серии с известным сдвигом), исходы кадров, карта накопления и её вид,
//! видоискатель набора (передний проход → стадия → видоискатель из плоскости), снимки без окна.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение о провале"
)]

use std::time::Instant;

use camera_motion::MotionAnswer;
use denoise_model::RestartReason;
use gpu_vulkan::kit_test_support::read_storage_image_rgba;
use isp_vulkan::quality::StreamGeneration;
use lab_stages::stages::teaching_echo;
use lab_stages::stages::temporal::common_knobs::{ALIGNMENT, ALIGNMENT_TOLERANCE, MEMORY_FORM};
use lab_stages::stages::temporal::{clamp, noise_check};
use lab_stages::{SettingsSet, StageActivity, StageFrameOutcome, StageId, StageMemoryState, StageRestart};

use super::alignment::motion_series::{HEIGHT, MotionSeriesSpec, WIDTH, test_profile, write_motion_series};
use super::api::{Comparison, IspPath, SettingsSlot, SideSource};
use super::core_tests::{assert_no_validation_errors, config, defaults, kit_or_skip, plan};
use super::frame_job::{GpuKit, OpenSeries, run_frame};
use crate::test_series::TestDir;
use crate::view::{ComparisonLayout, PixelExtent, Side, ViewTransform};

/// Сдвиги окон кадров: камера идёт по сцене на несколько пикселей за кадр (совмещение находит картинка).
const OFFSETS: [(i32, i32); 6] = [(0, 0), (4, 2), (8, 4), (10, 6), (12, 8), (14, 8)];
/// Окно сборки картинки.
const VIEWPORT: PixelExtent = PixelExtent {
    width: 384,
    height: 288,
};

/// Набор с одной включённой стадией и выбранным совмещением.
fn temporal_set(stage: StageId, alignment: &str) -> SettingsSet {
    let mut set = defaults();
    set.set_activity(stage, StageActivity::Enabled).unwrap();
    set.set_choice(stage, ALIGNMENT.id, alignment).unwrap();
    set
}

fn open_motion(dir: &TestDir, set_a: SettingsSet) -> OpenSeries {
    // Своя серия на каждый вызов: тест открывает несколько серий в одном каталоге.
    static OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let number = OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let series_dir = write_motion_series(
        dir.path(),
        &format!("20261201-12{number:04}_cam2"),
        &MotionSeriesSpec::with_offsets(&OFFSETS),
    );
    OpenSeries::open_with_motion(
        &series_dir,
        [set_a, defaults()],
        StreamGeneration(1),
        &test_profile(dir.path()),
        &super::stage_facts::noise::load_noise_table(&crate::config::default_noise_table_path()),
    )
    .unwrap()
    .0
}

/// Исход стадии `stage` набора A на пути `path`.
fn outcome_of(series: &OpenSeries, path: IspPath, stage: StageId) -> StageFrameOutcome {
    series
        .sides
        .stage_outcomes(path)
        .into_iter()
        .find(|(source, id, _)| *source == SideSource::SetA && *id == stage)
        .map(|(_, _, outcome)| outcome)
        .expect("включённая стадия набора A рассказывает об исходе")
}

fn memory_of(series: &OpenSeries, path: IspPath, stage: StageId) -> StageMemoryState {
    series
        .sides
        .memory_report(path)
        .into_iter()
        .find(|(source, id, _)| *source == SideSource::SetA && *id == stage)
        .map(|(_, _, state)| state)
        .unwrap()
}

/// Кадры `0..frames` подряд стороной набора A на пути `path`; после каждого — исход стадии.
fn run_frames(
    kit: &mut GpuKit,
    series: &mut OpenSeries,
    path: IspPath,
    sides: &[SideSource],
    stage: StageId,
    frames: u64,
) -> Vec<StageFrameOutcome> {
    (0..frames)
        .map(|index| {
            run_frame(kit, series, index, index == 0, None, sides, path).unwrap();
            outcome_of(series, path, stage)
        })
        .collect()
}

fn assert_first_restarts_then_folds(outcomes: &[StageFrameOutcome]) {
    assert_eq!(
        outcomes[0],
        StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::FirstFrame))
    );
    for (index, outcome) in outcomes.iter().enumerate().skip(1) {
        assert_eq!(
            *outcome,
            StageFrameOutcome::Folded { skipped_frames: 0 },
            "кадр {index}"
        );
    }
}

#[test]
fn both_candidates_fold_a_moving_series_with_image_alignment_through_the_engine() {
    let dir = TestDir::new("temporal-fold");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    for stage in [noise_check::STAGE.id, clamp::STAGE.id] {
        let mut series = open_motion(&dir, temporal_set(stage, "gyro_and_image"));
        let outcomes = run_frames(
            &mut kit,
            &mut series,
            IspPath::Quality,
            &[SideSource::SetA],
            stage,
            OFFSETS.len() as u64,
        );
        assert_first_restarts_then_folds(&outcomes);
        assert_eq!(
            memory_of(&series, IspPath::Quality, stage),
            StageMemoryState::Holding {
                frames: OFFSETS.len() as u64
            }
        );
        // Модель шума у серии есть: таблица репозитория, устройство серии то же.
        assert_eq!(series.stage_facts.noise_problem(), None);
    }
    assert_no_validation_errors(&kit);
}

/// Набор с одной включённой стадией, выбранным совмещением и формой памяти.
fn temporal_set_with_form(stage: StageId, alignment: &str, memory_form: &str) -> SettingsSet {
    let mut set = temporal_set(stage, alignment);
    set.set_choice(stage, MEMORY_FORM.id, memory_form).unwrap();
    set
}

#[test]
fn motion_is_asked_only_for_stages_that_declare_it_and_want_it() {
    let dir = TestDir::new("temporal-demand");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    // (набор, pairwise gyro, pairwise gyro+image, anchor gyro, anchor gyro+image)
    let cases: [(SettingsSet, bool, bool, bool, bool); 6] = [
        // По умолчанию стадия noise_check использует опорную память (05c) и просит прямое движение к опоре.
        (
            temporal_set(noise_check::STAGE.id, "gyro_and_image"),
            false,
            false,
            false,
            true,
        ),
        (temporal_set(noise_check::STAGE.id, "gyro"), false, false, true, false),
        // При переключении формы памяти на «За кадром» (сессия 05) стадия просит попарное движение.
        (
            temporal_set_with_form(noise_check::STAGE.id, "gyro_and_image", "frame_following"),
            false,
            true,
            false,
            false,
        ),
        (
            temporal_set_with_form(noise_check::STAGE.id, "gyro", "frame_following"),
            true,
            false,
            false,
            false,
        ),
        // «Штатив» движения не просит.
        (
            temporal_set(noise_check::STAGE.id, "tripod"),
            false,
            false,
            false,
            false,
        ),
        // Учебная стадия входа «движение камеры» не объявляет.
        (
            super::core_tests::enabled(teaching_echo::STAGE.id),
            false,
            false,
            false,
            false,
        ),
    ];
    for (set, gyro, gyro_and_image, anchor_gyro, anchor_gyro_and_image) in cases {
        let mut series = open_motion(&dir, set);
        run_frame(
            &mut kit,
            &mut series,
            0,
            true,
            None,
            &[SideSource::SetA],
            IspPath::Quality,
        )
        .unwrap();
        let demands = series.sides.motion_demands(IspPath::Quality, &[SideSource::SetA]);
        assert_eq!(
            (
                demands.gyro,
                demands.gyro_and_image,
                demands.anchor_gyro,
                demands.anchor_gyro_and_image,
            ),
            (gyro, gyro_and_image, anchor_gyro, anchor_gyro_and_image)
        );
        // Подача движения помнит кадр всегда (время кадра), даже когда ответ не просили.
        assert_eq!(series.stage_facts.motion_feed().remembered_frame(), Some(0));
    }
    // «Штатив» складывает и без движения: явное допущение.
    let mut series = open_motion(&dir, temporal_set(noise_check::STAGE.id, "tripod"));
    let outcomes = run_frames(
        &mut kit,
        &mut series,
        IspPath::Quality,
        &[SideSource::SetA],
        noise_check::STAGE.id,
        3,
    );
    assert_first_restarts_then_folds(&outcomes);
    assert_no_validation_errors(&kit);
}

#[test]
fn gyro_alone_without_profile_names_the_gap_and_never_folds() {
    let dir = TestDir::new("temporal-no-profile");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    // Тестовая серия ядра открыта без профиля движения: модуль спросить нельзя.
    let mut series = super::core_tests::open(&dir, [temporal_set(noise_check::STAGE.id, "gyro"), defaults()]);
    let outcomes = run_frames(
        &mut kit,
        &mut series,
        IspPath::Quality,
        &[SideSource::SetA],
        noise_check::STAGE.id,
        2,
    );
    match &outcomes[1] {
        StageFrameOutcome::Restarted(StageRestart::FactsGap(reason)) => {
            assert!(reason.contains("профиль"), "{reason}");
        }
        other => panic!("ждали пробел «нет профиля движения», получили {other:?}"),
    }
    assert_no_validation_errors(&kit);
}

#[test]
fn the_count_map_view_shows_the_layer_count_map_by_its_colour_rule() {
    let dir = TestDir::new("temporal-count-map");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let stage = noise_check::STAGE.id;
    let mut series = open_motion(&dir, temporal_set(stage, "gyro_and_image"));
    let comparison = Comparison {
        left: SideSource::Product,
        right: SideSource::CountMap(SettingsSlot::A),
        layout: ComparisonLayout::Single(Side::Right),
    };
    let frames = 4;
    for index in 0..frames {
        let mut frame_plan = plan(comparison, index + 1);
        frame_plan.viewport = VIEWPORT;
        frame_plan.view = ViewTransform::fit(PixelExtent {
            width: WIDTH,
            height: HEIGHT,
        });
        let needed = super::sides::Sides::needed(IspPath::Quality, &comparison);
        assert_eq!(needed, vec![SideSource::SetA], "карту считает сторона набора A");
        let outcome = run_frame(
            &mut kit,
            &mut series,
            index,
            index == 0,
            Some(frame_plan),
            &needed,
            IspPath::Quality,
        )
        .unwrap();
        assert!(outcome.composed.is_some(), "картинка окна собрана");
    }
    // Картинка вида против правила цвета по карте того же кадра (чтение карты после fence).
    let (_, map) = series
        .sides
        .existing_quality(SideSource::SetA)
        .unwrap()
        .count_map()
        .expect("у временной стадии есть карта");
    let counts: Vec<denoise_vulkan::CountSample> = match map.storage {
        lab_stages::StageCountStorage::HalfFloatBuffer(buf) => {
            denoise_vulkan::layout::decode_counts(&buf.read_back_blocking().unwrap())
        }
        lab_stages::StageCountStorage::ByteImage { image, cell_extent } => {
            let bytes = image
                .read_bytes_blocking(gpu_vulkan::storage_image::StorageImagePreviousUse::SampledRead(
                    gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage::Compute,
                ))
                .unwrap();
            let w = map.extent.width as usize;
            let h = map.extent.height as usize;
            let cw = cell_extent.width as usize;
            let mut out = Vec::with_capacity(w * h);
            for y in 0..h {
                for x in 0..w {
                    let dec = denoise_model::anchored::ByteCount::decode(bytes[(y / 2) * cw + (x / 2)]);
                    out.push(denoise_vulkan::CountSample {
                        frames: dec.frames,
                        saturation: dec.saturation,
                    });
                }
            }
            out
        }
    };
    let limit = map.limit_frames;
    let (image, last_use) = series
        .sides
        .existing_count_view(SettingsSlot::A)
        .unwrap()
        .picture()
        .unwrap();
    let pixels = read_storage_image_rgba(image, last_use).unwrap();
    assert_eq!(pixels.len(), counts.len());
    let mut accumulated = 0;
    for (pixel, count) in pixels.iter().zip(&counts) {
        let level = ((count.frames - 1.0) / (limit - 1.0)).clamp(0.0, 1.0);
        let expected = match (count.frames, count.saturation) {
            (0.0, _) => [0.05, 0.10, 0.35],
            (_, denoise_model::SensorSaturation::Saturated) => [0.35 + 0.65 * level, 0.10 * level, 0.10 * level],
            (_, denoise_model::SensorSaturation::Unsaturated) => [level, level, level],
        };
        for channel in 0..3 {
            assert!(
                (pixel[channel] - expected[channel]).abs() < 2.0e-3,
                "{pixel:?} против {expected:?} при {count:?}"
            );
        }
        if count.frames > 1.5 {
            accumulated += 1;
        }
    }
    // После 4 кадров с верным совмещением память копилась на большей части кадра.
    assert!(
        accumulated * 2 > counts.len(),
        "сложилось больше 1 кадра у {accumulated} из {}",
        counts.len()
    );
    assert_no_validation_errors(&kit);
}

#[test]
fn the_viewfinder_form_of_a_set_matches_the_fused_pass_without_stages_and_runs_the_stage_on_the_plane() {
    let dir = TestDir::new("temporal-viewfinder");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let both = [SideSource::Product, SideSource::SetA];

    // Набор без стадий: видоискатель из плоскости ≈ слитый проход (разрез уровней: ≤ 0,12 % — решение 174).
    let mut series = open_motion(&dir, defaults());
    run_frame(&mut kit, &mut series, 0, true, None, &both, IspPath::Viewfinder).unwrap();
    let fused = series.sides.existing_viewfinder().unwrap().image().unwrap();
    let fused_pixels = read_storage_image_rgba(fused.storage_image(), fused.current_use()).unwrap();
    let plane = series
        .sides
        .existing_plane_viewfinder(SideSource::SetA)
        .unwrap()
        .image()
        .unwrap();
    let plane_pixels = read_storage_image_rgba(plane.storage_image(), plane.current_use()).unwrap();
    assert_eq!(fused_pixels.len(), plane_pixels.len());
    let worst = fused_pixels
        .iter()
        .zip(&plane_pixels)
        .flat_map(|(left, right)| (0..3).map(move |channel| (left[channel] - right[channel]).abs()))
        .fold(0.0_f32, f32::max);
    assert!(
        worst <= 0.01,
        "видоискатель из плоскости ушёл от слитого прохода на {worst}"
    );

    // Набор со стадией: кадры складываются в видоискателе набора, у слитого прохода стадий нет.
    let stage = noise_check::STAGE.id;
    let mut series = open_motion(&dir, temporal_set(stage, "gyro_and_image"));
    let outcomes = run_frames(&mut kit, &mut series, IspPath::Viewfinder, &both, stage, 4);
    assert_first_restarts_then_folds(&outcomes);
    // Память видоискателя своя: у качественного пути набор A кадров не видел.
    assert!(
        series.sides.stage_outcomes(IspPath::Quality).is_empty(),
        "сторона качественного пути не создавалась"
    );
    let stage_plane = series
        .sides
        .existing_plane_viewfinder(SideSource::SetA)
        .unwrap()
        .image()
        .unwrap();
    let stage_pixels = read_storage_image_rgba(stage_plane.storage_image(), stage_plane.current_use()).unwrap();
    assert!(
        stage_pixels
            .iter()
            .all(|pixel| pixel.iter().take(3).all(|value| value.is_finite())),
        "картинка видоискателя набора — числа"
    );
    assert_no_validation_errors(&kit);
}

/// Снимки без окна: вид «Сложилось кадров» и видоискатель набора со стадией (то, что владелец увидит в окне).
#[test]
fn windowless_snapshots_of_the_count_map_and_the_viewfinder_form_name_the_outcomes() {
    use crate::config::StartView;
    use crate::png_writer::tests::decode_rgba8;
    use crate::snapshot::{SnapshotJob, capture, write_files};
    use crate::ui::{SnapshotRun, snapshot_comparison};

    let dir = TestDir::new("temporal-snapshot");
    if kit_or_skip(dir.path()).is_none() {
        return;
    }
    let series_dir = write_motion_series(
        dir.path(),
        "20261201-150000_cam2",
        &MotionSeriesSpec::with_offsets(&OFFSETS),
    );
    test_profile(dir.path()).expect("тестовый профиль читается");
    let mut engine_config = config(dir.path());
    engine_config.motion_profile = dir.path().join("camera-motion-test.json");
    let size = PixelExtent {
        width: 320,
        height: 240,
    };
    let cases = [
        (StartView::CountMapSetA, IspPath::Quality, "count.png"),
        (StartView::BeforeAfter, IspPath::Viewfinder, "viewfinder.png"),
    ];
    for (view, path, file) in cases {
        let engine = super::EngineHandle::spawn(engine_config.clone(), Box::new(|| {})).unwrap();
        let job = SnapshotJob {
            series: series_dir.clone(),
            comparison: snapshot_comparison(view),
            size,
            zoom: None,
            center: None,
            frame: Some(3),
            path,
            set_a: Some(temporal_set(noise_check::STAGE.id, "gyro_and_image")),
            set_b: None,
            demosaic_a: crate::engine::api::LabDemosaic::Menon,
            demosaic_b: crate::engine::api::LabDemosaic::Menon,
            warmup_frames: engine_config.pause_warmup_frames,
            run_measures: false,
        };
        let started = Instant::now();
        let (snapshot, speed) = capture(&engine, &job).unwrap();
        assert!(speed.seconds <= started.elapsed().as_secs_f64());
        // Перемотка на кадр 3 с разбегом 2: кадры 1, 2 и показанный 3.
        assert_eq!(speed.frames, 3);
        let output = dir.path().join(file);
        let run = SnapshotRun {
            comparison: job.comparison,
            speed: Some(speed),
        };
        write_files(&output, &snapshot, &run).unwrap();
        let (width, height, _) = decode_rgba8(&std::fs::read(&output).unwrap());
        assert_eq!((width, height), (size.width, size.height), "{file}");
        let text = std::fs::read_to_string(dir.path().join(format!("{file}.txt"))).unwrap();
        assert!(
            text.contains("Набор A · Временной: проверка по модели шума: кадр сложен с памятью; в памяти"),
            "{file}: {text}"
        );
        assert!(text.contains("Обработка:"), "{file}: {text}");
        if view == StartView::CountMapSetA {
            assert!(text.contains("Сложилось кадров: чёрный"), "легенда вида: {text}");
        }
    }
}

/// Настоящая серия (`ISP_LAB_REAL_SERIES=<каталог>`): N кадров подряд через стадию набора A на качественном пути с
/// профилем движения и таблицей шума репозитория; печатает исходы по видам и скорость. Настройки — переменными:
/// `ISP_LAB_REAL_FRAMES` (умолчание 30), `ISP_LAB_REAL_STAGE` (`temporal_noise_check` | `temporal_clamp`),
/// `ISP_LAB_REAL_ALIGNMENT` (`tripod` | `gyro` | `gyro_and_image`, умолчание — ручки стадии), `ISP_LAB_REAL_TOLERANCE`
/// (допуск совмещения, px; умолчание — ручки стадии). Печатает и распределение ответов модуля движения (источник,
/// ожидаемая ошибка). Проверки: кадр с ответом движения сложен, если ошибка ответа не выше допуска, и начат заново с
/// причиной «совмещение ненадёжно» (с той же ошибкой и допуском), если выше; без ответов (штатив) — хоть один кадр
/// сложен. На ночной серии с `gyro` (ответы одного гироскопа, 0.7…9 px) это значит: все кадры, кроме первого, начаты
/// заново с этой причиной.
#[test]
#[ignore = "нужна настоящая серия: каталог в ISP_LAB_REAL_SERIES"]
fn real_series_temporal_stage_reports_outcomes() {
    let Ok(directory) = std::env::var("ISP_LAB_REAL_SERIES") else {
        panic!("ISP_LAB_REAL_SERIES не задана");
    };
    let frames: u64 = std::env::var("ISP_LAB_REAL_FRAMES").map_or(30, |text| text.parse().unwrap());
    let stage = match std::env::var("ISP_LAB_REAL_STAGE").as_deref() {
        Ok("temporal_clamp") => clamp::STAGE.id,
        Ok("temporal_noise_check") | Err(_) => noise_check::STAGE.id,
        Ok(other) => panic!("неизвестная стадия {other}"),
    };
    let mut set = defaults();
    set.set_activity(stage, StageActivity::Enabled).unwrap();
    if let Ok(alignment) = std::env::var("ISP_LAB_REAL_ALIGNMENT") {
        set.set_choice(stage, ALIGNMENT.id, &alignment).unwrap();
    }
    if let Ok(tolerance) = std::env::var("ISP_LAB_REAL_TOLERANCE") {
        set.set_knob(stage, ALIGNMENT_TOLERANCE.id, tolerance.parse().unwrap())
            .unwrap();
    }
    let tolerance = denoise_model::AlignmentTolerance::new(
        set.stage(stage)
            .and_then(|settings| settings.knobs().value(ALIGNMENT_TOLERANCE.id))
            .unwrap()
            .get(),
    )
    .unwrap();
    let dir = TestDir::new("temporal-real");
    let Some(mut kit) = kit_or_skip(dir.path()) else { return };
    let (mut series, summary) = OpenSeries::open_with_motion(
        std::path::Path::new(&directory),
        [set, defaults()],
        StreamGeneration(1),
        &super::alignment::motion_series::repository_profile(),
        &super::stage_facts::noise::load_noise_table(&crate::config::default_noise_table_path()),
    )
    .unwrap();
    let frames = frames.min(summary.frames_written);
    eprintln!(
        "серия {} ({} кадров, камера {}), стадия {stage}, кадров {frames}; модель шума: {}",
        summary.id,
        summary.frames_written,
        summary.camera,
        series.stage_facts.noise_problem().unwrap_or("есть")
    );
    let started = Instant::now();
    let mut answers = Vec::new();
    let outcomes: Vec<StageFrameOutcome> = (0..frames)
        .map(|index| {
            run_frame(
                &mut kit,
                &mut series,
                index,
                index == 0,
                None,
                &[SideSource::SetA],
                IspPath::Quality,
            )
            .unwrap();
            answers.push(series.stage_facts.motion_feed().last_answers().cloned());
            outcome_of(&series, IspPath::Quality, stage)
        })
        .collect();
    let seconds = started.elapsed().as_secs_f64();
    print_motion_answers(&answers);
    let mut kinds: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for (index, outcome) in outcomes.iter().enumerate() {
        let kind = match outcome {
            StageFrameOutcome::Folded { skipped_frames: 0 } => "сложен".to_owned(),
            StageFrameOutcome::Folded { .. } => "сложен через пропуск".to_owned(),
            StageFrameOutcome::Restarted(StageRestart::Memory(reason)) => format!("начат заново: {:?}", reason.kind()),
            StageFrameOutcome::Restarted(StageRestart::FactsGap(reason)) => format!("пробел: {reason}"),
            other => format!("{other:?}"),
        };
        if !matches!(outcome, StageFrameOutcome::Folded { skipped_frames: 0 }) {
            eprintln!("кадр {index}: {outcome:?}");
        }
        *kinds.entry(kind).or_default() += 1;
    }
    for (kind, count) in &kinds {
        eprintln!("{kind}: {count}");
    }
    eprintln!(
        "в памяти в конце: {:?}; {frames} кадров за {seconds:.1} с — {:.2} к/с (с validation)",
        memory_of(&series, IspPath::Quality, stage),
        frames as f64 / seconds
    );
    let mut checked_answers = 0;
    for (index, (outcome, frame)) in outcomes.iter().zip(&answers).enumerate() {
        let Some(MotionAnswer::Ready(motion)) = frame.as_ref().and_then(stage_answer) else {
            continue;
        };
        checked_answers += 1;
        if tolerance.admits(motion.expected_error) {
            assert!(
                matches!(outcome, StageFrameOutcome::Folded { .. }),
                "кадр {index}: ошибка {:?} в допуске, а исход {outcome:?}",
                motion.expected_error
            );
        } else {
            assert_eq!(
                *outcome,
                StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::MotionUnreliable {
                    expected_error: motion.expected_error,
                    tolerance,
                })),
                "кадр {index}"
            );
        }
    }
    let folded = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, StageFrameOutcome::Folded { .. }))
        .count();
    assert!(
        checked_answers > 0 || folded > 0,
        "ни ответа движения, ни сложенного кадра: {kinds:?}"
    );
}

/// Ответ, который просила стадия: с картинкой, если его считали, иначе по одному гироскопу.
fn stage_answer(frame: &super::stage_facts::motion::FrameMotionAnswers) -> Option<&MotionAnswer> {
    use super::stage_facts::motion::OwnedMotionReply;

    match (&frame.gyro_and_image, &frame.gyro) {
        (OwnedMotionReply::Answered(answer), _)
        | (OwnedMotionReply::NotRequested, OwnedMotionReply::Answered(answer)) => Some(answer),
        _ => None,
    }
}

/// Распределение ответов модуля движения по кадрам настоящей серии: источник ответа и ожидаемая ошибка у оси (данные
/// для умолчания допуска совмещения). Берётся тот ответ, который просила стадия (с картинкой, если просили его).
fn print_motion_answers(answers: &[Option<super::stage_facts::motion::FrameMotionAnswers>]) {
    use camera_motion::ImageCheck;

    let mut by_source: std::collections::BTreeMap<String, Vec<f64>> = std::collections::BTreeMap::new();
    for (index, frame) in answers.iter().enumerate() {
        let Some(frame) = frame else { continue };
        let line = match stage_answer(frame) {
            Some(MotionAnswer::Ready(motion)) => {
                let source = match motion.image {
                    ImageCheck::Confirmed(_) => "картинка подтвердила".to_owned(),
                    ImageCheck::Rejected(failure) => format!("только гироскоп (картинка отвергнута: {failure:?})"),
                    ImageCheck::NotProvided => "только гироскоп (картинку не давали)".to_owned(),
                };
                let error = motion.expected_error.pixels();
                let key = if matches!(motion.image, ImageCheck::Confirmed(_)) {
                    "картинка подтвердила"
                } else {
                    "только гироскоп"
                };
                by_source.entry(key.to_owned()).or_default().push(error);
                format!(
                    "{source}; ошибка {error:.3} px; расхождение с гироскопом {:?}",
                    motion.gyro_disagreement.map(|value| value.pixels())
                )
            }
            Some(unavailable) => format!("{unavailable:?}"),
            None => format!("ответа нет: {frame:?}"),
        };
        eprintln!("движение кадра {index}: {line}");
    }
    for (source, errors) in &mut by_source {
        errors.sort_by(f64::total_cmp);
        let quantile = |share: f64| errors[((errors.len() - 1) as f64 * share).round() as usize];
        eprintln!(
            "{source}: {} кадров; ошибка min {:.3} / медиана {:.3} / 90% {:.3} / max {:.3} px",
            errors.len(),
            quantile(0.0),
            quantile(0.5),
            quantile(0.9),
            quantile(1.0)
        );
    }
}

/// Ждёт состояние движка (не дольше минуты).
fn wait_for_engine(
    engine: &super::EngineHandle,
    what: &str,
    mut condition: impl FnMut(&super::api::EngineSnapshot) -> bool,
) -> super::api::EngineSnapshot {
    let deadline = Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let snapshot = engine.snapshot();
        if condition(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "не дождались: {what}; снимок: {:?}",
            snapshot.error
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Вид «Сложилось кадров» без временной стадии в наборе — названная ошибка, а не пустая картинка; включение стадии
/// возвращает движок к работе (кадр пересчитывается, ошибка уходит).
#[test]
fn the_count_map_without_a_temporal_stage_is_a_named_error_and_enabling_the_stage_recovers() {
    use super::api::EngineCommand;

    let dir = TestDir::new("temporal-count-map-missing");
    if kit_or_skip(dir.path()).is_none() {
        return;
    }
    let series_dir = write_motion_series(
        dir.path(),
        "20261201-160000_cam2",
        &MotionSeriesSpec::with_offsets(&OFFSETS),
    );
    test_profile(dir.path()).expect("тестовый профиль читается");
    let mut engine_config = config(dir.path());
    engine_config.motion_profile = dir.path().join("camera-motion-test.json");
    let engine = super::EngineHandle::spawn(engine_config, Box::new(|| {})).unwrap();
    engine.send(EngineCommand::SetViewport(VIEWPORT));
    engine.send(EngineCommand::SetScopes(super::api::ScopesTarget::Off));
    engine.send(EngineCommand::SetComparison(Comparison {
        left: SideSource::Product,
        right: SideSource::CountMap(SettingsSlot::A),
        layout: ComparisonLayout::Single(Side::Right),
    }));
    engine.send(EngineCommand::OpenSeries(series_dir));
    let failed = wait_for_engine(
        &engine,
        "ошибки «нет временной стадии»",
        |snapshot| snapshot.error.is_some(),
    );
    let error = failed.error.unwrap();
    assert!(error.contains("не включена временная стадия"), "{error}");

    engine.send(EngineCommand::SetSettings {
        slot: SettingsSlot::A,
        settings: temporal_set(noise_check::STAGE.id, "gyro_and_image"),
    });
    let recovered = wait_for_engine(
        &engine,
        "картинки после включения стадии",
        |snapshot| snapshot.error.is_none() && snapshot.picture.is_some() && !snapshot.stage_outcomes.is_empty(),
    );
    assert_eq!(
        recovered.stage_outcomes[0].2,
        StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::FirstFrame))
    );
}
