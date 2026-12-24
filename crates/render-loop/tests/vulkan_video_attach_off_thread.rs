//! Подключение кодера не останавливает поток рендера (сессия video 11a, пакет P5) на настоящем `VulkanDisplayBackend`
//! (RADV, headless).
//!
//! Дефект с телефона: в начале каждой записи 4K поток рендера вставал на 85–640 мс, пока строился swapchain кодера;
//! кадры камеры копились и терялись, видоискатель замирал, в начале файла оставалась дыра. Теперь цель строится на
//! служебном потоке, а поток рендера всё это время показывает видоискатель.
//!
//! Построение цели в стенде держит замок, который открывает «камера» на заданном кадре: тест не зависит от скорости
//! машины, а «долгое подключение» длится ровно столько кадров, сколько нужно. Проверяется результат, а не вызов:
//!
//! * команда подключения возвращается сразу, и круги потока рендера за время построения короткие, а шаги видео идут;
//! * очередь камеры не переполняется и камера не теряет кадры;
//! * файл начинается с первого кадра ПОСЛЕ готовности кодера: границы честные (`gap_frames`, `effective_ns`), кадры
//!   файла идут подряд, а потерь после границы нет;
//! * сбой построения цели различим и не роняет видоискатель; стоп и снятие взвода до готовности отменяют
//!   подключение без утечек, готовую цель отпускает служебный поток; второе подключение отклонено;
//! * измеритель показывает, что осталось на потоке рендера, а что ушло на служебный поток.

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

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raw_frame_stream::{RawFrameStreamConfig, VideoQueueDemand, ViewfinderPacing};
use render_loop::backend::DisplayBackend as _;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    RecordBoundary, VideoArmSpec, VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand,
    VideoProbeCommandKind, VideoProbeCommandOutcome, VideoProbeSinkDiagnostics, VideoProbeTargetExtent,
};
use render_loop::vulkan_backend::{VideoProbeSinkBackend, VulkanDisplayBackend};
use support::Journal;
use video_contract::VideoFps;
use video_path_rig::{EncoderLog, RecordingSink, arm, arm_spec, attach_encoder_command, stop_and_disarm};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
/// Период кадров камеры 60 к/с.
const CAMERA_PERIOD: Duration = Duration::from_micros(16_667);
/// Пауза между пробуждениями стенда (на телефоне поток просыпается по приходу кадра; стенд опрашивает).
const WAKE_SPACING: Duration = Duration::from_millis(4);
/// Кадры прогрева до границы старта: первый шаг видео компилирует пайплайны (сотни мс) — это холодный старт, а не то,
/// что проверяют тесты ниже.
const WARMUP_FRAMES: usize = 8;
/// Всего кадров записи после прогрева (1,5 с при 60 к/с).
const RECORDED_FRAMES: usize = 90;
const FRAMES: usize = WARMUP_FRAMES + RECORDED_FRAMES;
/// На каком кадре после прогрева «камера» открывает замок построения цели: подключение занимает ~0,5 с (30 кадров).
const GATE_OPENS_AFTER_FRAMES: usize = 30;
/// Предел круга потока рендера. Остановка из дефекта — 85–640 мс; здесь замок держит построение ≥ 0,5 с, так что
/// встроенное построение дало бы круг не короче 0,4 с. Запас учитывает нагрузку машины другими сборками.
const MAX_RENDER_LAP: Duration = Duration::from_millis(250);
/// На сколько кадров «камера» может обогнать поток рендера. Очередь вмещает около семи кадров (~110 мс), а предел круга
/// выше — 250 мс: без этого ограничения заминка чужой нагрузки между ними теряла кадр и роняла исправный код.
/// Настоящую остановку рендера, в том числе в момент завершения подключения, ловит предел круга за всю запись.
const CAMERA_LEAD_FRAMES: usize = 4;
/// Сколько замок построения ждёт открытия до отказа от ожидания (страховка: сломанный тест не должен вешать машину).
const GATE_SAFETY_TIMEOUT: Duration = Duration::from_secs(5);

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

fn deep_queue() -> RawFrameStreamConfig {
    RawFrameStreamConfig {
        viewfinder_pacing: ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        video_queue_demand: VideoQueueDemand::VideoDepth,
        ..RawFrameStreamConfig::default()
    }
}

/// Замок построения цели: служебный поток стоит, пока тест не пошлёт `()`, потом строит настоящий headless-приёмник
/// и отдаёт его журнал тесту.
struct GatedTarget {
    open: Sender<()>,
    logs: Receiver<Arc<Mutex<EncoderLog>>>,
    /// Построение дошло до приёмника (замок пройден).
    built: Arc<AtomicBool>,
}

/// Подставное построение приёмника для `begin_encoder_attach_for_test`.
fn gated_target(
    context: gpu_vulkan::context::GpuContext,
) -> (
    impl FnOnce() -> Result<Box<dyn VideoProbeSinkBackend>, VideoProbeCommandOutcome> + Send + 'static,
    GatedTarget,
) {
    let (open, gate) = channel::<()>();
    let (log_sender, logs) = channel();
    let built = Arc::new(AtomicBool::new(false));
    let built_in_job = Arc::clone(&built);
    let build = move || {
        let _ = gate.recv_timeout(GATE_SAFETY_TIMEOUT);
        let (sink, log) = RecordingSink::new(&context, ENCODER_EXTENT, Vec::new());
        let _ = log_sender.send(log);
        built_in_job.store(true, Ordering::SeqCst);
        Ok(Box::new(sink) as Box<dyn VideoProbeSinkBackend>)
    };
    (build, GatedTarget { open, logs, built })
}

/// Итог записи с медленным подключением.
struct SlowAttachRun {
    /// Сколько команда подключения не возвращалась потоку рендера.
    begin_duration: Duration,
    /// Круги потока рендера, пока подключение не завершилось.
    laps_while_pending: Vec<Duration>,
    /// Самый длинный круг за всю запись, включая завершение подключения и кадры после него.
    longest_lap: Duration,
    /// Итог подключения (`None` — не завершилось за запись).
    attach_outcome: Option<VideoProbeCommandOutcome>,
    /// Сколько кадров камера уже предложила в момент итога.
    offered_at_completion: usize,
    presented_pts: Vec<i64>,
    probe: VideoProbeSinkDiagnostics,
    steps_submitted: u64,
    attach_timing: Option<render_loop::path_timing::EncoderAttachTiming>,
}

impl SlowAttachRun {
    fn lost_total(&self) -> u64 {
        self.probe.drops_camera_lost
            + self.probe.drops_queue_overflow
            + self.probe.drops_encoder_busy
            + self.probe.drops_render_not_live
            + self.probe.drops_encoder_error
    }
}

/// Сколько шагов видео (по одному на кадр камеры) поток рендера уже отправил.
fn submitted_steps(backend: &mut VulkanDisplayBackend) -> u64 {
    backend.diagnostics().video_path_timing.video_step_cpu.steps_submitted
}

/// Держит «камеру» не дальше [`CAMERA_LEAD_FRAMES`] от потока рендера, но не дольше [`MAX_RENDER_LAP`].
fn wait_for_render_thread(offered: usize, submitted: &AtomicU64) {
    let waiting_since = Instant::now();
    let lead = || (offered as u64).saturating_sub(submitted.load(Ordering::Acquire));
    while lead() >= CAMERA_LEAD_FRAMES as u64 && waiting_since.elapsed() < MAX_RENDER_LAP {
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Запись, в которой подключение кодера держится `GATE_OPENS_AFTER_FRAMES` кадров камеры. «Камера» идёт из своего
/// потока по реальным часам, «поток рендера» (этот) просыпается и разбирает очередь, как на телефоне.
fn record_with_slow_attach() -> Option<SlowAttachRun> {
    let mut bench = ViewfinderBench::start_with_stream_config(&bench_config(), neutral_gray(), FRAMES, deep_queue())?;
    arm(&mut bench.backend, spec_60());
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

    let (build, target) = gated_target(bench.backend.context().clone());
    let begin_started = Instant::now();
    let answer = bench.backend.begin_encoder_attach_for_test(
        build,
        RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES)),
        Default::default(), // ориентация файла: по умолчанию
    );
    let begin_duration = begin_started.elapsed();
    assert_eq!(answer, VideoProbeCommandOutcome::AttachInFlight, "принято, идёт");

    let camera_done = AtomicBool::new(false);
    let offered = AtomicUsize::new(WARMUP_FRAMES);
    let submitted = AtomicU64::new(submitted_steps(&mut bench.backend));
    let mut laps_while_pending = Vec::new();
    let mut longest_lap = Duration::ZERO;
    let mut attach_outcome = None;
    let mut offered_at_completion = 0;
    {
        let ViewfinderBench {
            backend,
            stream,
            epoch,
            returned,
            ..
        } = &mut bench;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let started = Instant::now();
                for index in WARMUP_FRAMES..FRAMES {
                    // Кадр приходит по часам камеры; поток рендера она ждёт, только если он отстал на заминку.
                    let due = started + CAMERA_PERIOD * u32::try_from(index - WARMUP_FRAMES).expect("индекс");
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    wait_for_render_thread(index, &submitted);
                    offer(
                        stream,
                        *epoch,
                        frame_timestamp(index),
                        i64::try_from(index).expect("индекс") + 1,
                        returned,
                    );
                    offered.store(index + 1, Ordering::Release);
                    if index == WARMUP_FRAMES + GATE_OPENS_AFTER_FRAMES {
                        // Цель «достроилась»: служебный поток получает право закончить построение.
                        let _ = target.open.send(());
                    }
                }
                camera_done.store(true, Ordering::Release);
            });
            while !camera_done.load(Ordering::Acquire) {
                let lap_started = Instant::now();
                backend.render_with_video_steps(timing(frame_index));
                let lap = lap_started.elapsed();
                longest_lap = longest_lap.max(lap);
                submitted.store(submitted_steps(backend), Ordering::Release);
                frame_index += 1;
                // Так поток рендера забирает итоги подключения (`collect_finished_video_probe_commands`).
                for record in backend.drain_finished_video_probe_commands() {
                    if record.kind == VideoProbeCommandKind::AttachEncoder && attach_outcome.is_none() {
                        attach_outcome = Some(record.outcome);
                        offered_at_completion = offered.load(Ordering::Acquire);
                    }
                }
                if attach_outcome.is_none() {
                    laps_while_pending.push(lap);
                }
                std::thread::sleep(WAKE_SPACING);
            }
        });
    }
    // Хвост: дописать оставшиеся шаги.
    for _ in 0..12 {
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    let log = target.logs.try_recv().ok()?;
    let diagnostics = bench.backend.diagnostics();
    let probe = diagnostics.viewfinder.expect("vf").video_probe;
    let steps_submitted = diagnostics.video_path_timing.video_step_cpu.steps_submitted;
    let attach_timing = diagnostics.video_path_timing.encoder.attach;
    let presented_pts = log.lock().expect("log").presented.iter().map(|&(_, pts)| pts).collect();
    assert!(target.built.load(Ordering::SeqCst), "построение дошло до приёмника");
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
    Some(SlowAttachRun {
        begin_duration,
        laps_while_pending,
        longest_lap,
        attach_outcome,
        offered_at_completion,
        presented_pts,
        probe,
        steps_submitted,
        attach_timing,
    })
}

#[test]
fn a_slow_target_build_does_not_stall_the_render_thread_and_the_file_starts_at_the_first_frame_after_ready() {
    let Some(run) = record_with_slow_attach() else {
        return;
    };

    // 1. Поток рендера не стоял на построении цели.
    assert!(
        run.begin_duration < MAX_RENDER_LAP,
        "команда подключения вернулась за {:?}: построение цели идёт не на потоке рендера",
        run.begin_duration
    );
    assert!(
        run.laps_while_pending.len() >= GATE_OPENS_AFTER_FRAMES / 2,
        "за время построения поток сделал круги ({} шт.)",
        run.laps_while_pending.len()
    );
    assert!(
        run.longest_lap < MAX_RENDER_LAP,
        "самый длинный круг за запись {:?} (порог {MAX_RENDER_LAP:?})",
        run.longest_lap
    );

    // 2. Видоискатель жил: шаги видео шли на каждый кадр, очередь не переполнялась, камера не теряла кадры.
    assert!(
        run.steps_submitted >= (WARMUP_FRAMES + GATE_OPENS_AFTER_FRAMES) as u64,
        "шаги видео шли все время построения: {} шагов",
        run.steps_submitted
    );
    assert_eq!(
        run.probe.queue_overflow_outside_recording, 0,
        "очередь камеры не переполнялась: {:?}",
        run.probe
    );
    assert_eq!(
        run.probe.drops_camera_lost, 0,
        "камера не теряла кадры: {:?}",
        run.probe
    );
    assert_eq!(run.lost_total(), 0, "ни одной потери записи: {:?}", run.probe);

    // 3. Подключение завершилось успехом, и файл начался с первого кадра после готовности.
    assert_eq!(run.attach_outcome, Some(VideoProbeCommandOutcome::Applied));
    assert!(
        run.offered_at_completion >= WARMUP_FRAMES + GATE_OPENS_AFTER_FRAMES,
        "подключение завершилось не раньше открытия замка (кадров предложено: {})",
        run.offered_at_completion
    );
    let first_pts = *run.presented_pts.first().expect("в файле есть кадры");
    let first_index = (WARMUP_FRAMES..FRAMES)
        .find(|&index| frame_timestamp(index) == first_pts)
        .expect("первый кадр файла — кадр записи");
    assert!(
        first_index >= WARMUP_FRAMES + GATE_OPENS_AFTER_FRAMES,
        "кадры, пришедшие до готовности кодера, в файл не попали: первый кадр файла №{first_index}"
    );
    let expected: Vec<i64> = (first_index..FRAMES).map(frame_timestamp).collect();
    assert_eq!(
        run.presented_pts, expected,
        "после границы кадры файла идут подряд, без дыр и потерь, pts == метка сенсора"
    );

    // 4. Сдвиг начала честно виден в отчёте о старте записи.
    let start = run.probe.recording_start.expect("отчёт о старте записи");
    assert_eq!(start.requested_ns, frame_timestamp(WARMUP_FRAMES));
    assert!(
        start.effective_ns > start.requested_ns,
        "действующая граница сдвинута вперёд: {start:?}"
    );
    assert_eq!(
        start.first_frame_sensor_ts_ns,
        Some(first_pts),
        "точка отсчёта звука — первый записанный кадр"
    );
    assert_eq!(
        start.gap_frames,
        (first_index - WARMUP_FRAMES) as u64,
        "кадры между запросом и готовностью кодера посчитаны, а не потеряны молча: {start:?}"
    );
}

#[test]
fn the_meter_separates_what_stayed_on_the_render_thread_from_the_helper_thread_work() {
    let Some(run) = record_with_slow_attach() else {
        return;
    };
    let attach = run.attach_timing.expect("замер подключения кодера");
    assert_eq!(attach.attach_number, 1);
    assert!(
        attach.command_on_render_thread < MAX_RENDER_LAP,
        "синхронная часть команды на потоке рендера: {:?}",
        attach.command_on_render_thread
    );
    assert!(
        attach.install_on_render_thread < MAX_RENDER_LAP,
        "установка на потоке рендера: {:?}",
        attach.install_on_render_thread
    );
    assert!(
        attach.job_total >= Duration::from_millis(400),
        "служебный поток стоял на построении ≥ 0,4 с (замок держал ~0,5 с): {:?}",
        attach.job_total
    );
    assert!(
        attach.command_to_installed >= attach.job_total,
        "запись ждала кодер не меньше, чем строилась цель: {attach:?}"
    );
    assert!(
        attach.build.swapchain_create > Duration::ZERO && attach.build.total >= attach.build.swapchain_create,
        "стадии построения цели измерены: {:?}",
        attach.build
    );
}

/// Прогрев и взвод для тестов отказов и отмены: кадры стенда идут по одному на пробуждение.
fn armed_warm_bench(frames: usize) -> Option<ViewfinderBench> {
    let mut bench = ViewfinderBench::start_with_stream_config(&bench_config(), neutral_gray(), frames, deep_queue())?;
    arm(&mut bench.backend, spec_60());
    for index in 0..WARMUP_FRAMES {
        show(&mut bench, index);
    }
    Some(bench)
}

fn show(bench: &mut ViewfinderBench, index: usize) {
    offer(
        &bench.stream,
        bench.epoch,
        frame_timestamp(index),
        i64::try_from(index).expect("индекс") + 1,
        &bench.returned,
    );
    bench
        .backend
        .render_with_video_steps(timing(u64::try_from(index).expect("индекс")));
    std::thread::sleep(WAKE_SPACING);
}

fn finished_attach(bench: &mut ViewfinderBench) -> Option<VideoProbeCommandOutcome> {
    bench
        .backend
        .drain_finished_video_probe_commands()
        .into_iter()
        .find(|record| record.kind == VideoProbeCommandKind::AttachEncoder)
        .map(|record| record.outcome)
}

#[test]
fn a_failed_target_build_is_a_distinct_rejection_and_the_viewfinder_keeps_running() {
    const REASON: &str = "поверхность видеокодера отклонена: подставной сбой";
    let Some(mut bench) = armed_warm_bench(WARMUP_FRAMES + 20) else {
        return;
    };
    let answer = bench.backend.begin_encoder_attach_for_test(
        || {
            Err(VideoProbeCommandOutcome::Rejected {
                reason: REASON.to_owned(),
            })
        },
        RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES)),
        Default::default(),
    );
    assert_eq!(answer, VideoProbeCommandOutcome::AttachInFlight);

    let steps_before = bench
        .backend
        .diagnostics()
        .video_path_timing
        .video_step_cpu
        .steps_submitted;
    let mut outcome = None;
    for index in WARMUP_FRAMES..WARMUP_FRAMES + 20 {
        show(&mut bench, index);
        outcome = outcome.or_else(|| finished_attach(&mut bench));
    }
    assert_eq!(
        outcome,
        Some(VideoProbeCommandOutcome::Rejected {
            reason: REASON.to_owned()
        }),
        "причина сбоя цели доходит без изменений и отличима от успеха"
    );
    let diagnostics = bench.backend.diagnostics();
    let probe = diagnostics.viewfinder.expect("vf").video_probe;
    assert_eq!(probe.phase, VideoPathPhase::Armed, "кодер не подключён, взвод жив");
    assert!(!probe.active, "записи нет");
    assert!(
        diagnostics.video_path_timing.video_step_cpu.steps_submitted > steps_before,
        "видоискатель продолжил обрабатывать кадры после сбоя цели"
    );
    assert!(
        diagnostics.video_path_timing.display_frame_cpu.frames_started >= 20,
        "экран получал кадры все время: {:?}",
        diagnostics.video_path_timing.display_frame_cpu
    );
    assert_eq!(
        diagnostics.video_path_timing.encoder.attach, None,
        "неудавшееся подключение замера не оставляет"
    );
    video_path_rig::disarm_and_settle(&mut bench.backend);
    bench.finish();
}

#[test]
fn a_stop_before_the_target_is_ready_cancels_the_attach_and_the_helper_releases_the_target() {
    let Some(mut bench) = armed_warm_bench(WARMUP_FRAMES + 10) else {
        return;
    };
    let census_before = bench.backend.diagnostics().live_objects_by_kind;
    let (build, target) = gated_target(bench.backend.context().clone());
    assert_eq!(
        bench.backend.begin_encoder_attach_for_test(
            build,
            RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES)),
            Default::default()
        ),
        VideoProbeCommandOutcome::AttachInFlight
    );
    show(&mut bench, WARMUP_FRAMES);

    // Стоп до готовности цели: кодера в пути ещё нет, подключение отменяется.
    let stop = bench
        .backend
        .apply_video_probe_command(VideoProbeCommand::DetachEncoder {
            ends_at: RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES)),
        });
    assert_eq!(stop, VideoProbeCommandOutcome::NothingToDetach);
    assert_eq!(
        finished_attach(&mut bench),
        Some(VideoProbeCommandOutcome::AttachCancelled),
        "итог подключения — отмена, а не успех и не молчание"
    );
    assert_eq!(
        bench.backend.diagnostics().viewfinder.expect("vf").video_probe.phase,
        VideoPathPhase::Armed
    );

    // Служебный поток заканчивает построение уже после отмены и сам отпускает цель.
    target.open.send(()).expect("замок открыт");
    let log = target
        .logs
        .recv_timeout(Duration::from_secs(20))
        .expect("цель достроена");
    wait_for(
        "служебный поток отпустил брошенную цель",
        || log.lock().expect("log").detached,
    );
    // Ни одного кадра в кодер не ушло, и объекты Vulkan вернулись к тому, что было до подключения.
    assert!(log.lock().expect("log").presented.is_empty());
    wait_for(
        "перепись объектов Vulkan вернулась к прежней",
        || bench.backend.diagnostics().live_objects_by_kind == census_before,
    );
    show(&mut bench, WARMUP_FRAMES + 1);
    video_path_rig::disarm_and_settle(&mut bench.backend);
    bench.finish();
}

#[test]
fn disarm_before_the_target_is_ready_cancels_the_attach_and_does_not_hang() {
    let Some(mut bench) = armed_warm_bench(WARMUP_FRAMES + 10) else {
        return;
    };
    let (build, target) = gated_target(bench.backend.context().clone());
    assert_eq!(
        bench.backend.begin_encoder_attach_for_test(
            build,
            RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES)),
            Default::default()
        ),
        VideoProbeCommandOutcome::AttachInFlight
    );
    // Снятие взвода не ждёт построения цели: оно завершается, пока замок закрыт.
    let disarm_started = Instant::now();
    video_path_rig::disarm_and_settle(&mut bench.backend);
    assert!(
        disarm_started.elapsed() < GATE_SAFETY_TIMEOUT,
        "снятие взвода не ждало построения цели: {:?}",
        disarm_started.elapsed()
    );
    assert_eq!(
        finished_attach(&mut bench),
        Some(VideoProbeCommandOutcome::AttachCancelled)
    );
    assert_eq!(
        bench.backend.diagnostics().viewfinder.expect("vf").video_probe.phase,
        VideoPathPhase::Disarmed
    );

    target.open.send(()).expect("замок открыт");
    let log = target
        .logs
        .recv_timeout(Duration::from_secs(20))
        .expect("цель достроена");
    wait_for(
        "служебный поток отпустил брошенную цель",
        || log.lock().expect("log").detached,
    );
    bench.finish();
}

#[test]
fn a_second_attach_while_one_is_in_flight_is_refused_and_the_first_still_completes() {
    let Some(mut bench) = armed_warm_bench(WARMUP_FRAMES + 20) else {
        return;
    };
    let (build, target) = gated_target(bench.backend.context().clone());
    assert_eq!(
        bench.backend.begin_encoder_attach_for_test(
            build,
            RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES)),
            Default::default()
        ),
        VideoProbeCommandOutcome::AttachInFlight
    );
    // Второе подключение настоящей командой: поверхность отпускается, первое не затронуто.
    let journal = Arc::new(Journal::default());
    let second = attach_encoder_command(
        &mut bench.backend,
        &journal,
        77,
        &spec_60(),
        RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES)),
    );
    assert_eq!(second, VideoProbeCommandOutcome::AlreadyAttached);

    target.open.send(()).expect("замок открыт");
    let mut outcome = None;
    for index in WARMUP_FRAMES..WARMUP_FRAMES + 20 {
        show(&mut bench, index);
        outcome = outcome.or_else(|| finished_attach(&mut bench));
    }
    assert_eq!(
        outcome,
        Some(VideoProbeCommandOutcome::Applied),
        "первое подключение дошло до конца"
    );
    assert_eq!(
        bench.backend.diagnostics().viewfinder.expect("vf").video_probe.phase,
        VideoPathPhase::Recording
    );
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES + 19)),
    );
    bench.finish();
}

#[test]
fn the_real_attach_command_builds_the_headless_swapchain_off_the_render_thread_and_reports_its_stages() {
    let Some(mut bench) = armed_warm_bench(WARMUP_FRAMES + 10) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    let command_started = Instant::now();
    let answer = bench
        .backend
        .apply_video_probe_command(VideoProbeCommand::AttachEncoder(
            render_loop::viewfinder::EncoderAttachRequest {
                surface: support::fake_surface(&journal, 5),
                expected: spec_60().encoder_format(),
                starts_at: RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES)),
                file_orientation: Default::default(),
            },
        ));
    assert_eq!(answer, VideoProbeCommandOutcome::AttachInFlight);
    assert!(command_started.elapsed() < MAX_RENDER_LAP, "команда ответила сразу");

    let mut outcome = None;
    for index in WARMUP_FRAMES..WARMUP_FRAMES + 10 {
        show(&mut bench, index);
        outcome = outcome.or_else(|| finished_attach(&mut bench));
    }
    assert_eq!(outcome, Some(VideoProbeCommandOutcome::Applied));
    let diagnostics = bench.backend.diagnostics();
    let encoder = diagnostics.video_path_timing.encoder;
    let attach = encoder.attach.expect("замер подключения настоящей командой");
    assert!(attach.build.swapchain_create > Duration::ZERO, "{attach:?}");
    assert!(
        attach.build.total >= attach.build.swapchain_create + attach.build.images_and_views,
        "стадии вложены в общее время: {:?}",
        attach.build
    );
    assert!(
        encoder.surface.is_some(),
        "факты поверхности кодера записаны при установке"
    );
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES + 9)),
    );
    bench.finish();
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}
