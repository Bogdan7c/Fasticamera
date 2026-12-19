//! Подставные данные для тестов отчёта и вердикта `video-budget`: запись с известными числами и худший случай.

use std::time::Duration;

use android_shell::encoder_experiment::EncoderExperiment;
use android_shell::encoder_operating_rate::EncoderOperatingRate;
use render_loop::config::LateLatchMode;
use render_loop::path_timing::{DurationStats, EncoderSurfaceFacts, VideoPathTiming};
use render_loop::viewfinder::{GpuWorkSuppression, SuppressibleGpuWork};

use super::video_budget_denoiser::{DenoiserCounters, DenoiserReading, DenoiserSnapshot, DenoiserWindow};
use super::video_budget_measurement::{ActionRecord, RecordingMeasurement};
use super::video_budget_report::ReportInput;
use super::video_budget_stabilizer::{StabilizerCounters, StabilizerSnapshot, StabilizerWindow};
use super::video_budget_three_a::{
    AndroidTotals, AutoExposureTotals, EngineTotals, StatisticsTotals, ThreeAReading, ThreeASnapshot, ThreeATotals,
    ThreeAWindow, WhiteEngineTotals, WhiteRenderTotals,
};
use super::video_render_integrity::{RecordingStartView, RenderRecordingIntegrity};
use super::video_ui_smoke_clips::{ClipRecord, expectation_of};
use super::video_ui_smoke_report::VideoUiStepRecord;
use super::video_ui_smoke_test_support::ui_4k60_sdr;
use crate::power_measurement::ThermalSnapshot;
use crate::video_budget_config::{BudgetAction, VideoBudgetPlan};

/// Сводка с заданными p95 и числом выборок; остальные перцентили выведены из p95.
pub fn stats(samples: u64, p95_us: u64) -> DurationStats {
    DurationStats {
        samples,
        mean: Duration::from_micros(p95_us * 6 / 10),
        p50: Duration::from_micros(p95_us * 7 / 10),
        p95: Duration::from_micros(p95_us),
        p99: Duration::from_micros(p95_us * 12 / 10),
        max: Duration::from_micros(p95_us * 2),
        overflow_samples: 1,
    }
}

/// Ролик плана `4K · 60 · SDR` (как после взведения пути в сценарии).
pub fn clip_4k60() -> ClipRecord {
    let ui = ui_4k60_sdr();
    ClipRecord {
        uri: "content://media/external/video/media/42".to_owned(),
        expect: expectation_of("video_budget_record", &ui.live, &ui.pill, None),
    }
}

/// Окно с известными числами: 3000 итераций и 3600 шагов за 60 с; GPU шага p95 6,5 мс, кадра экрана 2 мс.
pub fn timing_60s() -> VideoPathTiming {
    let mut timing = VideoPathTiming::default();
    timing.window.number = 4;
    timing.window.iterations = 3_000;
    timing.video_step_cpu.steps_submitted = 3_600;
    timing.video_step_gpu.step_total = stats(3_600, 6_500);
    timing.display_frame_gpu.frame_total = stats(3_000, 2_000);
    timing
}

/// Итог записи «чистой» минуты: потерь нет, подавления нет.
pub fn clean_measurement() -> RecordingMeasurement {
    let before = RenderRecordingIntegrity {
        frames_composed: 500,
        camera_lost_frames: 9,
        encoder_busy_frames: 4,
        ..RenderRecordingIntegrity::default()
    };
    // 3600 кадров по 60 к/с: от метки первого кадра до последнего 3599 периодов по 1/60 с.
    let first_frame_ns = 5_000_000_000_i64;
    let after = RenderRecordingIntegrity {
        recording_start: Some(RecordingStartView {
            requested_ns: first_frame_ns,
            effective_ns: first_frame_ns,
            gap_frames: 0,
            first_frame_sensor_ts_ns: Some(first_frame_ns),
            start_shift_ns: 0,
        }),
        frames_composed: 500 + 3_600,
        camera_lost_frames: 9,
        encoder_busy_frames: 4,
        last_submitted_pts_ns: Some(first_frame_ns + 3_599 * 1_000_000_000 / 60),
        ..RenderRecordingIntegrity::default()
    };
    RecordingMeasurement {
        integrity_before: before,
        integrity_after: after,
        stabilizer: known_stabilizer_window(),
        denoiser: known_denoiser_window(),
        three_a: known_three_a_window(),
        timing_at_stop: timing_60s(),
        gpu_work_suppression_at_stop: GpuWorkSuppression::NONE,
        suppression_confirmed: true,
        late_latch: LateLatchMode::Disabled,
        recorded_ms: 60_000,
        window_ms: 60_000,
        session_fps: Some(59.987),
        stream_fps: Some(60),
        actions: Vec::new(),
        warnings: Vec::new(),
    }
}

/// Стабилизатор активен; в окне набралось известное число кадров по каждой причине (после запуска счётчики не нулевые:
/// накопленное ДО записи в разность не попадает). Разности: до остановки 4/20/2/1/5, к сохранению файла 6/24/3/1/8.
pub fn known_stabilizer_window() -> StabilizerWindow {
    let snapshot = |boottime_ns: i64, counters: [u64; 5]| StabilizerSnapshot {
        boottime_ns: Some(boottime_ns),
        active: true,
        counters: StabilizerCounters {
            degraded_frames: counters[0],
            frames_at_bounds_limit: counters[1],
            frames_at_horizon_limit: counters[2],
            frames_without_vertical_reference: counters[3],
            frames_with_fallback_metadata: counters[4],
        },
    };
    StabilizerWindow {
        before: snapshot(5_000_000_000, [10, 100, 7, 0, 30]),
        at_stop: snapshot(65_000_000_000, [14, 120, 9, 1, 35]),
        after: snapshot(65_400_000_000, [16, 124, 10, 1, 38]),
    }
}

/// Показание работающего шумодава (`ChromaOnlyHalfRes3x3`, политика `Active`, проба плана зума есть) с заданными
/// счётчиками. Порядок: сложенные, перезапущенные, перенос сетки, движение недоступно, мягкие перевязки, сбросы GPU,
/// смены ключевого кадра, фолбэки сдвига, смены плана зума, разрешённые параметры.
pub fn denoiser_reading(counters: [u64; 10]) -> DenoiserReading {
    DenoiserReading {
        active: true,
        effective_mode: render_loop::config::ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
        zoom_plan_present: true,
        counters: DenoiserCounters {
            frames_folded: counters[0],
            frames_restarted: counters[1],
            frames_grid_carried: counters[2],
            frames_motion_unavailable: counters[3],
            soft_rebases: counters[4],
            gpu_fallback_resets: counters[5],
            keyframe_promotions: counters[6],
            translation_fallbacks: counters[7],
            zoom_plan_switches: Some(counters[8]),
            params_resolved: counters[9],
        },
        ..DenoiserReading::default()
    }
}

/// Шумодав работает; счётчики после запуска не нулевые (накопленное ДО записи в разность не попадает). Разности: до
/// остановки 50/4/2/1/3/1/2/1/1/10, к сохранению файла 60/5/2/2/4/1/2/1/2/12.
pub fn known_denoiser_window() -> DenoiserWindow {
    let snapshot =
        |boottime_ns: i64, counters: [u64; 10]| DenoiserSnapshot::at(denoiser_reading(counters), Some(boottime_ns));
    DenoiserWindow {
        before: snapshot(5_000_000_000, [1_000, 20, 5, 3, 7, 2, 4, 6, 1, 100]),
        at_stop: snapshot(65_000_000_000, [1_050, 24, 7, 4, 10, 3, 6, 7, 2, 110]),
        after: snapshot(65_400_000_000, [1_060, 25, 7, 5, 11, 3, 6, 7, 3, 112]),
    }
}

/// Автоматика 3A: наш AE и все источники живы, счётчики после запуска не нулевые. Разности: до остановки
/// принято 40, к сохранению файла 48; движок — 60 и 66 результатов; бэкенд — потерянных меток 0 и 1.
pub fn known_three_a_window() -> ThreeAWindow {
    let snapshot = |boottime_ns: i64, accepted: u64, results_observed: u64, lost_stamps: u64| {
        let mut reading = ThreeAReading::default();
        reading.totals.auto_exposure = Some(AutoExposureTotals {
            accepted,
            ..AutoExposureTotals::default()
        });
        reading.totals.statistics = Some(StatisticsTotals {
            requested: accepted * 4,
            skipped_by_period: accepted * 12,
        });
        reading.totals.engine.results_observed = results_observed;
        reading.totals.android.lost_exposure_stamps = lost_stamps;
        reading.state.metering_every_n_frames = Some(4);
        reading.render_max_age_ms = 250;
        ThreeASnapshot::at(reading, Some(boottime_ns))
    };
    ThreeAWindow {
        before: snapshot(5_000_000_000, 100, 1_000, 0),
        at_stop: snapshot(65_000_000_000, 140, 1_060, 0),
        after: snapshot(65_400_000_000, 148, 1_066, 1),
    }
}

/// Худший по размеру отчёта случай автоматики 3A: все счётчики всех групп — девятизначные, обе `Option`-группы на месте.
pub fn worst_three_a_window() -> ThreeAWindow {
    let snapshot = |boottime_ns: i64, value: u64| {
        let mut reading = ThreeAReading {
            totals: ThreeATotals {
                auto_exposure: Some(AutoExposureTotals::filled(value)),
                statistics: Some(StatisticsTotals::filled(value)),
                white_render: WhiteRenderTotals::filled(value),
                engine: EngineTotals::filled(value),
                white_engine: WhiteEngineTotals::filled(value),
                android: AndroidTotals::filled(value),
            },
            render_max_age_ms: 250,
            ..ThreeAReading::default()
        };
        reading.state.metering_every_n_frames = Some(15);
        ThreeASnapshot::at(reading, Some(boottime_ns))
    };
    ThreeAWindow {
        before: snapshot(599_999_999_999, 1),
        at_stop: snapshot(599_999_999_999, 500_000_000),
        after: snapshot(599_999_999_999, 999_999_999),
    }
}

pub fn passed_steps() -> Vec<VideoUiStepRecord> {
    vec![VideoUiStepRecord {
        name: "video_budget_record",
        passed: true,
        duration_ms: 63_000,
        detail: "запись 60000 мс по часам".to_owned(),
    }]
}

/// Вход отчёта по чистой записи и плану `plan`.
pub fn input_for(plan: VideoBudgetPlan, measurement: RecordingMeasurement) -> ReportInput {
    ReportInput {
        plan,
        measurement: Some(measurement),
        clip: Some(clip_4k60()),
        steps: passed_steps(),
        heat_start: None,
        heat_end: None,
        recorded_uris: vec![clip_4k60().uri],
        still_uris: Vec::new(),
        input_refusals: 0,
        encoder_operating_rate: EncoderOperatingRate::MatchesFrameRate,
        encoder_experiment: EncoderExperiment::default(),
        early_error: None,
    }
}

/// Длинная кириллическая причина (худший случай свободного текста).
pub fn long_text(label: &str) -> String {
    format!("{label}: {}", "отказ драйвера при записи прохода ".repeat(40))
}

/// Окно, в котором заполнено ВСЁ: каждая сводка, каждый счётчик, поверхность кодера.
pub fn full_timing() -> VideoPathTiming {
    let mut timing = timing_60s();
    let heavy = stats(3_600, 12_340);
    timing.loop_cpu.iteration = heavy;
    timing.loop_cpu.vsync_wait = heavy;
    timing.loop_cpu.video_steps = heavy;
    timing.loop_cpu.render_frame = heavy;
    timing.loop_cpu.advance_stills = heavy;
    timing.loop_cpu.publish = heavy;
    timing.loop_cpu.idle_wait_without_display = heavy;
    timing.loop_cpu.video_steps_without_display = heavy;
    timing.loop_cpu.vsync_wait_timeouts = 123_456;
    timing.loop_cpu.wake_reasons = render_loop::path_timing::WakeReasonCounts {
        display_ticks: 999_999,
        frame_arrivals: 999_999,
        gpu_completions: 999_999,
        timers: 999_999,
    };
    timing.loop_cpu.longest_iteration = render_loop::path_timing::LongestIterationTiming {
        total: std::time::Duration::from_millis(75),
        event_handling: std::time::Duration::from_millis(75),
        video_steps: std::time::Duration::from_millis(75),
        vsync_wait: std::time::Duration::from_millis(75),
        render_frame: std::time::Duration::from_millis(75),
        advance_stills: std::time::Duration::from_millis(75),
        publish: std::time::Duration::from_millis(75),
        iteration_number: 999_999,
    };
    timing.display_frame_cpu.frames_started = 3_600;
    timing.display_frame_cpu.frames_display_suppressed = 3_600;
    timing.display_frame_cpu.ticks_skipped_screen_busy = 3_600;
    timing.display_frame_cpu.ticks_skipped_previous_present_pending = 3_600;
    timing.display_frame_cpu.submit_to_present = heavy;
    timing.gpu_wake = render_loop::path_timing::GpuWakeMode::PollingWaiterNotStarted;
    timing.display_frame_cpu.slot_fence_wait = heavy;
    timing.display_frame_cpu.acquire_image = heavy;
    timing.display_frame_cpu.latch_wait = heavy;
    timing.display_frame_cpu.ui_plan = heavy;
    timing.display_frame_cpu.record = heavy;
    timing.display_frame_cpu.submit = heavy;
    timing.display_frame_cpu.queue_present = heavy;
    timing.display_frame_cpu.frame_total = heavy;
    timing.video_step_cpu.step = heavy;
    timing.video_step_cpu.queue_overflow_frames = 77;
    timing.encoder.acquire_taken = heavy;
    timing.encoder.acquire_no_free_image = heavy;
    timing.encoder.queue_present = heavy;
    timing.encoder.poll_still = heavy;
    timing.encoder.arrival_to_submit = heavy;
    timing.encoder.arrival_to_present = heavy;
    timing.encoder.surface = Some(EncoderSurfaceFacts {
        min_image_count: 3,
        max_image_count: 0,
        granted_image_count: 5,
        image_count_request: render_loop::config::EncoderImageCount::AtLeast { count: 5 },
        supports_color_attachment: true,
        supports_storage: true,
        supports_transfer_dst: true,
        supports_sampled: true,
        supported_usage_bits: 0x1FF,
        direct_write: render_loop::path_timing::EncoderDirectWriteFacts::Available,
    });
    // Подключение кодера: все стадии заполнены (худший случай по размеру строки результата).
    let attach_stage = Duration::from_millis(123_456);
    timing.encoder.attach = Some(render_loop::path_timing::EncoderAttachTiming {
        attach_number: 99,
        command_on_render_thread: attach_stage,
        job_start_delay: attach_stage,
        build: render_loop::path_timing::EncoderTargetBuildStages {
            surface_create: attach_stage,
            surface_query: attach_stage,
            swapchain_create: attach_stage,
            images_and_views: attach_stage,
            compositor: attach_stage,
            sync_objects: attach_stage,
            pip_compositor: attach_stage,
            total: attach_stage,
        },
        job_total: attach_stage,
        ready_to_install: attach_stage,
        install_on_render_thread: attach_stage,
        command_to_installed: attach_stage,
    });
    // Маршруты: прямые шаги и все причины пути через цепочку (худший случай по размеру строки результата).
    timing.encoder_routes.direct = 999_999;
    timing.encoder_routes.through_chain = [999_999; render_loop::path_timing::ThroughChainReason::COUNT];
    timing.switches.encoder_write = render_loop::config::EncoderWritePolicy::CopyWithStorageUsage;
    timing.switches.preview_scale = render_loop::config::PreviewScalePolicy::AlwaysHalf;
    timing.applied_preview = render_loop::path_timing::AppliedPreviewScale::Half;
    timing.video_step_gpu.denoise_align = heavy;
    timing.video_step_gpu.isp_warp = heavy;
    timing.video_step_gpu.encoder_compose = heavy;
    timing.display_frame_gpu.compose = heavy;
    timing.display_frame_gpu.ui = heavy;
    timing.distributions.steps_per_wake_thread_loop = [999_999; 5];
    timing.distributions.queued_frames_at_wake = [999_999; 4];
    timing.distributions.frame_wait_at_step_start = heavy;
    timing.switches.initial_gpu_work_suppression = GpuWorkSuppression::NONE
        .suppressing(SuppressibleGpuWork::ColorScopes)
        .suppressing(SuppressibleGpuWork::UiOverlayDrawing)
        .suppressing(SuppressibleGpuWork::ViewfinderDenoise)
        .suppressing(SuppressibleGpuWork::ScreenPresentation);
    timing
}

/// Худший случай записи: все счётчики потерь ненулевые и огромные, все действия, длинные тексты.
pub fn worst_measurement() -> RecordingMeasurement {
    let huge = |scale: u64| RenderRecordingIntegrity {
        frames_composed: 1_000_000_000 * scale,
        camera_lost_frames: 999_999_999 * scale,
        encoder_busy_frames: 999_999_999 * scale,
        encoder_busy_duplicate_frames: 999_999_999 * scale,
        encoder_error_frames: 999_999_999 * scale,
        render_not_live_frames: 999_999_999 * scale,
        stop_tail_timeouts: 999_999_999 * scale,
        steps_waited_for_encoder_image: 999_999_999 * scale,
        source_unavailable_frames: 999_999_999 * scale,
        before_start_frames: 999_999_999 * scale,
        lookahead_frames_discarded: 999_999_999 * scale,
        video_clock_failures: 999_999_999 * scale,
        step_submit_failures: 999_999_999 * scale,
        step_rings_leaked: 999_999_999 * scale,
        front_duplicate_collided: 999_999_999 * scale,
        front_duplicate_unwritten: 999_999_999 * scale,
        hidden_frame_fillers: 999_999_999 * scale,
        hidden_frames_unfilled: 999_999_999 * scale,
        encoders_lost: 999_999_999 * scale,
        front_doubled_frames: 999_999_999 * scale,
        held_transition_frames: 999_999_999 * scale,
        last_submitted_pts_ns: Some(999_999_999_999_999 * i64::try_from(scale).expect("масштаб")),
        recording_start: Some(RecordingStartView {
            requested_ns: 999_999_999_999,
            effective_ns: 999_999_999_999,
            gap_frames: 999_999_999,
            first_frame_sensor_ts_ns: Some(999_999_999_999),
            start_shift_ns: 999_999_999,
        }),
        ..RenderRecordingIntegrity::default()
    };
    let actions = [
        BudgetAction::PauseResume,
        BudgetAction::Still,
        BudgetAction::Zoom,
        BudgetAction::FlipFront,
        BudgetAction::LensTap,
        BudgetAction::LensPinch,
        BudgetAction::MeteringTap,
        BudgetAction::LockHold,
        BudgetAction::LockRelease,
        BudgetAction::EvShift,
        BudgetAction::EvReset,
        BudgetAction::ManualExposure,
        BudgetAction::AutoExposure,
        BudgetAction::WhitePhone,
        BudgetAction::WhiteAuto,
        BudgetAction::WhiteManual,
    ]
    .into_iter()
    .map(|action| ActionRecord {
        action,
        started_at_ms: 599_999,
        took_ms: 599_999,
        // Успешное действие пишет короткую фиксированную фразу шага (до ~60 символов); длинный свободный текст
        // (причина драйвера) в записи действия — исключение, поэтому в худшем случае он один, у переворота камеры.
        detail: if action == BudgetAction::FlipFront {
            long_text("действие")
        } else {
            "движок держит ручные выдержку и ISO".to_owned()
        },
    })
    .collect();
    RecordingMeasurement {
        integrity_before: huge(1),
        integrity_after: huge(3),
        stabilizer: known_stabilizer_window(),
        denoiser: known_denoiser_window(),
        three_a: worst_three_a_window(),
        timing_at_stop: full_timing(),
        gpu_work_suppression_at_stop: GpuWorkSuppression::NONE
            .suppressing(SuppressibleGpuWork::ColorScopes)
            .suppressing(SuppressibleGpuWork::UiOverlayDrawing)
            .suppressing(SuppressibleGpuWork::ViewfinderDenoise)
            .suppressing(SuppressibleGpuWork::ScreenPresentation),
        suppression_confirmed: false,
        late_latch: LateLatchMode::BeforeCameraPoll,
        recorded_ms: 600_000,
        window_ms: 599_999,
        session_fps: Some(59.987),
        stream_fps: Some(60),
        actions,
        warnings: vec![long_text("предупреждение"), long_text("ещё одно")],
    }
}

/// Тепло с длинной причиной ошибки (худший случай).
pub fn worst_heat() -> ThermalSnapshot {
    ThermalSnapshot {
        status: None,
        headroom: Some(0.987_654),
        error: Some(long_text("тепло")),
    }
}
