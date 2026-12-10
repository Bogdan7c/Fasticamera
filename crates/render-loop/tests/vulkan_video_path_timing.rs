//! Измеритель видеопути (сессия video 11a) на настоящем `VulkanDisplayBackend` (RADV, headless) и переключатели A/B:
//! * шаги видео наполняют сводки CPU шага, кодера (acquire «взяли»/«свободной нет» раздельно, `queue_present`,
//!   «от прихода кадра до кодера») и GPU стадий (шумодав и выравнивание, ISP и варп, запись в кодер, шаг целиком), а
//!   сумма стадий не превышает шаг;
//! * команда нового окна обнуляет всё накопленное на живом бэкенде;
//! * переключатель «ждать картинку кодера» меняет исход: одно и то же занятое окно кодера кадр либо переживает, либо
//!   теряет; применённые значения видны в статусе бэкенда;
//! * подавление показа экрана со старта: шаги видео кормят кодер, экран не рисуется ни одного кадра;
//! * число картинок кодера из конфига доходит до поверхности, факты поверхности видны в статусе.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;
use std::time::Duration;

use render_loop::backend::{DisplayBackend, FrameLatchPlan, FrameTiming, PresentOutcome};
use render_loop::config::LateLatchMode;
use render_loop::config::{
    DisplayColorConfig, EncoderImageCount, EncoderImageWait, EncoderPresentTiming, RenderLoopConfig, StepBudgetPolicy,
    VideoPathAbConfig, ViewfinderConfig, WhiteBalanceConfig,
};
use render_loop::path_timing::VideoPathTiming;
use render_loop::thread::{MonotonicTimer, SystemMonotonicTimer};
use render_loop::viewfinder::{
    GpuWorkSuppression, RecordBoundary, SuppressibleGpuWork, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeCommandOutcome, VideoProbeTargetExtent,
};
use support::Journal;
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, arm, arm_and_attach_sink, arm_spec, attach_encoder_command, stop_and_disarm};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
/// Пауза между пробуждениями стенда: GPU успевает закончить шаги (на телефоне пробуждения — каждый vsync).
const WAKE_SPACING: Duration = Duration::from_millis(2);

fn bench_config_with(video_path_ab: VideoPathAbConfig) -> RenderLoopConfig {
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
        video_path_ab,
        ..RenderLoopConfig::default()
    }
}

/// Единый видео-ISP: именно он пишет метки GPU стадий шага (прежний апскейл видоискателя их не пишет).
fn unified_spec() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

/// Кадр за кадром: предложить кадр камеры и разбудить бэкенд тиком показа (шаги видео идут в нём же).
fn feed_frames(
    bench: &mut ViewfinderBench,
    frames: std::ops::Range<usize>,
    frame_index: &mut u64,
) -> Vec<PresentOutcome> {
    let mut outcomes = Vec::new();
    for index in frames {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        outcomes.push(bench.backend.render_and_present(timing(*frame_index)));
        *frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    outcomes
}

/// Тики без новых кадров: дописываются шаги в полёте, собираются их метки GPU.
fn settle(bench: &mut ViewfinderBench, frame_index: &mut u64) {
    for _ in 0..6 {
        let _ = bench.backend.render_and_present(timing(*frame_index));
        *frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
}

fn timing_of(bench: &mut ViewfinderBench) -> VideoPathTiming {
    let diagnostics = bench.backend.diagnostics();
    let backend = diagnostics.video_path_timing;
    VideoPathTiming::from_parts(Default::default(), Default::default(), backend)
}

#[test]
fn video_steps_fill_cpu_encoder_and_gpu_stage_summaries_and_the_stages_add_up_to_the_step() {
    const FRAMES: usize = 20;
    let Some(mut bench) =
        ViewfinderBench::start(&bench_config_with(VideoPathAbConfig::default()), neutral_gray(), FRAMES)
    else {
        return;
    };
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        unified_spec(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    feed_frames(&mut bench, 0..FRAMES, &mut frame_index);
    settle(&mut bench, &mut frame_index);

    let measured = timing_of(&mut bench);
    let frames = FRAMES as u64;
    // CPU шага: каждый кадр — один принятый шаг, и каждый измерен.
    assert_eq!(measured.video_step_cpu.steps_submitted, frames);
    assert_eq!(measured.video_step_cpu.step.samples, frames);
    assert!(measured.video_step_cpu.step.max > Duration::ZERO);
    // Кодер: каждый кадр взял картинку (свободных всегда хватало) и был показан кодеру.
    assert_eq!(measured.encoder.acquire_taken.samples, frames);
    assert_eq!(measured.encoder.acquire_no_free_image.samples, 0);
    assert_eq!(measured.encoder.queue_present.samples, frames);
    assert_eq!(
        log.lock().expect("log").presented.len(),
        FRAMES,
        "кодер получил все кадры"
    );
    // От прихода кадра: шаг (постановка) раньше показа, поэтому максимум показа не меньше максимума постановки.
    assert_eq!(measured.encoder.arrival_to_submit.samples, frames);
    assert_eq!(measured.encoder.arrival_to_present.samples, frames);
    assert!(
        measured.encoder.arrival_to_present.max >= measured.encoder.arrival_to_submit.max,
        "показ кодеру не бывает раньше постановки шага: {:?} < {:?}",
        measured.encoder.arrival_to_present.max,
        measured.encoder.arrival_to_submit.max
    );
    // Возраст кадра на старте шага измерен для каждого кадра; очередь на входе измерена на каждом пробуждении.
    assert_eq!(measured.distributions.frame_wait_at_step_start.samples, frames);
    let wakes_in_distribution: u64 = measured.distributions.queued_frames_at_wake.iter().sum();
    assert!(
        wakes_in_distribution >= frames,
        "пробуждений не меньше кадров: {wakes_in_distribution}"
    );
    // Шаги считаются по месту вызова: стенд будит бэкенд только тиком показа, поэтому «поток» пуст, а «в кадре» несёт
    // все шаги; при пределе в оборот кольца корзины «4 и больше» пусты.
    assert_eq!(measured.distributions.steps_per_wake_thread_loop, [0; 5]);
    let in_frame = measured.distributions.steps_per_wake_in_display_frame;
    assert_eq!(
        in_frame[4], 0,
        "больше оборота кольца за пробуждение не было: {in_frame:?}"
    );
    let steps_by_bins: u64 = in_frame
        .iter()
        .enumerate()
        .map(|(steps, wakes)| steps as u64 * wakes)
        .sum();
    assert_eq!(
        steps_by_bins, frames,
        "шаги по корзинам сходятся с числом кадров: {in_frame:?}"
    );

    // Кадр экрана: каждый тик дошёл до кадра, у каждого измерены ожидание слота и acquire отдельно.
    assert!(measured.display_frame_cpu.frames_started >= frames);
    assert!(measured.display_frame_cpu.slot_fence_wait.samples >= frames);
    assert!(measured.display_frame_cpu.acquire_image.samples >= frames);
    assert!(measured.display_frame_cpu.frame_total.samples >= frames);
    assert!(
        measured.display_frame_cpu.submit.samples >= frames,
        "сабмит кадра экрана измерен"
    );
    assert!(measured.display_frame_cpu.queue_present.samples >= frames);

    // GPU стадий: метки собираются после fence слота, в конце хвост в полёте не обязан успеть.
    let gpu = measured.video_step_gpu;
    assert!(
        gpu.step_total.samples >= frames - 3 && gpu.step_total.samples <= frames,
        "образцов GPU шага: {}",
        gpu.step_total.samples
    );
    for (name, stage) in [
        ("denoise_align", gpu.denoise_align),
        ("isp_warp", gpu.isp_warp),
        ("encoder_compose", gpu.encoder_compose),
        ("step_total", gpu.step_total),
    ] {
        assert_eq!(
            stage.samples, gpu.step_total.samples,
            "{name}: образцов столько же, сколько шагов"
        );
        assert!(stage.max > Duration::ZERO, "{name}: время стадии > 0: {stage:?}");
    }
    // Отрезки стыкуются: сумма средних трёх стадий равна среднему шагу (с запасом на округление корзин не нужно —
    // среднее считается точно), и ни одна стадия не длиннее шага целиком.
    let stages_sum = gpu.denoise_align.mean + gpu.isp_warp.mean + gpu.encoder_compose.mean;
    let tolerance = Duration::from_micros(5);
    assert!(
        stages_sum <= gpu.step_total.mean + tolerance && gpu.step_total.mean <= stages_sum + tolerance,
        "сумма стадий {stages_sum:?} != шаг {:?}",
        gpu.step_total.mean
    );
    assert!(gpu.isp_warp.max <= gpu.step_total.max && gpu.denoise_align.max <= gpu.step_total.max);

    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
}

#[test]
fn a_new_window_forgets_every_old_sample_on_a_live_backend_and_counts_only_new_steps() {
    const OLD: usize = 8;
    const NEW: usize = 5;
    let Some(mut bench) = ViewfinderBench::start(
        &bench_config_with(VideoPathAbConfig::default()),
        neutral_gray(),
        OLD + NEW,
    ) else {
        return;
    };
    let (sink, _log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        unified_spec(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    feed_frames(&mut bench, 0..OLD, &mut frame_index);
    settle(&mut bench, &mut frame_index);
    let old = timing_of(&mut bench);
    assert_eq!(old.video_step_cpu.steps_submitted, OLD as u64);

    bench.backend.start_measurement_window();
    let cleared = timing_of(&mut bench);
    assert_eq!(cleared.video_step_cpu.step.samples, 0);
    assert_eq!(cleared.video_step_cpu.steps_submitted, 0);
    assert_eq!(cleared.encoder.queue_present.samples, 0);
    assert_eq!(cleared.video_step_gpu.step_total.samples, 0);
    assert_eq!(cleared.display_frame_cpu.frame_total.samples, 0);
    assert_eq!(cleared.distributions.frame_wait_at_step_start.samples, 0);
    assert_eq!(
        cleared.switches, old.switches,
        "применённые переключатели окном не сбрасываются"
    );

    feed_frames(&mut bench, OLD..OLD + NEW, &mut frame_index);
    settle(&mut bench, &mut frame_index);
    let fresh = timing_of(&mut bench);
    assert_eq!(
        fresh.video_step_cpu.steps_submitted, NEW as u64,
        "в новом окне только новые шаги"
    );
    assert_eq!(fresh.video_step_cpu.step.samples, NEW as u64);
    assert_eq!(fresh.encoder.arrival_to_present.samples, NEW as u64);

    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(OLD + NEW - 1)),
    );
    bench.finish();
}

#[test]
fn encoder_acquire_outcomes_are_counted_apart_for_taken_and_no_free_image() {
    const FRAMES: usize = 8;
    let Some(mut bench) =
        ViewfinderBench::start(&bench_config_with(VideoPathAbConfig::default()), neutral_gray(), FRAMES)
    else {
        return;
    };
    // Кадр 1: резерв (2-й acquire), повтор после ожидания (3-й) и acquire копии (4-й) заняты: кадр потерян.
    let (sink, _log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, vec![2, 3, 4]);
    arm_and_attach_sink(
        &mut bench.backend,
        unified_spec(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    feed_frames(&mut bench, 0..FRAMES, &mut frame_index);
    settle(&mut bench, &mut frame_index);

    let measured = timing_of(&mut bench);
    assert_eq!(
        measured.encoder.acquire_no_free_image.samples, 3,
        "три ответа «свободной нет»"
    );
    assert_eq!(
        measured.encoder.acquire_taken.samples,
        (FRAMES - 1) as u64,
        "остальные семь кадров взяли картинку"
    );
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
}

/// Одно занятое окно кодера на двух подряд acquire (резерв и копия кадра 1).
fn two_busy_acquires(ab: VideoPathAbConfig) -> (u64, u64, VideoPathTiming) {
    const FRAMES: usize = 8;
    let Some(mut bench) = ViewfinderBench::start(&bench_config_with(ab), neutral_gray(), FRAMES) else {
        return (u64::MAX, u64::MAX, VideoPathTiming::default());
    };
    let (sink, _log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, vec![2, 3]);
    arm_and_attach_sink(
        &mut bench.backend,
        unified_spec(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    feed_frames(&mut bench, 0..FRAMES, &mut frame_index);
    settle(&mut bench, &mut frame_index);
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    let measured = timing_of(&mut bench);
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
    (probe.drops_encoder_busy, probe.steps_waited_for_encoder_image, measured)
}

#[test]
fn the_encoder_image_wait_switch_decides_whether_a_short_busy_window_loses_the_frame() {
    // Продукт: шаг ждёт одно пробуждение, второй acquire после ожидания проходит — кадр жив.
    let (lost_default, waited_default, default_timing) = two_busy_acquires(VideoPathAbConfig::default());
    if lost_default == u64::MAX {
        return;
    }
    assert_eq!((lost_default, waited_default), (0, 1), "ожидание спасает кадр");
    assert_eq!(
        default_timing.switches.encoder_image_wait,
        EncoderImageWait::WaitOneWake
    );

    // Без ожидания те же два занятых acquire подряд теряют кадр (резерв и копия), а шаг не ждёт.
    let no_wait = VideoPathAbConfig {
        encoder_image_wait: EncoderImageWait::NoWait,
        ..VideoPathAbConfig::default()
    };
    let (lost_no_wait, waited_no_wait, no_wait_timing) = two_busy_acquires(no_wait);
    assert_eq!(
        (lost_no_wait, waited_no_wait),
        (1, 0),
        "без ожидания кадр потерян и шаг не ждал"
    );
    assert_eq!(
        no_wait_timing.switches.encoder_image_wait,
        EncoderImageWait::NoWait,
        "применённое значение видно в статусе"
    );
}

#[test]
fn every_present_timing_and_step_budget_switch_still_delivers_every_frame_and_is_visible_in_the_status() {
    const FRAMES: usize = 12;
    for (present, budget) in [
        (
            EncoderPresentTiming::ImmediatelyAfterSubmit,
            StepBudgetPolicy::OneRingTurnPerWake,
        ),
        (EncoderPresentTiming::AfterStepDone, StepBudgetPolicy::Unlimited),
    ] {
        let ab = VideoPathAbConfig {
            encoder_present: present,
            step_budget: budget,
            ..VideoPathAbConfig::default()
        };
        let Some(mut bench) = ViewfinderBench::start(&bench_config_with(ab), neutral_gray(), FRAMES) else {
            return;
        };
        let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
        arm_and_attach_sink(
            &mut bench.backend,
            unified_spec(),
            Box::new(sink),
            RecordBoundary::from_nanos(frame_timestamp(0)),
        );
        let mut frame_index = 0_u64;
        feed_frames(&mut bench, 0..FRAMES, &mut frame_index);
        settle(&mut bench, &mut frame_index);
        let measured = timing_of(&mut bench);
        assert_eq!(
            log.lock().expect("log").presented.len(),
            FRAMES,
            "{present:?}/{budget:?}: кодер получил всё"
        );
        assert_eq!(measured.encoder.queue_present.samples, FRAMES as u64);
        assert_eq!(measured.switches.encoder_present, present);
        assert_eq!(measured.switches.step_budget, budget);
        stop_and_disarm(
            &mut bench.backend,
            RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
        );
        bench.finish();
    }
}

#[test]
fn suppressed_screen_presentation_feeds_the_encoder_but_draws_and_presents_no_screen_frame() {
    const FRAMES: usize = 10;
    let ab = VideoPathAbConfig {
        initial_gpu_work_suppression: vec![SuppressibleGpuWork::ScreenPresentation],
        ..VideoPathAbConfig::default()
    };
    let Some(mut bench) = ViewfinderBench::start(&bench_config_with(ab), neutral_gray(), FRAMES) else {
        return;
    };
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        unified_spec(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    let outcomes = feed_frames(&mut bench, 0..FRAMES, &mut frame_index);
    settle(&mut bench, &mut frame_index);

    assert!(
        outcomes
            .iter()
            .all(|outcome| *outcome == PresentOutcome::DisplaySuppressed),
        "ни один тик не нарисован и не показан: {outcomes:?}"
    );
    assert_eq!(
        log.lock().expect("log").presented.len(),
        FRAMES,
        "кодер при этом получил каждый кадр камеры"
    );
    let diagnostics = bench.backend.diagnostics();
    let measured = diagnostics.video_path_timing;
    assert_eq!(measured.video_step_cpu.steps_submitted, FRAMES as u64);
    assert!(measured.display_frame_cpu.frames_display_suppressed >= FRAMES as u64);
    assert_eq!(
        measured.display_frame_cpu.frames_display_suppressed, measured.display_frame_cpu.frames_started,
        "каждый тик кадра подавлен"
    );
    assert_eq!(
        measured.display_frame_cpu.slot_fence_wait.samples, 0,
        "acquire экрана не звался"
    );
    assert_eq!(measured.display_frame_cpu.acquire_image.samples, 0);
    assert_eq!(
        measured.display_frame_cpu.submit.samples, 0,
        "сабмита кадра экрана не было"
    );
    assert_eq!(
        measured.display_frame_cpu.queue_present.samples, 0,
        "показа на экран не было"
    );
    let camera = diagnostics.camera.expect("камера");
    assert_eq!(
        camera.camera_frames_presented, 0,
        "на экран не показано ни одного кадра камеры"
    );
    // Маска видна в статусе (и как действующая, и как начальная из конфига).
    let mask = diagnostics.viewfinder.expect("vf").gpu_work_suppression;
    assert!(mask.suppresses(SuppressibleGpuWork::ScreenPresentation), "{mask:?}");
    assert!(
        measured
            .switches
            .initial_gpu_work_suppression
            .suppresses(SuppressibleGpuWork::ScreenPresentation)
    );

    // Снятие подавления командой возвращает экран: следующий тик рисуется и показывается.
    assert!(matches!(
        bench
            .backend
            .apply_viewfinder_command(render_loop::viewfinder::ViewfinderCommand::SuppressGpuWork(
                GpuWorkSuppression::NONE
            )),
        render_loop::viewfinder::ViewfinderCommandOutcome::Applied
    ));
    let after = bench.backend.render_and_present(timing(frame_index));
    assert_eq!(after, PresentOutcome::Presented);

    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
}

#[test]
fn the_encoder_image_count_request_reaches_the_real_surface_and_its_facts_land_in_the_status() {
    let wanted = EncoderImageCount::AtLeast { count: 7 };
    let ab = VideoPathAbConfig {
        encoder_image_count: wanted,
        ..VideoPathAbConfig::default()
    };
    let Some(mut bench) = ViewfinderBench::start(&bench_config_with(ab), neutral_gray(), 4) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    let spec = unified_spec();
    arm(&mut bench.backend, spec);
    let attach = attach_encoder_command(
        &mut bench.backend,
        &journal,
        2,
        &spec,
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    assert_eq!(attach, VideoProbeCommandOutcome::Applied);

    let facts = timing_of(&mut bench)
        .encoder
        .surface
        .expect("факты поверхности кодера записаны при подключении");
    assert_eq!(
        facts.image_count_request, wanted,
        "запрос из конфига дошёл до поверхности"
    );
    assert!(
        facts.supports_color_attachment,
        "без COLOR_ATTACHMENT кодер не подключился бы"
    );
    // Выдано ровно запрошенное в границах поверхности (`max = 0` — верхней границы нет).
    let upper = if facts.max_image_count == 0 {
        u32::MAX
    } else {
        facts.max_image_count
    };
    assert_eq!(
        facts.granted_image_count,
        7_u32.max(facts.min_image_count).min(upper),
        "{facts:?}"
    );
    assert_ne!(facts.supported_usage_bits, 0);

    stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(3)));
    bench.finish();
}

/// Кадр показа с планом позднего захвата «через `ahead` от сейчас» и заданным режимом.
fn timing_with_latch(frame_index: u64, mode: LateLatchMode, ahead: Duration) -> FrameTiming {
    let now = SystemMonotonicTimer.now().expect("часы");
    let mut frame = timing(frame_index);
    frame.target.latch = FrameLatchPlan {
        latch_at: shell_contract::clock::MonotonicNanos::from_nanos(
            now.as_nanos() + i64::try_from(ahead.as_nanos()).expect("ns"),
        ),
        spin_window: Duration::ZERO,
        max_wait: Duration::from_millis(50),
        mode,
    };
    frame
}

/// Гоняет взведённое видео и тики показа с планом позднего захвата; отдаёт сводку после `FRAMES` кадров.
fn armed_video_with_latch(mode: LateLatchMode) -> Option<(VideoPathTiming, usize)> {
    const FRAMES: usize = 6;
    let mut bench = ViewfinderBench::start(&bench_config_with(VideoPathAbConfig::default()), neutral_gray(), FRAMES)?;
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        unified_spec(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    for index in 0..FRAMES {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        let outcome = bench
            .backend
            .render_and_present(timing_with_latch(index as u64, mode, Duration::from_millis(8)));
        assert_eq!(outcome, PresentOutcome::Presented);
        std::thread::sleep(WAKE_SPACING);
    }
    let mut frame_index = FRAMES as u64;
    settle(&mut bench, &mut frame_index);
    let measured = timing_of(&mut bench);
    let delivered = log.lock().expect("log").presented.len();
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
    Some((measured, delivered))
}

#[test]
fn disabled_late_latch_means_no_latch_wait_in_armed_video_while_the_enabled_one_waits() {
    let Some((enabled, enabled_delivered)) = armed_video_with_latch(LateLatchMode::BeforeCameraPoll) else {
        return;
    };
    let Some((disabled, disabled_delivered)) = armed_video_with_latch(LateLatchMode::Disabled) else {
        return;
    };
    // Включённый захват ждёт ~8 мс до `latch_at` на каждом кадре с предложенным кадром камеры, и это видно в сводке
    // (холостые тики установки не в счёт: у них план без ожидания).
    assert_eq!(enabled.display_frame_cpu.latch_wait.samples, 6);
    assert!(
        enabled.display_frame_cpu.latch_wait.p50 >= Duration::from_millis(3),
        "включённый захват ждёт: {:?}",
        enabled.display_frame_cpu.latch_wait
    );
    // Выключенный не ждёт вовсе, и это не мешает кормить кодер.
    assert_eq!(
        disabled.display_frame_cpu.latch_wait.samples, 0,
        "{:?}",
        disabled.display_frame_cpu.latch_wait
    );
    assert_eq!(
        (enabled_delivered, disabled_delivered),
        (6, 6),
        "кодер получает кадры в обоих режимах"
    );
}
