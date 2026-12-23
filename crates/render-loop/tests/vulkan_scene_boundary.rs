//! Граница RAW-сцены в видеопути на настоящем `VulkanDisplayBackend` (RADV, headless), sim-04, решения E98, E99, FR87:
//!
//! * граница без взведённого видеопути — отказ (сцена снимается только в видео); завершать сцену, которой не было, нечего;
//! * граница впереди потока взводится (`Armed`), сброс срабатывает ровно перед первым кадром с номером не меньше `S`,
//!   событие `SceneMemoryReset` называет кадр и всех владельцев; в журнале — `memory_reset` по каждому владельцу и
//!   `denoise_reset(scene_start)` один раз; память шумодава на кадре сцены начата заново (`frames_held` как у первого
//!   кадра потока), а кадр `S - 1` обработан ещё с историей — и на пути со стабилизатором (очередь `look-ahead`),
//!   где кадры до сцены стоят в очереди в момент приёма кадра `S`;
//! * граница позади потока — `AlreadyPast`: ничего не взведено, сброса нет;
//! * на время сцены стабилизатор не пишет в журнал сырые отсчёты гироскопа, но курсор идёт: после `SceneFinished` запись
//!   продолжается без повторов, а дыра в журнале ровно на сцену;
//! * шумная картинка после границы побитно равна картинке свежего потока на тех же кадрах, а без границы — нет
//!   (контроль: история шумодава меняет пиксели);
//! * плавный переход белой идёт через границу без скачка: белая границей не затрагивается (FR86);
//! * наш AE назван среди сброшенных владельцев (его равенство свежему потоку на тех же кадрах — в модульном тесте
//!   `exposure/scene_start_tests`);
//! * без кодера (как во время сцены) хвост цепочки считает кадр файла целиком при любой политике превью (E86).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;

use camera_contract::geometry::SensorOrientation;
use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalDesired, JournalLayer, LayerSet};
use lens_flip_rig::{BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, passport_for, render_config};
use live_orientation_rig::{Bench, BenchSetup, stabilized_spec};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::config::PreviewScalePolicy;
use render_loop::path_timing::VideoPathTiming;
use render_loop::viewfinder::{
    SceneMemoryOwner, SceneMemoryResetEvent, SceneRequestId, SceneStateMismatch, VideoArmSpec, VideoProbeChainMode,
    VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome,
};
use render_loop::vulkan_backend::ViewfinderReadback;
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::{arm, arm_spec};
use video_stabilization::VideoOrientationHint;
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{headless_camera_backend_with_white_or_skip, held_white};

/// Номер запроса границы в тестах.
const REQUEST: SceneRequestId = SceneRequestId(7);
/// Шаг кадров стенда (нс).
const FRAME_STEP_NS: i64 = live_orientation_rig::FRAME_STEP_NS;

/// Слои журнала, нужные тестам: шумодав, стабилизатор и белое.
fn scene_layers() -> JournalDesired {
    JournalDesired::enabled(
        LayerSet::empty()
            .with(JournalLayer::Denoise)
            .with(JournalLayer::Stabilization)
            .with(JournalLayer::White),
    )
}

/// Стенд с журналом: приёмник подключён ДО присоединения surface.
fn journaled_bench(probe: &JournalProbe) -> Option<Bench> {
    Bench::start_with(BenchSetup {
        journal: Some(probe.sink()),
        ..BenchSetup::with_sensor(BACK_SIZE)
    })
}

/// Спецификация без стабилизации: шумодав и расписания живут, а стабилизатора нет.
fn plain_spec() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

/// Подаёт кадры по одному, пока не придёт событие сброса сцены (не больше `limit` кадров); возвращает событие.
fn drive_until_scene_event(bench: &mut Bench, limit: usize) -> Option<SceneMemoryResetEvent> {
    for _ in 0..limit {
        bench.drive(1);
        for record in bench.backend.drain_finished_video_probe_commands() {
            if let VideoProbeCommandOutcome::SceneMemoryReset(event) = record.outcome {
                return Some(event);
            }
        }
    }
    None
}

/// Номер кадра потока, который придёт следующим (кадры стенда нумеруются с нуля подряд, потерь нет).
fn next_sequence(bench: &Bench) -> u64 {
    bench.sequence as u64 - 1
}

fn frames_held_by_sequence(file: &JournalFile) -> Vec<(u64, u64)> {
    file.of_kind("denoise_frame")
        .iter()
        .map(|record| {
            (
                record["seq"].as_u64().expect("seq"),
                record["history"]["frames_held"].as_u64().expect("frames_held"),
            )
        })
        .collect()
}

fn gyro_times(file: &JournalFile) -> Vec<i64> {
    file.of_kind("gyro_samples")
        .iter()
        .flat_map(|record| record["ts"].as_array().expect("ts").iter())
        .map(|time| time.as_i64().expect("время отсчёта"))
        .collect()
}

#[test]
fn a_boundary_without_an_armed_video_path_is_refused_and_arms_nothing() {
    let Some(mut bench) = Bench::start() else {
        return;
    };
    bench.drive(3);
    let outcome = bench.command(VideoProbeCommand::SceneBoundary {
        request: REQUEST,
        from_sequence: 100,
    });
    assert!(
        matches!(outcome, VideoProbeCommandOutcome::Rejected { .. }),
        "без видеопути граница отказ, а не молчаливое «взведено»: {outcome:?}"
    );
    // Границы не было: завершать нечего.
    assert_eq!(
        bench.command(VideoProbeCommand::SceneFinished { request: REQUEST }),
        VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::NoSceneToFinish)
    );
}

/// Общая проверка границы: сброс шумодава ровно перед кадром `S`, событие и журнал называют всех владельцев.
/// `stabilized` — путь со стабилизатором (очередь `look-ahead`): кадры до сцены в ней ещё стоят в момент приёма кадра `S`.
fn check_boundary_resets(label: &str, spec: VideoArmSpec, stabilized: bool) {
    let probe = JournalProbe::recording_with(label, scene_layers(), JournalProbe::quick_config());
    let Some(mut bench) = journaled_bench(&probe) else {
        return;
    };
    arm(&mut bench.backend, spec);
    bench.drive(24);
    let boundary = next_sequence(&bench) + 4;
    assert_eq!(
        bench.command(VideoProbeCommand::SceneBoundary {
            request: REQUEST,
            from_sequence: boundary
        }),
        VideoProbeCommandOutcome::SceneBoundaryArmed {
            request: REQUEST,
            from_sequence: boundary
        }
    );
    let event = drive_until_scene_event(&mut bench, 30).expect("событие сброса пришло");
    bench.drive(6);
    assert_eq!(
        bench.command(VideoProbeCommand::SceneFinished { request: REQUEST }),
        VideoProbeCommandOutcome::Applied
    );
    bench.finish();
    let file = probe.finish();

    // Событие: запрос, граница и первый кадр сцены — ровно кадр `S`.
    assert_eq!(event.request, REQUEST);
    assert_eq!(event.from_sequence, boundary);
    assert_eq!(event.frame.sequence, boundary);
    let owners: Vec<SceneMemoryOwner> = event.owners.iter().map(|reset| reset.owner).collect();
    for expected in [
        SceneMemoryOwner::ZoomPlanSelector,
        SceneMemoryOwner::DenoiseHistory,
        SceneMemoryOwner::AlignmentReference,
        SceneMemoryOwner::MeteringSchedule,
    ] {
        assert!(owners.contains(&expected), "{expected:?} в {owners:?}");
    }
    assert_eq!(
        owners.contains(&SceneMemoryOwner::StabilizerLongMemory),
        stabilized,
        "владелец «долгая память стабилизатора» назван, только если стабилизатор есть: {owners:?}"
    );
    assert!(
        event.owners.iter().all(|reset| reset.frame == event.frame),
        "кадр без потерь: все сбросы перед кадром `S`: {:?}",
        event.owners
    );

    // Журнал: по записи на владельца, все перед кадром `S`, причина — начало сцены.
    let resets = file.events("memory_reset");
    assert_eq!(resets.len(), event.owners.len());
    for record in &resets {
        assert_eq!(record["seq"].as_u64(), Some(boundary));
        assert_eq!(record["sensor_ns"].as_i64(), Some(event.frame.sensor_timestamp_ns));
        assert_eq!(record["cause"], "scene_start");
    }
    let journal_owners: Vec<&str> = resets
        .iter()
        .map(|record| record["owner"].as_str().expect("owner"))
        .collect();
    for owner in &event.owners {
        assert!(
            journal_owners.contains(&owner.owner.manifest_word()),
            "{journal_owners:?}"
        );
    }
    let scene_start_resets = file
        .events("denoise_reset")
        .into_iter()
        .filter(|record| record["cause"] == "scene_start")
        .count();
    assert_eq!(scene_start_resets, 1, "один сброс шумодава на границу");

    // Шумодав: до границы память копилась, на кадре `S` начата заново, после — копится снова.
    let held = frames_held_by_sequence(&file);
    let before_boundary = held
        .iter()
        .filter(|(sequence, _)| *sequence < boundary)
        .map(|(_, frames)| *frames)
        .max()
        .expect("кадры до границы");
    assert!(before_boundary >= 3, "до границы история копилась: {held:?}");
    // Двухфазность: кадр `S - 1` вышел из очереди ПОСЛЕ приёма кадра `S`, но сброс выдачи его не тронул — он с историей.
    let before_boundary_frame = held
        .iter()
        .find(|(sequence, _)| *sequence == boundary - 1)
        .map(|(_, frames)| *frames)
        .expect("кадр `S - 1` обработан шумодавом");
    assert!(
        before_boundary_frame >= 3,
        "кадр до сцены обработан с историей (сброс не раньше своего кадра): {held:?}"
    );
    let first_stream_frame_held = held.iter().map(|(_, frames)| *frames).next().expect("кадры");
    let at_boundary = held
        .iter()
        .find(|(sequence, _)| *sequence == boundary)
        .map(|(_, frames)| *frames)
        .expect("кадр `S` обработан шумодавом");
    assert_eq!(
        at_boundary, first_stream_frame_held,
        "на кадре сцены история как у первого кадра потока: {held:?}"
    );
    let after = held
        .iter()
        .find(|(sequence, _)| *sequence == boundary + 3)
        .map(|(_, frames)| *frames)
        .expect("кадр после границы");
    assert!(after > at_boundary, "после сброса история копится снова: {held:?}");
}

#[test]
fn the_boundary_resets_denoise_exactly_before_the_first_frame_not_below_it_and_reports_every_owner() {
    check_boundary_resets("scene-reset", plain_spec(), false);
}

#[test]
fn with_a_look_ahead_queue_frames_before_the_scene_keep_their_history_and_the_stabilizer_is_an_owner() {
    check_boundary_resets(
        "scene-reset-stab",
        stabilized_spec(VideoOrientationHint::Landscape0),
        true,
    );
}

#[test]
fn a_boundary_behind_the_stream_answers_already_past_and_changes_no_memory() {
    let probe = JournalProbe::recording_with("scene-past", scene_layers(), JournalProbe::quick_config());
    let Some(mut bench) = journaled_bench(&probe) else {
        return;
    };
    arm(&mut bench.backend, plain_spec());
    bench.drive(16);
    let last_received = next_sequence(&bench) - 1;
    let outcome = bench.command(VideoProbeCommand::SceneBoundary {
        request: REQUEST,
        from_sequence: 3,
    });
    let VideoProbeCommandOutcome::SceneBoundaryAlreadyPast {
        request,
        last_processed,
    } = outcome
    else {
        panic!("ждали `AlreadyPast`: {outcome:?}");
    };
    assert_eq!(request, REQUEST);
    assert!(
        last_processed >= 3 && last_processed <= last_received,
        "{last_processed}"
    );
    bench.drive(10);
    assert!(
        bench
            .backend
            .drain_finished_video_probe_commands()
            .iter()
            .all(|record| !matches!(record.outcome, VideoProbeCommandOutcome::SceneMemoryReset(_))),
        "граница не взведена: события сброса нет"
    );
    bench.finish();
    let file = probe.finish();
    assert!(file.events("memory_reset").is_empty(), "памяти никто не трогал");
    assert!(
        file.events("denoise_reset")
            .iter()
            .all(|record| record["cause"] != "scene_start")
    );
}

#[test]
fn finishing_a_scene_that_never_started_is_a_state_mismatch_not_a_silent_success() {
    let Some(mut bench) = Bench::start() else {
        return;
    };
    arm(&mut bench.backend, plain_spec());
    bench.drive(4);
    assert_eq!(
        bench.command(VideoProbeCommand::SceneFinished { request: REQUEST }),
        VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::NoSceneToFinish)
    );
}

#[test]
fn raw_gyro_samples_leave_the_journal_for_the_scene_and_come_back_after_it_without_repeats() {
    let probe = JournalProbe::recording_with("scene-gyro", scene_layers(), JournalProbe::quick_config());
    let Some(mut bench) = journaled_bench(&probe) else {
        return;
    };
    arm(&mut bench.backend, stabilized_spec(VideoOrientationHint::Landscape0));
    bench.drive(20);
    let boundary = next_sequence(&bench) + 2;
    bench.command(VideoProbeCommand::SceneBoundary {
        request: REQUEST,
        from_sequence: boundary,
    });
    let event = drive_until_scene_event(&mut bench, 30).expect("событие сброса");
    let scene_start_ns = event.frame.sensor_timestamp_ns;
    // Сцена идёт: ещё кадры, отсчёты гироскопа продолжают поступать стабилизатору.
    bench.drive(24);
    let scene_last_frame_ns = bench.now_ns;
    assert_eq!(
        bench.command(VideoProbeCommand::SceneFinished { request: REQUEST }),
        VideoProbeCommandOutcome::Applied
    );
    bench.drive(20);
    bench.finish();
    let file = probe.finish();

    let times = gyro_times(&file);
    assert!(times.len() > 100, "до и после сцены отсчёты записаны: {}", times.len());
    // Каждый отсчёт ровно один раз и по возрастанию (дыра на сцену допустима, повтор и перестановка — нет).
    assert!(
        times.windows(2).all(|pair| pair[1] > pair[0]),
        "без повторов и перестановок"
    );
    // Внутри сцены (после её первого кадра и до её последнего) в журнале отсчётов нет.
    let inside = times
        .iter()
        .filter(|time| **time > scene_start_ns + 2 * FRAME_STEP_NS && **time <= scene_last_frame_ns)
        .count();
    assert_eq!(inside, 0, "сырые отсчёты сцены лежат в файлах сцены, а не в журнале");
    // После конца сцены запись вернулась, и продолжение идёт с места курсора (после последнего отсчёта сцены).
    let after = times.iter().filter(|time| **time > scene_last_frame_ns).count();
    assert!(after > 0, "после `SceneFinished` отсчёты снова пишутся");
    // Дыра ровно на сцену: самый длинный разрыв перекрывает всю сцену.
    let largest_gap = times.windows(2).map(|pair| pair[1] - pair[0]).max().expect("отсчёты");
    assert!(
        largest_gap >= scene_last_frame_ns - scene_start_ns - 2 * FRAME_STEP_NS,
        "разрыв {largest_gap} нс покрывает сцену"
    );
}

/// Шумный кадр-сцена: содержимое задаёт `seed` (каждый кадр — свой шум), поэтому картинка шумодава ЗАВИСИТ от истории.
fn noisy_frame(seed: u64) -> denoise_rig::OfferOptions {
    denoise_rig::OfferOptions {
        spec: denoise_rig::FrameSpec {
            seed,
            ..denoise_rig::FrameSpec::default()
        },
        ..denoise_rig::OfferOptions::default()
    }
}

/// Сколько кадров проходит до границы сцены в прогонах [`noisy_scene_picture`] с историей.
const NOISY_WARMUP_FRAMES: u64 = 12;

/// Прогон на шумных кадрах через ШАГИ ВИДЕО. До границы идут `warmup` кадров (семена `1..=warmup`), потом граница
/// (если `boundary`), потом `scene_frames` кадров сцены (семена `1000..`): одни и те же в любом прогоне. Возвращает картинку
/// выхода цепочки после последнего кадра и счётчик сложенных шумодавом кадров.
fn noisy_scene_picture(warmup: u64, boundary: bool, scene_frames: u64) -> Option<(ViewfinderReadback, u64)> {
    let config = denoise_rig::render_config(
        render_loop::config::ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
        render_loop::config::ViewfinderDenoiseAlignment::GyroAndImage,
        render_loop::viewfinder::ViewfinderPreviewScale::ScreenSize,
    );
    let motion = denoise_rig::FakeMotionSource::new(true);
    let mut bench = denoise_rig::DenoiseBench::start(&config, Some(Arc::clone(&motion)), true)?;
    arm(&mut bench.backend, plain_spec());
    let mut frame_index = 0_u64;
    let mut now_ns = denoise_rig::BASE_TS_NANOS;
    // Перед каждым кадром GPU простаивает: часть решений о кадре опирается на готовые итоги прошлых шагов, и без ожидания
    // картинка зависела от скорости GPU (на занятой видеокарте сравнение расходилось на ступень в 1–3 % прогонов).
    let mut push = |bench: &mut denoise_rig::DenoiseBench, seed: u64| {
        bench.backend.context().wait_idle().expect("GPU простаивает");
        bench.offer_next_frame(noisy_frame(seed));
        now_ns += denoise_rig::FRAME_STEP_NANOS;
        vulkan_support::assert_presented_or_skipped(video_path_rig::RenderWithVideoSteps::render_with_video_steps(
            &mut bench.backend,
            lens_flip_rig::timing_at(frame_index, now_ns),
        ));
        frame_index += 1;
    };
    for seed in 1..=warmup {
        push(&mut bench, seed);
    }
    if boundary {
        let from_sequence = bench.shown_frames;
        let armed = bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::SceneBoundary {
                request: REQUEST,
                from_sequence,
            });
        assert!(
            matches!(armed, VideoProbeCommandOutcome::SceneBoundaryArmed { .. }),
            "{armed:?}"
        );
    }
    for index in 0..scene_frames {
        push(&mut bench, 1000 + index);
    }
    // Хвост шагов: кадры, ещё стоящие в очереди кольца, доходят до картинки.
    for _ in 0..4 {
        push(&mut bench, 5000);
    }
    let _ = &mut push;
    bench.backend.context().wait_idle().expect("GPU простаивает");
    let folded = bench.diag().denoise.frames_folded;
    let picture = bench
        .backend
        .read_video_output_image()
        .expect("чтение картинки")
        .expect("картинка выхода цепочки");
    bench.finish();
    Some((picture, folded))
}

#[test]
fn after_the_boundary_the_noisy_picture_is_exactly_the_picture_of_a_fresh_stream_on_the_same_frames() {
    // Контроль первым: без границы история шумодава меняет пиксели — иначе сравнение ничего не доказывало бы.
    let Some((long_history, _)) = noisy_scene_picture(NOISY_WARMUP_FRAMES, false, 6) else {
        return;
    };
    let Some((fresh, folded_fresh)) = noisy_scene_picture(0, false, 6) else {
        return;
    };
    assert_ne!(
        long_history.pixels, fresh.pixels,
        "без границы история шумодава меняет картинку: иначе сравнение не различает"
    );
    // Граница: память начата заново — на кадрах сцены картинка равна картинке свежего потока.
    let Some((with_boundary, folded_with_boundary)) = noisy_scene_picture(NOISY_WARMUP_FRAMES, true, 6) else {
        return;
    };
    assert_eq!(
        folded_with_boundary - folded_fresh,
        NOISY_WARMUP_FRAMES - 1,
        "сравнение честное: сцена в обоих прогонах сложена из одного числа кадров (первый кадр памяти не складывается)"
    );
    assert_eq!(with_boundary.pixels.len(), fresh.pixels.len());
    assert_eq!(
        with_boundary.pixels, fresh.pixels,
        "картинка после границы побитно равна картинке свежего потока на тех же кадрах"
    );
}

fn white_directive(
    kelvin: f64,
    transition: camera_contract::white::WhiteTransition,
) -> camera_contract::white::WhiteDirective {
    camera_contract::white::WhiteDirective {
        white: camera_contract::control::WhiteBalanceSetting {
            temperature: camera_contract::control::ColorTemperature::from_kelvin(kelvin).expect("температура"),
            tint: camera_contract::control::Tint::NEUTRAL,
        },
        transition,
        request: None,
        from_answer: None,
    }
}

#[test]
fn the_applied_white_keeps_ramping_through_the_boundary_and_is_not_reset_with_the_other_memory() {
    // E99/FR86: белая — вход сцены, а не память алгоритма: плавный переход, начатый до границы, идёт через неё без
    // скачка и без возврата к началу.
    let links = held_white(2800.0);
    let probe = JournalProbe::recording_with("scene-white", scene_layers(), JournalProbe::quick_config());
    let Some(mut bench) = custom_bench(BenchParts {
        white: links.clone(),
        journal: Some(probe.sink()),
        ..BenchParts::standard()
    }) else {
        return;
    };
    arm(&mut bench.backend, plain_spec());
    bench.drive(10);
    links.directives.publish(white_directive(
        6500.0,
        camera_contract::white::WhiteTransition::Over(std::time::Duration::from_millis(900)),
    ));
    bench.drive(6);
    let boundary = next_sequence(&bench) + 1;
    bench.command(VideoProbeCommand::SceneBoundary {
        request: REQUEST,
        from_sequence: boundary,
    });
    let event = drive_until_scene_event(&mut bench, 30).expect("событие сброса");
    bench.drive(12);
    bench.finish();
    let file = probe.finish();

    let applied: Vec<(u64, f64)> = file
        .of_kind("white_frame")
        .iter()
        .map(|record| {
            (
                record["seq"].as_u64().expect("seq"),
                record["applied"]["mired"].as_f64().expect("applied.mired"),
            )
        })
        .collect();
    let around = |from: u64, to: u64| applied.iter().filter(|(seq, _)| (from..=to).contains(seq)).count();
    assert!(
        around(boundary - 3, boundary + 3) >= 7,
        "записи белой есть на кадрах вокруг границы: {applied:?}"
    );
    // Майреды убывают (2800 К -> 6500 К) на ВСЕХ кадрах после начала перехода, в том числе через границу: ни скачка
    // назад к началу перехода, ни рывка на цель.
    let after_start: Vec<f64> = applied
        .iter()
        .filter(|(seq, _)| *seq >= boundary - 4)
        .map(|(_, mired)| *mired)
        .collect();
    assert!(
        after_start.windows(2).all(|pair| pair[1] <= pair[0] + 1e-9),
        "белая едет монотонно через границу: {after_start:?}"
    );
    let before = applied
        .iter()
        .find(|(seq, _)| *seq == boundary - 1)
        .expect("кадр до границы")
        .1;
    let at = applied
        .iter()
        .find(|(seq, _)| *seq == event.frame.sequence)
        .expect("кадр границы")
        .1;
    let step_before = applied.iter().find(|(seq, _)| *seq == boundary - 2).expect("кадр").1 - before;
    assert!(
        before - at > 0.0 && (before - at) < 4.0 * step_before.max(1e-6),
        "шаг через границу такой же, как до неё"
    );
    assert!(
        file.events("memory_reset")
            .iter()
            .all(|record| record["owner"] != "white"),
        "владельца «белая» среди сброшенных нет"
    );
}

#[test]
fn the_render_auto_exposure_starts_over_with_the_scene_and_is_named_as_an_owner() {
    let probe = JournalProbe::recording_with("scene-ae", scene_layers(), JournalProbe::quick_config());
    let Some(mut bench) = auto_exposure_bench(&probe) else {
        return;
    };
    arm(&mut bench.backend, plain_spec());
    bench.drive(20);
    let boundary = next_sequence(&bench) + 2;
    bench.command(VideoProbeCommand::SceneBoundary {
        request: REQUEST,
        from_sequence: boundary,
    });
    let event = drive_until_scene_event(&mut bench, 30).expect("событие сброса");
    bench.drive(4);
    bench.finish();
    let file = probe.finish();

    let ae_reset = event
        .owners
        .iter()
        .find(|reset| reset.owner == SceneMemoryOwner::AutoExposure)
        .expect("AE рендера назван среди сброшенных владельцев");
    assert_eq!(ae_reset.frame.sequence, boundary);
    assert!(
        file.events("memory_reset")
            .iter()
            .any(|record| record["owner"] == "auto_exposure" && record["seq"].as_u64() == Some(boundary)),
        "журнал: память AE сброшена перед кадром `S`"
    );
}

/// Что стенду нужно сверх обычного: конфиг рендера, белая, журнал, свой AE.
struct BenchParts {
    config: render_loop::config::RenderLoopConfig,
    white: render_loop::viewfinder::WhiteLinks,
    journal: Option<frame_journal::JournalSink>,
    own_auto_exposure: bool,
}

impl BenchParts {
    /// Обычный стенд видеопути: конфиг `render_config`, белая держится вручную, журнала и нашего AE нет.
    fn standard() -> Self {
        Self {
            config: render_config(),
            white: held_white(MANUAL_KELVIN),
            journal: None,
            own_auto_exposure: false,
        }
    }
}

/// Стенд видеопути (настоящий бэкенд, RADV) по `parts`: surface присоединена, поток камеры начат.
fn custom_bench(parts: BenchParts) -> Option<Bench> {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let mut config = parts.config;
    if parts.own_auto_exposure {
        config.viewfinder.auto_exposure = render_loop::config::AutoExposureConfig::default();
    }
    let motion = denoise_rig::FakeMotionSource::new(true);
    let mut backend = headless_camera_backend_with_white_or_skip(
        &config,
        stream.viewfinder(),
        Box::new(|context| Ok(Box::new(BullseyeImporter::new(context.clone())))),
        parts.white,
    )?;
    if parts.own_auto_exposure {
        backend = backend.with_auto_exposure(render_loop::viewfinder::AutoExposureLinks {
            directives: camera_contract::three_a::DirectiveSlot::new(),
            proposals: camera_contract::auto_exposure::ExposureProposalChannel::new(),
        });
    }
    if let Some(sink) = parts.journal {
        backend = backend.with_journal(sink);
    }
    let mut backend = backend.with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
        .expect("surface");
    let passport = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
    let epoch = stream.producer().begin_stream(passport).epoch;
    Some(Bench {
        backend,
        stream,
        epoch,
        returned: Arc::new(Returned::default()),
        journal,
        motion,
        frame_index: 0,
        sequence: 1,
        now_ns: GRAY_TS,
    })
}

/// Стенд с нашим AE: тот же видеопуть, но рендер ведёт экспозицию (владелец `AutoExposure` существует).
fn auto_exposure_bench(probe: &JournalProbe) -> Option<Bench> {
    custom_bench(BenchParts {
        journal: Some(probe.sink()),
        own_auto_exposure: true,
        ..BenchParts::standard()
    })
}

/// Стенд с заданной политикой размера превью (`video_path_ab.preview_scale`).
fn bench_with_preview_policy(policy: PreviewScalePolicy) -> Option<Bench> {
    let mut parts = BenchParts::standard();
    parts.config.video_path_ab.preview_scale = policy;
    custom_bench(parts)
}

/// Картинка выхода цепочки и число шагов без кодера после прогона на взведённом пути БЕЗ кодера (как во время сцены).
fn tail_picture_without_encoder(policy: PreviewScalePolicy) -> Option<(ViewfinderReadback, u64, u64)> {
    let mut bench = bench_with_preview_policy(policy)?;
    arm(&mut bench.backend, plain_spec());
    bench.drive_and_settle(6);
    let picture = bench
        .backend
        .read_video_output_image()
        .expect("чтение картинки")
        .expect("картинка выхода цепочки");
    let diagnostics = bench.backend.diagnostics();
    let timing = VideoPathTiming::from_parts(Default::default(), Default::default(), diagnostics.video_path_timing);
    bench.finish();
    Some((
        picture,
        timing.encoder_routes.direct,
        timing.encoder_routes.through_chain_total(),
    ))
}

#[test]
fn a_scene_without_an_encoder_computes_the_full_file_frame_whatever_the_preview_policy_says() {
    // E86: во время сцены кодера нет, но хвост цепочки обязан считать кадр файла целиком. Политика половинного превью
    // касается только шагов, пишущих в картинку кодера; без кодера хвост пишет собственную полноразмерную картинку.
    let Some((half_policy, half_direct, half_through)) = tail_picture_without_encoder(PreviewScalePolicy::AlwaysHalf)
    else {
        return;
    };
    let Some((full_policy, full_direct, full_through)) = tail_picture_without_encoder(PreviewScalePolicy::AlwaysFull)
    else {
        return;
    };
    for (picture, direct, through) in [
        (&half_policy, half_direct, half_through),
        (&full_policy, full_direct, full_through),
    ] {
        assert_eq!(
            (picture.width, picture.height),
            (ENCODER_EXTENT.width, ENCODER_EXTENT.height)
        );
        assert_eq!(direct, 0, "кодера нет: прямой записи нет");
        assert!(through > 0, "кадры прошли через цепочку");
        // Весь кадр посчитан, а не четверть: каждый пиксель несёт картинку (не чёрный).
        let lit = picture
            .pixels
            .iter()
            .filter(|pixel| pixel[0] + pixel[1] + pixel[2] > 0.02)
            .count();
        assert_eq!(lit, picture.pixels.len(), "кадр файла посчитан целиком");
    }
    assert_eq!(
        half_policy.pixels, full_policy.pixels,
        "политика превью не меняет картинку хвоста без кодера"
    );
}
