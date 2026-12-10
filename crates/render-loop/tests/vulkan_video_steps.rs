//! Сквозные GPU-тесты шагов видео (D1 §3) на настоящем `VulkanDisplayBackend` (RADV, headless):
//!
//! * каждый кадр камеры — свой сабмит: 120 кадров 60 к/с при неровных и пропущенных тиках показа дают ровно
//!   120 кадров кодера с `pts == sensor_ts` (база 07: per-tick опрос терял кадры, 44–55 к/с вместо 60);
//! * фронтальная 30 к/с в файле 60 к/с: каждый кадр дважды, шаг дубля ровно период файла;
//! * границы старта и стопа — по меткам сенсора; стоп дописывает хвост до кадра границы и сам отключает кодер,
//!   превью видео живёт дальше;
//! * занятый кодер (`Busy`) считается и теряет только свой кадр кодера, экран продолжает обновляться;
//! * QuickTake: взвод без стабилизации и подключение подряд — первый кадр файла без задержки look-ahead, без
//!   кропа стабилизации.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use std::time::Duration;

use camera_contract::ids::CameraId;
use render_loop::backend::{DisplayBackend, PresentOutcome};
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    RecordBoundary, VideoArmSpec, VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand,
    VideoProbeCommandOutcome, VideoProbeTargetExtent,
};
use shell_contract::clock::MonotonicNanos;
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, arm_and_attach_sink, arm_spec, stop_and_disarm};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, stream_passport, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
/// Период файла 60 к/с в правилах кормления (целочисленное деление секунды).
const FILE_PERIOD_60_NS: i64 = 1_000_000_000 / 60;
/// Пауза между пробуждениями стенда: GPU успевает закончить шаги (на телефоне пробуждения — каждый vsync).
const WAKE_SPACING: Duration = Duration::from_millis(2);

fn bench_config() -> RenderLoopConfig {
    let white = WhiteBalanceConfig {
        max_hidden_frames: 0,
        ..WhiteBalanceConfig::default()
    };
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: white,
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

fn spec_60() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::LegacyViewfinderUpscale,
    )
}

/// Как стенд будит поток рендера между приходами кадров.
#[derive(Debug, Clone, Copy)]
enum Wake {
    /// Тик рисует кадр показа (шаги видео идут в нём же, до показа).
    Present,
    /// Тик пропущен (сход на ближнюю линию / таймаут acquire): поток только прогоняет шаги видео.
    StepsOnly,
    /// Поток не просыпался: следующий кадр придёт «парой» с этим.
    Asleep,
}

/// Неровный приход относительно тиков: пары кадров, пропущенные тики, обычные тики.
const WAKE_PATTERN: [Wake; 6] = [
    Wake::Present,
    Wake::Asleep,
    Wake::StepsOnly,
    Wake::Present,
    Wake::Asleep,
    Wake::StepsOnly,
];

/// Будит бэкенд по сценарию; возвращает число тиков, показавших кадр.
fn wake(bench: &mut ViewfinderBench, how: Wake, frame_index: &mut u64) -> u64 {
    let presented = match how {
        Wake::Present => {
            let outcome = bench.backend.render_with_video_steps(timing(*frame_index));
            *frame_index += 1;
            u64::from(matches!(outcome, PresentOutcome::Presented))
        }
        Wake::StepsOnly => {
            bench.backend.run_video_steps(MonotonicNanos::from_nanos(
                i64::try_from(*frame_index).expect("index") * 1_000_000,
            ));
            0
        }
        Wake::Asleep => return 0,
    };
    std::thread::sleep(WAKE_SPACING);
    presented
}

/// Дописывает оставшиеся шаги: несколько тиков показа без новых кадров.
fn settle(bench: &mut ViewfinderBench, frame_index: &mut u64) {
    for _ in 0..4 {
        wake(bench, Wake::Present, frame_index);
    }
}

fn presented_pts(log: &std::sync::Mutex<video_path_rig::EncoderLog>) -> Vec<i64> {
    log.lock().expect("log").presented.iter().map(|&(_, pts)| pts).collect()
}

#[test]
fn every_camera_frame_reaches_encoder_despite_jittered_and_skipped_display_ticks() {
    // Обе цепочки: прежний апскейл видоискателя и единый видео-ISP (шумодав, три слота шагов).
    for chain_mode in [
        VideoProbeChainMode::LegacyViewfinderUpscale,
        VideoProbeChainMode::UnifiedVideoIsp,
    ] {
        every_camera_frame_reaches_encoder_on_chain(chain_mode);
    }
}

fn every_camera_frame_reaches_encoder_on_chain(chain_mode: VideoProbeChainMode) {
    const FRAMES: usize = 120;
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), FRAMES) else {
        return;
    };
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        VideoArmSpec {
            chain_mode,
            ..spec_60()
        },
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    let mut display_presents = 0_u64;
    for index in 0..FRAMES {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        display_presents += wake(&mut bench, WAKE_PATTERN[index % WAKE_PATTERN.len()], &mut frame_index);
    }
    settle(&mut bench, &mut frame_index);

    let expected: Vec<i64> = (0..FRAMES).map(frame_timestamp).collect();
    assert_eq!(
        presented_pts(&log),
        expected,
        "ровно 120 кадров кодера, pts == sensor_ts ({chain_mode:?})"
    );
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.frames_composed, FRAMES as u64);
    assert_eq!(probe.drops_camera_lost, 0);
    // Ложный «занят» тестового WSI приходит на каждый 32-й его acquire. Конвейер видит это реже или чаще в
    // зависимости от загрузки машины: повторы подставного кодера тоже считаются в эти 32, поэтому на 120
    // кадров выходит 4–5 ответов (замер 10.12.2026: период 22–24 запроса конвейера). Жёсткий потолок «4»
    // ловил загрузку процессора, а не дефект. Проверяем то, что важно: «занят» остаётся редким (не чаще
    // одного на 16 запросов) — системное обратное давление кодера дало бы его на каждом втором-третьем.
    let (spurious, acquire_requests) = {
        let log = log.lock().expect("log");
        (log.wsi_spurious_busy, log.acquire_requests)
    };
    assert!(
        acquire_requests >= FRAMES,
        "каждый кадр просил картинку кодера: {acquire_requests}"
    );
    assert!(
        spurious * 16 <= acquire_requests,
        "«занят» без сценария — только редкие ложные ответы WSI: {spurious} на {acquire_requests} запросов"
    );
    assert_eq!(probe.drops_render_not_live, 0);
    assert_eq!(bench.stream.counters().dropped_jitter_overflow, 0);
    // Тиков показа было втрое меньше кадров: кодер от них не зависит.
    assert!(display_presents < FRAMES as u64 / 2, "тики показа: {display_presents}");

    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    assert!(log.lock().expect("log").detached);
    bench.finish();
}

/// Камера не ждёт поток рендера: кадры приходят, пока он крутит шаги. Без предела цикл «пока есть кадр и свободный
/// слот» не возвращал бы управление, пока приход не отстанет от GPU: поток не доходил бы до пауз, команд и тика
/// показа (на телефоне такой проход длился сотни миллисекунд). Одно пробуждение — не больше оборота кольца шагов.
/// Оговорка: GPU стенда занимает слоты дольше прихода кадров, поэтому сам цикл здесь кончился бы и без предела;
/// срез именно предела проверяет `step_budget::tests`, а этот тест держит сквозной контракт на живом бэкенде.
#[test]
fn one_wake_runs_at_most_the_configured_number_of_steps_while_frames_keep_arriving() {
    use std::sync::atomic::{AtomicBool, Ordering};

    const FRAMES: usize = 400;
    // Граница шагов за пробуждение из конфига (`video_steps.max_steps_per_wake`): меньше обычной, чтобы её было видно.
    const STEP_RING_TURN: u64 = 3;
    let mut config = bench_config();
    config.video_steps.max_steps_per_wake = u32::try_from(STEP_RING_TURN).expect("граница");
    let Some(mut bench) = ViewfinderBench::start(&config, neutral_gray(), FRAMES) else {
        return;
    };
    let (sink, _log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let stop_feeding = AtomicBool::new(false);
    let ViewfinderBench {
        backend,
        stream,
        epoch,
        returned,
        ..
    } = &mut bench;
    let processed_in_one_wake = std::thread::scope(|scope| {
        scope.spawn(|| {
            for index in 0..FRAMES {
                if stop_feeding.load(Ordering::Acquire) {
                    break;
                }
                offer(
                    stream,
                    *epoch,
                    frame_timestamp(index),
                    i64::try_from(index).expect("index") + 1,
                    returned,
                );
                std::thread::sleep(Duration::from_micros(200));
            }
        });
        // Дать очереди накопить кадры, затем ровно одно пробуждение потока рендера.
        std::thread::sleep(Duration::from_millis(5));
        backend.run_video_steps(MonotonicNanos::from_nanos(1_000_000));
        let processed = backend.diagnostics().viewfinder.expect("vf").counters.frames_processed;
        stop_feeding.store(true, Ordering::Release);
        processed
    });
    assert!(
        (1..=STEP_RING_TURN).contains(&processed_in_one_wake),
        "за одно пробуждение шагов не больше границы из конфига ({STEP_RING_TURN}), было {processed_in_one_wake}"
    );

    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
}

#[test]
fn front_camera_30_in_60_file_writes_each_frame_twice_with_exact_period() {
    const FRONT_FRAMES: usize = 10;
    // Камера «1» — фронтальная (каталога объективов в стенде нет — сторона по умолчанию).
    let passport = render_loop_front_passport();
    let Some(mut bench) =
        ViewfinderBench::start_with_passport(&bench_config(), neutral_gray(), FRONT_FRAMES * 2, passport)
    else {
        return;
    };
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    for front_index in 0..FRONT_FRAMES {
        // 30 к/с: метки сенсора через 33,3 мс (каждая вторая метка сетки стенда).
        let stand_index = front_index * 2;
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(stand_index),
            i64::try_from(front_index).expect("index") + 1,
            &bench.returned,
        );
        wake(&mut bench, Wake::Present, &mut frame_index);
        wake(&mut bench, Wake::Present, &mut frame_index);
    }
    settle(&mut bench, &mut frame_index);

    // Дубль пишется, когда известна метка СЛЕДУЮЩЕГО живого кадра (FixB2 #11: иначе при пачке HAL дубль занимает слот
    // следующего кадра). Поэтому у последнего кадра дубля нет: следующего не было, слот закрывается при стопе и
    // считается в `front_duplicate_unwritten`, а не теряется молча.
    let pts = presented_pts(&log);
    assert_eq!(pts.len(), FRONT_FRAMES * 2 - 1, "{pts:?}");
    for (front_index, pair) in pts.chunks(2).enumerate() {
        if pair.len() < 2 {
            assert_eq!(front_index, FRONT_FRAMES - 1, "без дубля только последний кадр");
            assert_eq!(pair[0], frame_timestamp(front_index * 2));
            continue;
        }
        assert_eq!(
            pair[0],
            frame_timestamp(front_index * 2),
            "основной кадр — метка сенсора"
        );
        assert_eq!(pair[1] - pair[0], FILE_PERIOD_60_NS, "дубль — ровно через период файла");
    }
    assert!(pts.windows(2).all(|step| step[1] > step[0]));
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.front_doubled_frames, FRONT_FRAMES as u64 - 1);
    assert_eq!(probe.front_duplicate_collided, 0, "{probe:?}");
    assert_eq!(
        bench
            .backend
            .diagnostics()
            .viewfinder
            .expect("vf")
            .counters
            .frames_processed,
        FRONT_FRAMES as u64,
        "дубль — перекомпоновка без второго прохода ISP"
    );

    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRONT_FRAMES * 2)),
    );
    let closed = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(
        closed.front_duplicate_unwritten, 1,
        "дубль последнего кадра не записан и посчитан: {closed:?}"
    );
    bench.finish();
}

#[test]
fn start_and_stop_boundaries_follow_sensor_time_and_stop_closes_encoder_after_tail() {
    const FRAMES: usize = 14;
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), FRAMES) else {
        return;
    };
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    // Запись «нажата» между кадрами 2 и 3: кадры раньше границы — только превью.
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(3)),
    );
    let mut frame_index = 0_u64;
    for index in 0..FRAMES {
        if index == 6 {
            // Стоп «нажат» с границей на кадре 8: кадры 6..=8 ещё пишутся (хвост), дальше файл закрыт.
            assert_eq!(
                bench
                    .backend
                    .apply_video_probe_command(VideoProbeCommand::DetachEncoder {
                        ends_at: RecordBoundary::from_nanos(frame_timestamp(8)),
                    }),
                VideoProbeCommandOutcome::Applied
            );
        }
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        wake(&mut bench, Wake::Present, &mut frame_index);
    }
    settle(&mut bench, &mut frame_index);

    let expected: Vec<i64> = (3..=8).map(frame_timestamp).collect();
    assert_eq!(presented_pts(&log), expected);
    assert!(
        log.lock().expect("log").detached,
        "кодер отключился сам после кадра границы"
    );
    let vf = bench.backend.diagnostics().viewfinder.expect("vf");
    assert_eq!(
        vf.video_probe.phase,
        VideoPathPhase::Armed,
        "превью видео живёт после стопа"
    );
    assert!(!vf.video_probe.active);
    assert_eq!(vf.video_probe.encoder_sessions_closed, 1);
    assert_eq!(vf.video_probe.stop_tail_timeouts, 0);
    assert_eq!(
        vf.counters.frames_processed, FRAMES as u64,
        "превью обработало все кадры, и до, и после записи"
    );

    video_path_rig::disarm_and_settle(&mut bench.backend);
    bench.finish();
}

#[test]
fn short_encoder_busy_delays_frames_without_losing_them_while_display_keeps_updating() {
    const FRAMES: usize = 8;
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), FRAMES) else {
        return;
    };
    // Кодер «занят» на 2-м и 5-м acquire (картинка освобождается к следующему пробуждению).
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, vec![2, 5]);
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    let mut display_presents = 0_u64;
    for index in 0..FRAMES {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        display_presents += wake(&mut bench, Wake::Present, &mut frame_index);
    }
    settle(&mut bench, &mut frame_index);

    // Краткая занятость: шаг ждал картинку одно пробуждение, кадры задержаны, но не потеряны.
    let expected: Vec<i64> = (0..FRAMES).map(frame_timestamp).collect();
    assert_eq!(presented_pts(&log), expected);
    let vf = bench.backend.diagnostics().viewfinder.expect("vf");
    assert_eq!(vf.video_probe.drops_encoder_busy, 0);
    assert_eq!(vf.video_probe.steps_waited_for_encoder_image, 2);
    assert!(!vf.video_probe.failed);
    assert_eq!(vf.counters.frames_processed, FRAMES as u64);
    assert!(
        display_presents >= FRAMES as u64,
        "экран показывал каждый тик: {display_presents}"
    );
    assert!(bench.backend.read_viewfinder_image().expect("read").is_some());

    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
}

/// Кодер не отдаёт картинку три пробуждения подряд: кадр ждёт в очереди (предела ожидания нет), ISP на него не
/// тратится, а когда картинка освободилась, он уходит в файл в своём порядке: ничего не потеряно.
#[test]
fn a_busy_window_of_several_wakes_delays_the_frame_and_loses_nothing() {
    const FRAMES: usize = 8;
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), FRAMES) else {
        return;
    };
    // Кадр 1: acquire 2, 3 и 4 заняты (три пробуждения без картинки).
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, vec![2, 3, 4]);
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    for index in 0..FRAMES {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        wake(&mut bench, Wake::Present, &mut frame_index);
    }
    settle(&mut bench, &mut frame_index);

    let expected: Vec<i64> = (0..FRAMES).map(frame_timestamp).collect();
    assert_eq!(presented_pts(&log), expected, "все кадры в файле, в порядке меток");
    let vf = bench.backend.diagnostics().viewfinder.expect("vf");
    assert_eq!(vf.video_probe.drops_encoder_busy, 0);
    assert!(
        vf.video_probe.steps_waited_for_encoder_image >= 1,
        "шаг ждал картинку кодера"
    );
    assert_eq!(
        (vf.video_probe.drops_camera_lost, vf.video_probe.drops_queue_overflow),
        (0, 0),
        "ожидание не переполнило очередь"
    );
    assert_eq!(
        vf.counters.frames_processed, FRAMES as u64,
        "ISP обработал каждый кадр ровно один раз: впустую на ждущий кадр он не тратился"
    );

    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
}

#[test]
fn quicktake_arm_and_attach_in_one_step_records_first_frame_without_stabilization_crop() {
    const FRAMES: usize = 4;
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), FRAMES) else {
        return;
    };
    let mut frame_index = 0_u64;
    // Превью PHOTO до нажатия (видеопуть не взведён) — эталон геометрии.
    offer(&bench.stream, bench.epoch, frame_timestamp(0), 1, &bench.returned);
    wake(&mut bench, Wake::Present, &mut frame_index);
    let photo = bench
        .backend
        .read_viewfinder_image()
        .expect("read")
        .expect("photo preview");

    // QuickTake из PHOTO: спецификация без стабилизации, взвод и кодер подряд, старт — следующий кадр.
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(1)),
    );
    offer(&bench.stream, bench.epoch, frame_timestamp(1), 2, &bench.returned);
    wake(&mut bench, Wake::Present, &mut frame_index);
    viewfinder_rig::flush_encoder_presents(&mut bench.backend, i64::try_from(frame_index).expect("index"));

    // Первый же кадр после нажатия — в файле (look-ahead нет, перенастройки камеры нет).
    assert_eq!(presented_pts(&log), vec![frame_timestamp(1)]);
    let vf = bench.backend.diagnostics().viewfinder.expect("vf");
    assert!(!vf.video_probe.stabilization_active);
    assert_eq!(vf.video_probe.stabilizer_buffered_frames, 0);
    // Геометрия фото: превью после взвода совпадает с превью PHOTO до нажатия (без кропа стабилизации),
    // а кодер получает это изображение целиком.
    let image = bench.backend.read_viewfinder_image().expect("read").expect("image");
    assert_eq!(
        (image.width, image.height),
        (photo.width, photo.height),
        "геометрия превью фото"
    );
    assert_eq!(image.pixels, photo.pixels, "картинка превью не сменилась при QuickTake");
    let (window, blur) = log.lock().expect("log").composed_windows[0];
    let upright = window.upright_content();
    assert_eq!(blur, 0.0);
    assert_eq!(
        upright.width.max(upright.height),
        photo.width.max(photo.height),
        "окно кодера — всё изображение превью фото: {window:?}"
    );
    assert_eq!(upright.width.min(upright.height), photo.width.min(photo.height));

    stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(1)));
    bench.finish();
}

#[test]
fn record_press_does_not_change_preview_image_or_source_window() {
    const FRAMES: usize = 6;
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), FRAMES) else {
        return;
    };
    // Превью VIDEO взведено до записи: это уже цепочка файла.
    video_path_rig::arm(&mut bench.backend, spec_60());
    let mut frame_index = 0_u64;
    for index in 0..3 {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        wake(&mut bench, Wake::Present, &mut frame_index);
    }
    let before = bench
        .backend
        .read_viewfinder_image()
        .expect("read")
        .expect("image before");
    let processed_before = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("vf")
        .counters
        .frames_processed;

    // «Запись»: только подключение кодера, без перевзвода и перенастройки.
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    assert_eq!(
        bench.backend.attach_video_encoder_sink_for_test(
            Box::new(sink),
            RecordBoundary::from_nanos(frame_timestamp(3)),
            video_stabilization::VideoOrientationHint::Landscape0
        ),
        VideoProbeCommandOutcome::Applied
    );
    for index in 3..FRAMES {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        wake(&mut bench, Wake::Present, &mut frame_index);
    }
    settle(&mut bench, &mut frame_index);
    let after = bench
        .backend
        .read_viewfinder_image()
        .expect("read")
        .expect("image after");

    assert_eq!((before.width, before.height), (after.width, after.height));
    assert_eq!(
        before.pixels, after.pixels,
        "нажатие записи не меняет картинку превью (нет скачка)"
    );
    let vf = bench.backend.diagnostics().viewfinder.expect("vf");
    assert_eq!(
        vf.counters.frames_processed,
        processed_before + 3,
        "цепочка не пересоздавалась и не теряла кадры"
    );
    let log = log.lock().expect("log");
    assert_eq!(log.presented.len(), 3);
    for (window, _) in &log.composed_windows {
        let upright = window.upright_content();
        assert_eq!(
            upright.width.max(upright.height),
            before.width.max(before.height),
            "кодер пишет ровно картинку превью: {window:?}"
        );
    }
    drop(log);

    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
}

/// Паспорт стенда с фронтальной камерой «1».
fn render_loop_front_passport() -> camera_contract::frame_passport::StreamPassport {
    camera_contract::frame_passport::StreamPassport {
        camera: CameraId::new("1").expect("camera id"),
        ..stream_passport()
    }
}
