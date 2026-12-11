//! Тесты раздела `timing`: единицы, округление, пропуск пустого и полнота списка подавляемых работ.

use serde_json::json;

use super::*;
use render_loop::config::DisplayPresentTiming;

fn stats(samples: u64, mean_us: u64, p50_us: u64, p95_us: u64, p99_us: u64, max_us: u64) -> DurationStats {
    DurationStats {
        samples,
        mean: Duration::from_micros(mean_us),
        p50: Duration::from_micros(p50_us),
        p95: Duration::from_micros(p95_us),
        p99: Duration::from_micros(p99_us),
        max: Duration::from_micros(max_us),
        overflow_samples: 0,
    }
}

#[test]
fn stage_stats_become_milliseconds_rounded_to_hundredths() {
    let report = StatsMs::of(&stats(3_600, 4_123, 4_000, 6_789, 8_001, 12_344)).expect("есть выборки");

    assert_eq!(
        report,
        StatsMs {
            samples: 3_600,
            mean_ms: 4.12,
            p50_ms: 4.0,
            p95_ms: 6.79,
            p99_ms: 8.0,
            max_ms: 12.34,
            overflow_samples: 0,
        }
    );
}

#[test]
fn a_stage_without_samples_is_not_reported_at_all() {
    assert_eq!(StatsMs::of(&DurationStats::default()), None);
}

#[test]
fn the_report_carries_the_numbers_of_the_window_and_leaves_out_everything_that_is_zero() {
    let mut timing = VideoPathTiming::default();
    timing.window.number = 7;
    timing.window.iterations = 3_000;
    timing.video_step_gpu.step_total = stats(3_000, 5_000, 4_900, 6_500, 7_000, 9_000);
    timing.video_step_cpu.steps_submitted = 3_000;
    timing.video_step_cpu.queue_overflow_frames = 2;
    timing.distributions.steps_per_wake_thread_loop = [10, 2_900, 90, 0, 0];

    let json = serde_json::to_value(TimingReport::of(&timing)).expect("json");

    assert_eq!(json["window_number"], 7);
    assert_eq!(json["window_iterations"], 3_000);
    assert_eq!(json["video_step_gpu"]["step_total"]["p95_ms"], 6.5);
    assert_eq!(json["video_step_gpu"]["step_total"]["samples"], 3_000);
    assert_eq!(json["video_step_cpu"]["steps_submitted"], 3_000);
    assert_eq!(json["video_step_cpu"]["queue_overflow_frames"], 2);
    assert_eq!(
        json["distributions"]["steps_per_wake_thread_loop"],
        json!([10, 2_900, 90, 0, 0])
    );
    // Стадии без выборок и секции без данных не пишутся: ни цифр-нулей, ни пустых объектов.
    assert!(json["video_step_gpu"].get("isp_warp").is_none(), "{json}");
    assert!(json.get("loop_cpu").is_none(), "{json}");
    assert!(json.get("display_frame_gpu").is_none(), "{json}");
    assert!(json.get("encoder").is_none(), "{json}");
    assert!(json["distributions"].get("queued_frames_at_wake").is_none(), "{json}");
    // Переключатели пишутся всегда: по ним видно, ЧТО измеряли. Снятые переключатели (ожидание картинки кодера,
    // бюджет шага, момент показа кодеру) в отчёте больше не появляются.
    assert!(json["switches"].get("encoder_image_wait").is_none(), "{json}");
    assert!(json["switches"].get("step_budget").is_none(), "{json}");
    assert!(json["switches"].get("encoder_present").is_none(), "{json}");
    assert!(
        !json["switches"]["encoder_image_count"].is_null(),
        "оставшиеся переключатели пишутся: {json}"
    );
    assert!(!json["switches"]["encoder_write"].is_null(), "{json}");
}

#[test]
fn the_applied_mask_is_listed_by_the_names_of_the_config() {
    let mask = GpuWorkSuppression::NONE
        .suppressing(SuppressibleGpuWork::UiOverlayDrawing)
        .suppressing(SuppressibleGpuWork::ScreenPresentation);

    assert_eq!(
        suppressed_work(mask),
        [
            SuppressibleGpuWork::UiOverlayDrawing,
            SuppressibleGpuWork::ScreenPresentation
        ]
    );
    assert!(suppressed_work(GpuWorkSuppression::NONE).is_empty());
}

#[test]
fn the_list_of_suppressible_work_covers_every_work_so_none_is_silently_missing_from_reports() {
    let everything = ALL_SUPPRESSIBLE_WORK
        .into_iter()
        .fold(GpuWorkSuppression::NONE, GpuWorkSuppression::suppressing);

    // Если в render-loop появится пятая работа, `Hash`-набор в маске будет шире списка, а раскрытие маски ниже
    // перестанет совпадать с именами из `serde`: проверяем, что имена уникальны и все четыре на месте.
    let names: Vec<String> = suppressed_work(everything)
        .into_iter()
        .map(|work| {
            serde_json::to_value(work)
                .expect("json")
                .as_str()
                .expect("строка")
                .to_owned()
        })
        .collect();
    assert_eq!(
        names,
        [
            "color_scopes",
            "ui_overlay_drawing",
            "viewfinder_denoise",
            "screen_presentation"
        ]
    );
}

#[test]
fn the_report_names_the_direct_route_and_each_nonzero_reason_and_hides_the_zero_ones() {
    let mut timing = VideoPathTiming::default();
    timing.encoder_routes.direct = 3_500;
    timing.encoder_routes.through_chain[ThroughChainReason::NoFileFrame.index()] = 12;
    timing.encoder_routes.through_chain[ThroughChainReason::NoReservedImage.index()] = 4;
    timing.switches.encoder_write = EncoderWritePolicy::Direct;
    timing.switches.preview_scale = render_loop::config::PreviewScalePolicy::FitScreen;
    timing.applied_preview = render_loop::path_timing::AppliedPreviewScale::Half;

    let json = serde_json::to_value(TimingReport::of(&timing)).expect("json");

    assert_eq!(json["encoder_routes"]["direct"], 3_500);
    assert_eq!(
        json["encoder_routes"]["through_chain"],
        json!({"no_file_frame": 12, "no_reserved_image": 4}),
        "только ненулевые причины, под своими именами"
    );
    assert_eq!(json["switches"]["encoder_write"], "direct");
    assert_eq!(json["switches"]["preview_scale"], "fit_screen", "политика из конфига");
    assert_eq!(
        json["switches"]["applied_preview"], "half",
        "что выбрала цепочка на этом экране"
    );
}

#[test]
fn a_window_without_any_step_has_no_routes_section_and_the_surface_facts_carry_the_direct_write_verdict() {
    let json = serde_json::to_value(TimingReport::of(&VideoPathTiming::default())).expect("json");
    assert!(json.get("encoder_routes").is_none(), "{json}");

    let mut timing = VideoPathTiming::default();
    timing.encoder.surface = Some(EncoderSurfaceFacts {
        min_image_count: 3,
        max_image_count: 8,
        granted_image_count: 5,
        image_count_request: EncoderImageCount::AtLeast { count: 5 },
        supports_color_attachment: true,
        supports_storage: false,
        supports_transfer_dst: false,
        supports_sampled: false,
        supported_usage_bits: 0x10,
        direct_write: render_loop::path_timing::EncoderDirectWriteFacts::Unavailable(
            render_loop::path_timing::EncoderDirectWriteBlocker::SurfaceLacksStorageUsage,
        ),
    });
    let json = serde_json::to_value(TimingReport::of(&timing)).expect("json");
    assert_eq!(
        json["encoder"]["surface"]["direct_write"], "blocked_surface_lacks_storage_usage",
        "отчёт называет причину, по которой прямой записи нет"
    );
}

#[test]
fn the_screen_present_switch_the_gpu_wake_mode_and_the_new_counters_reach_the_report() {
    let mut timing = VideoPathTiming::default();
    timing.switches.display_present = DisplayPresentTiming::ImmediatelyAfterSubmit;
    timing.gpu_wake = render_loop::path_timing::GpuWakeMode::PollingWaiterStopped;
    timing.loop_cpu.wake_reasons.gpu_completions = 41;
    timing.loop_cpu.wake_reasons.timers = 3;
    timing.display_frame_cpu.ticks_skipped_previous_present_pending = 12;
    timing.display_frame_cpu.submit_to_present = stats(7, 9_000, 8_000, 21_000, 21_000, 21_000);

    let json = serde_json::to_value(TimingReport::of(&timing)).expect("json");

    assert_eq!(json["switches"]["display_present"], "immediately_after_submit");
    assert_eq!(json["switches"]["gpu_wake"], "polling_waiter_stopped");
    assert_eq!(json["loop_cpu"]["wake_reasons"]["gpu_completions"], 41);
    assert_eq!(json["loop_cpu"]["wake_reasons"]["timers"], 3);
    assert_eq!(json["display_frame_cpu"]["ticks_skipped_previous_present_pending"], 12);
    assert_eq!(json["display_frame_cpu"]["submit_to_present"]["p95_ms"], 21.0);

    // Значение по умолчанию (после конца работы GPU) тоже видно в отчёте: без поля не понять, что включено.
    let default_json = serde_json::to_value(TimingReport::of(&VideoPathTiming::default())).expect("json");
    assert_eq!(default_json["switches"]["display_present"], "after_gpu_done");
    assert_eq!(default_json["switches"]["gpu_wake"], "not_attached");
}

#[test]
fn the_encoder_attach_timing_reaches_the_report_with_stages_and_the_start_shift() {
    use render_loop::path_timing::{EncoderAttachTiming, EncoderTargetBuildStages};
    let without = serde_json::to_value(TimingReport::of(&VideoPathTiming::default())).expect("json");
    assert!(
        without["encoder"].get("attach").is_none(),
        "без подключения раздела нет: {without}"
    );

    let mut timing = VideoPathTiming::default();
    timing.encoder.attach = Some(EncoderAttachTiming {
        attach_number: 2,
        command_on_render_thread: Duration::from_micros(300),
        job_start_delay: Duration::from_micros(150),
        build: EncoderTargetBuildStages {
            swapchain_create: Duration::from_millis(412),
            images_and_views: Duration::from_millis(9),
            total: Duration::from_millis(430),
            ..EncoderTargetBuildStages::default()
        },
        job_total: Duration::from_millis(431),
        ready_to_install: Duration::from_millis(4),
        install_on_render_thread: Duration::from_micros(800),
        command_to_installed: Duration::from_millis(436),
    });
    let json = serde_json::to_value(TimingReport::of(&timing)).expect("json");
    let attach = &json["encoder"]["attach"];
    assert_eq!(attach["attach_number"], 2);
    assert_eq!(
        attach["build"]["swapchain_create_ms"], 412.0,
        "виновник остановки назван по стадии"
    );
    assert_eq!(attach["build"]["total_ms"], 430.0);
    assert_eq!(attach["command_to_installed_ms"], 436.0, "сдвиг старта записи виден");
    assert_eq!(attach["command_on_render_thread_ms"], 0.3);
    assert_eq!(attach["install_on_render_thread_ms"], 0.8);
    assert!(
        attach["build"].get("surface_create_ms").is_none(),
        "нулевые стадии не пишутся: {attach}"
    );
}

#[test]
fn the_report_carries_the_performance_hint_value_in_switches_and_a_short_state_section_only_when_it_is_on() {
    use render_loop::config::{VideoPerformanceHint, VideoStepTargetFraction};
    use render_loop::thread::AdpfSessionState;

    let off = serde_json::to_value(TimingReport::of(&VideoPathTiming::default())).expect("json");
    assert_eq!(off["switches"]["performance_hint"], "off");
    assert!(
        off.get("performance_hint").is_none(),
        "выключенная подсказка секции не пишет: {off}"
    );

    let mut timing = VideoPathTiming::default();
    timing.performance_hint.mode = VideoPerformanceHint::VideoStep {
        target_fraction: VideoStepTargetFraction::new(0.63).expect("доля"),
    };
    timing.performance_hint.session = AdpfSessionState::Active;
    timing.performance_hint.reports_sent = 1_795;
    timing.performance_hint.target = Some(Duration::from_micros(10_500));
    timing.performance_hint.last_actual = Some(Duration::from_micros(14_000));
    let on = serde_json::to_value(TimingReport::of(&timing)).expect("json");
    assert_eq!(
        on["switches"]["performance_hint"],
        json!({"video_step": {"target_fraction": 0.63}})
    );
    assert_eq!(on["performance_hint"]["session"], "active");
    assert_eq!(on["performance_hint"]["reports_sent"], 1_795);
    assert_eq!(on["performance_hint"]["target_ms"], 10.5);
    assert_eq!(on["performance_hint"]["last_actual_ms"], 14.0);
}
