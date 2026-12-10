//! Сквозные GPU-тесты честного учёта потерь видеопути (сессия video 11a, пакет P3) на настоящем
//! `VulkanDisplayBackend` (RADV, headless).
//!
//! Что проверяется. Кадры камеры приходят в очередь видоискателя на своём ходу, поток рендера разбирает её по
//! пробуждениям. Медленный экран и занятый кодер задерживают разбор, и очередь обязана это пережить: кадр, который
//! ждёт, не теряется и не обрабатывается впустую. Если очередь всё же переполнилась, потеря считается РАЗДЕЛЬНО по
//! причине, а общий баланс сходится ровно:
//!
//! `кадры сенсора записи = кадры файла + потеря камеры + вытеснение из очереди + «кодер занят» + прочие потери`.
//!
//! * медленный экран (50 мс на тик) при глубокой очереди видеопути файл не теряет ни кадра, при фото-очереди
//!   (глубина 2) теряет — это и есть доказательство, что без глубины очереди медленный показ ломает файл;
//! * остановка потока длиннее очереди (200 мс) теряет самые старые кадры как «очередь переполнена», баланс сходится;
//! * кодер занят короче очереди — без потерь; дольше очереди — самые старые кадры уходят как «кодер занят» и GPU на
//!   них не тратится (число шагов равно числу кадров файла);
//! * вытеснение до границы старта — не потеря файла, считается отдельно;
//! * дыра камеры считается потерей камеры, и баланс сходится.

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

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use raw_frame_stream::{RawFrameStreamConfig, VideoQueueDemand, ViewfinderPacing};
use render_loop::backend::DisplayBackend as _;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    RecordBoundary, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeSinkDiagnostics,
    VideoProbeTargetExtent,
};
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, arm_and_attach_sink, arm_spec, stop_and_disarm};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
/// Период кадров камеры 60 к/с.
const CAMERA_PERIOD: Duration = Duration::from_micros(16_667);
/// Пауза между пробуждениями стенда (на телефоне поток просыпается по приходу кадра; стенд опрашивает).
const WAKE_SPACING: Duration = Duration::from_millis(4);

fn bench_config() -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: WhiteBalanceConfig {
                max_hidden_frames: 0,
                ..WhiteBalanceConfig::default()
            },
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

/// Конфиг потока: очередь видеопути заказана (`VideoDepth`, 6 кадров) или остаётся фото-очередью (глубина 2).
fn stream_config(queue: VideoQueueDemand) -> RawFrameStreamConfig {
    RawFrameStreamConfig {
        viewfinder_pacing: ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        video_queue_demand: queue,
        ..RawFrameStreamConfig::default()
    }
}

/// Итог записи: что дошло до кодера и все счётчики потерь.
struct Recording {
    presented_pts: Vec<i64>,
    probe: VideoProbeSinkDiagnostics,
    steps_submitted: u64,
}

impl Recording {
    /// Сумма всех раздельных потерь кадров записи.
    fn lost_total(&self) -> u64 {
        self.probe.drops_camera_lost
            + self.probe.drops_queue_overflow
            + self.probe.drops_encoder_busy
            + self.probe.drops_render_not_live
            + self.probe.drops_encoder_error
    }

    /// Инвариант записи: каждый кадр сенсора диапазона записи либо в файле, либо в ровно одной причине потери.
    fn assert_balanced(&self, sensor_frames: usize, what: &str) {
        let accounted = self.presented_pts.len() as u64 + self.lost_total();
        assert_eq!(
            accounted,
            sensor_frames as u64,
            "{what}: кадры сенсора {sensor_frames} = файл {} + потери {} (камера {}, очередь {}, кодер занят {}, прочее {}): {:?}",
            self.presented_pts.len(),
            self.lost_total(),
            self.probe.drops_camera_lost,
            self.probe.drops_queue_overflow,
            self.probe.drops_encoder_busy,
            self.probe.drops_render_not_live + self.probe.drops_encoder_error,
            self.probe
        );
    }
}

/// Как поток рендера ведёт себя на тиках: сколько стоит в «показе» (медленный экран) и как часто.
#[derive(Clone, Copy)]
struct SlowDisplay {
    /// Каждый `every_ticks`-й тик поток стоит в показе `stall`.
    every_ticks: u32,
    stall: Duration,
    /// Медленный показ только на первых `until_tick` тиках: хвост записи идёт без задержек (кадр границы стопа
    /// обязан дойти).
    until_tick: u32,
}

/// Сколько кадров стенд прогоняет синхронно до начала записи: первый шаг видео компилирует пайплайны (сотни мс), и
/// это холодный старт, а не то, что проверяют тесты ниже. Кадры прогрева лежат до границы старта.
const WARMUP_FRAMES: usize = 8;

/// Гоняет кадры камеры 60 к/с из отдельного потока, пока «поток рендера» (этот) просыпается и разбирает очередь;
/// `slow` — медленный показ. Запись начинается с кадра `WARMUP_FRAMES` и кончается на последнем; `frames` — всего
/// кадров вместе с прогревом.
fn record_with_camera_thread(
    queue: VideoQueueDemand,
    frames: usize,
    slow: Option<SlowDisplay>,
    busy_on: Vec<usize>,
) -> Option<Recording> {
    let mut bench =
        ViewfinderBench::start_with_stream_config(&bench_config(), neutral_gray(), frames, stream_config(queue))?;
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, busy_on);
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES)),
    );
    // Прогрев: кадры до границы старта идут синхронно, по одному на пробуждение.
    let mut frame_index = 0_u64;
    for index in 0..WARMUP_FRAMES {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &bench.returned,
        );
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    let camera_done = AtomicBool::new(false);
    let ViewfinderBench {
        backend,
        stream,
        epoch,
        returned,
        ..
    } = &mut bench;
    let mut tick = 0_u32;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let started = Instant::now();
            for index in WARMUP_FRAMES..frames {
                // Камера не ждёт поток рендера: кадр приходит по своим часам.
                let due = started + CAMERA_PERIOD * u32::try_from(index - WARMUP_FRAMES).expect("индекс");
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                offer(
                    stream,
                    *epoch,
                    frame_timestamp(index),
                    i64::try_from(index).expect("индекс") + 1,
                    returned,
                );
            }
            camera_done.store(true, Ordering::Release);
        });
        while !camera_done.load(Ordering::Acquire) {
            backend.render_with_video_steps(timing(frame_index));
            frame_index += 1;
            tick += 1;
            std::thread::sleep(WAKE_SPACING);
            if let Some(slow) = slow
                && tick <= slow.until_tick
                && tick.is_multiple_of(slow.every_ticks)
            {
                // Поток застрял в показе: acquire/`queue_present` долго не возвращаются, очередь копится.
                std::thread::sleep(slow.stall);
            }
        }
    });
    // Хвост: дописать оставшиеся шаги.
    for _ in 0..12 {
        backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    let probe = backend.diagnostics().viewfinder.expect("vf").video_probe;
    let steps_submitted = backend.diagnostics().video_path_timing.video_step_cpu.steps_submitted;
    let presented_pts = log.lock().expect("log").presented.iter().map(|&(_, pts)| pts).collect();
    stop_and_disarm(backend, RecordBoundary::from_nanos(frame_timestamp(frames - 1)));
    bench.finish();
    Some(Recording {
        presented_pts,
        probe,
        steps_submitted,
    })
}

#[test]
fn a_slow_display_does_not_cost_the_file_a_frame_with_the_deep_video_queue_but_does_with_the_photo_queue() {
    const RECORDED: usize = 90;
    const FRAMES: usize = WARMUP_FRAMES + RECORDED;
    // Каждый 8-й тик (в первой половине записи) поток стоит в показе 50 мс: за это время приходит ~3 кадра камеры.
    let slow = Some(SlowDisplay {
        every_ticks: 8,
        stall: Duration::from_millis(50),
        until_tick: 80,
    });
    let Some(deep) = record_with_camera_thread(VideoQueueDemand::VideoDepth, FRAMES, slow, Vec::new()) else {
        return;
    };
    let expected: Vec<i64> = (WARMUP_FRAMES..FRAMES).map(frame_timestamp).collect();
    assert_eq!(
        deep.presented_pts, expected,
        "медленный экран не стоит файлу ни кадра: все {RECORDED} кадров записи, pts == sensor_ts"
    );
    assert_eq!(deep.lost_total(), 0, "{:?}", deep.probe);
    assert_eq!(deep.probe.queue_overflow_outside_recording, 0);
    deep.assert_balanced(RECORDED, "глубокая очередь, экран 50 мс");

    // Контроль: тот же медленный экран на фото-очереди (глубина 2) ломает файл. Без глубины очереди пакет P3 не
    // доказан: потеря ровно такого рода и была на телефоне.
    let Some(shallow) = record_with_camera_thread(VideoQueueDemand::PhotoDepth, FRAMES, slow, Vec::new()) else {
        return;
    };
    assert!(
        shallow.probe.drops_queue_overflow > 0,
        "фото-очередь (2 кадра) 50-мс остановку не переживает: {:?}",
        shallow.probe
    );
    shallow.assert_balanced(RECORDED, "фото-очередь, экран 50 мс");
}

#[test]
fn a_display_stall_longer_than_the_queue_loses_the_oldest_frames_as_queue_overflow_and_the_sum_balances() {
    const RECORDED: usize = 90;
    const FRAMES: usize = WARMUP_FRAMES + RECORDED;
    // Раз в 20 тиков поток стоит 200 мс (12 кадров камеры) при очереди в 6 кадров: часть кадров вытесняется.
    let slow = Some(SlowDisplay {
        every_ticks: 20,
        stall: Duration::from_millis(200),
        until_tick: 40,
    });
    let Some(run) = record_with_camera_thread(VideoQueueDemand::VideoDepth, FRAMES, slow, Vec::new()) else {
        return;
    };
    assert!(
        run.probe.drops_queue_overflow >= 4,
        "очередь в 6 кадров не держит остановку 200 мс (12 кадров): {:?}",
        run.probe
    );
    assert_eq!(
        run.probe.drops_encoder_busy, 0,
        "кодер был свободен: потеря не «кодер занят»"
    );
    assert_eq!(
        run.probe.drops_camera_lost, 0,
        "камера кадры доставила: это не её потеря"
    );
    assert_eq!(
        run.probe
            .drop_events
            .iter()
            .filter(|event| event.sensor_timestamp_ns.is_some())
            .count() as u64,
        run.lost_total().min(run.probe.drop_events.len() as u64),
        "каждая потеря привязана к метке сенсора (события могут быть ограничены окном журнала)"
    );
    run.assert_balanced(RECORDED, "экран 200 мс");
    assert_eq!(
        run.steps_submitted,
        (run.presented_pts.len() + WARMUP_FRAMES) as u64,
        "GPU потрачен только на кадры файла и прогрева (до границы старта): вытесненные не обрабатывались"
    );
}

/// Запись без камеры-потока: `frames` кадров, по одному на пробуждение; кодер «занят» на acquire из `busy_on`.
fn record_with_busy_encoder(frames: usize, busy_on: Vec<usize>) -> Option<Recording> {
    let mut bench = ViewfinderBench::start_with_stream_config(
        &bench_config(),
        neutral_gray(),
        frames,
        stream_config(VideoQueueDemand::VideoDepth),
    )?;
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, busy_on);
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    for index in 0..frames {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &bench.returned,
        );
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    for _ in 0..12 {
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    let steps_submitted = bench
        .backend
        .diagnostics()
        .video_path_timing
        .video_step_cpu
        .steps_submitted;
    let presented_pts = log.lock().expect("log").presented.iter().map(|&(_, pts)| pts).collect();
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(frames - 1)),
    );
    bench.finish();
    Some(Recording {
        presented_pts,
        probe,
        steps_submitted,
    })
}

#[test]
fn an_encoder_busy_for_fewer_wakes_than_the_queue_depth_loses_no_frame_and_wastes_no_gpu() {
    const FRAMES: usize = 24;
    // Acquire 2..=4 заняты: три пробуждения подряд кодер не отдаёт картинку (3 <= глубины очереди 6).
    let Some(run) = record_with_busy_encoder(FRAMES, vec![2, 3, 4]) else {
        return;
    };
    let expected: Vec<i64> = (0..FRAMES).map(frame_timestamp).collect();
    assert_eq!(run.presented_pts, expected, "все кадры в файле, в порядке меток");
    assert_eq!(run.lost_total(), 0, "{:?}", run.probe);
    assert!(run.probe.steps_waited_for_encoder_image >= 1, "шаг ждал картинку");
    assert_eq!(
        run.steps_submitted, FRAMES as u64,
        "один шаг на кадр: ожидание GPU не тратило"
    );
    run.assert_balanced(FRAMES, "кодер занят 3 пробуждения");
}

#[test]
fn an_encoder_busy_for_more_wakes_than_the_queue_depth_loses_the_oldest_frames_as_encoder_busy_with_no_gpu_spent() {
    const FRAMES: usize = 30;
    // Acquire 2..=15 заняты: 14 пробуждений подряд кодер не отдаёт картинку (14 > глубины очереди 6).
    let Some(run) = record_with_busy_encoder(FRAMES, (2..=15).collect()) else {
        return;
    };
    let lost = (FRAMES - run.presented_pts.len()) as u64;
    assert!(
        lost >= 6,
        "14 ждущих кадров в очереди из 6: вытеснено не меньше шести, потеряно {lost}"
    );
    assert_eq!(
        run.probe.drops_encoder_busy, lost,
        "каждая потеря - «кодер занят», а не потеря камеры или очереди рендера: {:?}",
        run.probe
    );
    assert_eq!(run.probe.drops_camera_lost, 0);
    assert_eq!(run.probe.drops_queue_overflow, 0);
    assert!(
        run.presented_pts.windows(2).all(|pair| pair[0] < pair[1]),
        "кадры файла идут строго по возрастанию меток: {:?}",
        run.presented_pts
    );
    assert_eq!(
        run.steps_submitted,
        run.presented_pts.len() as u64,
        "GPU потрачен только на кадры файла: вытесненные ждали и не обрабатывались"
    );
    let lost_stamps: Vec<i64> = run
        .probe
        .drop_events
        .iter()
        .filter_map(|event| event.sensor_timestamp_ns)
        .collect();
    assert_eq!(
        lost_stamps.len() as u64,
        lost,
        "потеря на кадр — событие с меткой сенсора"
    );
    assert!(
        lost_stamps.iter().all(|stamp| !run.presented_pts.contains(stamp)),
        "потерянные кадры в файл не попали"
    );
    run.assert_balanced(FRAMES, "кодер занят дольше очереди");
}

#[test]
fn frames_evicted_before_the_recording_start_are_counted_apart_and_are_not_file_losses() {
    const BEFORE_START: usize = 12;
    const RECORDED: usize = 10;
    let frames = BEFORE_START + RECORDED;
    let Some(mut bench) = ViewfinderBench::start_with_stream_config(
        &bench_config(),
        neutral_gray(),
        frames,
        stream_config(VideoQueueDemand::VideoDepth),
    ) else {
        return;
    };
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    // Запись начинается с кадра BEFORE_START; предыдущие 12 приходят, пока поток рендера не просыпается.
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(BEFORE_START)),
    );
    for index in 0..BEFORE_START {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &bench.returned,
        );
    }
    let mut frame_index = 0_u64;
    for index in BEFORE_START..frames {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &bench.returned,
        );
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    for _ in 0..12 {
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    let presented: Vec<i64> = log.lock().expect("log").presented.iter().map(|&(_, pts)| pts).collect();
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(frames - 1)),
    );
    bench.finish();

    assert_eq!(
        probe.queue_overflow_outside_recording, 7,
        "13 кадров пришли до первого пробуждения в очередь из 6: вытеснено 7 самых старых, все до границы старта: {probe:?}"
    );
    assert_eq!(probe.drops_queue_overflow, 0, "в запись вытеснение не попало");
    let recorded: Vec<i64> = (BEFORE_START..frames).map(frame_timestamp).collect();
    assert_eq!(
        presented, recorded,
        "в файле ровно кадры от границы старта, ни один не потерян"
    );
    let recording = Recording {
        presented_pts: presented,
        probe,
        steps_submitted: 0,
    };
    assert_eq!(recording.lost_total(), 0);
    recording.assert_balanced(RECORDED, "вытеснение до старта");
}

#[test]
fn a_camera_gap_is_counted_as_camera_loss_next_to_the_file_and_the_sum_balances() {
    const FRAMES: usize = 24;
    // Камера не донесла кадры 8, 9 и 10: метки сенсора идут дальше, номера кадров камеры тоже.
    const GAP: std::ops::Range<usize> = 8..11;
    let Some(mut bench) = ViewfinderBench::start_with_stream_config(
        &bench_config(),
        neutral_gray(),
        FRAMES,
        stream_config(VideoQueueDemand::VideoDepth),
    ) else {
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
    for index in 0..FRAMES {
        if !GAP.contains(&index) {
            offer(
                &bench.stream,
                bench.epoch,
                frame_timestamp(index),
                i64::try_from(index).expect("индекс") + 1,
                &bench.returned,
            );
        }
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    for _ in 0..12 {
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    let presented: Vec<i64> = log.lock().expect("log").presented.iter().map(|&(_, pts)| pts).collect();
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();

    let expected: Vec<i64> = (0..FRAMES)
        .filter(|index| !GAP.contains(index))
        .map(frame_timestamp)
        .collect();
    assert_eq!(presented, expected, "в файле все доставленные кадры");
    let run = Recording {
        presented_pts: presented,
        probe,
        steps_submitted: 0,
    };
    assert_eq!(
        run.probe.drops_camera_lost,
        GAP.len() as u64,
        "три дыры камеры: {:?}",
        run.probe
    );
    assert_eq!(
        run.probe.drops_queue_overflow + run.probe.drops_encoder_busy,
        0,
        "очередь и кодер тут ни при чём"
    );
    run.assert_balanced(FRAMES, "дыра камеры");
}
