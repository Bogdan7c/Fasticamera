//! Поток рендера публикует факты горизонта на узкую доску вместе со статусом: настоящий поток `fasticamera-render`,
//! fake-бэкенд, который сообщает диагностику видеопробы. Проверяется НАБЛЮДАЕМОЕ читателем доски: пришли факты и
//! поворот показа, а когда путь снят или сессии показа нет — «фактов нет» (доска не зависает на последнем кадре).

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;

use shell_contract::time_source::SystemTimeSource;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use render_loop::config::RenderLoopConfig;
use render_loop::thread::{RenderLoop, RenderLoopHandle, RenderLoopParts};
use render_loop::viewfinder::{
    AppliedDisplayRoll, BoardSequence, HorizonFactsBoard, HorizonLeveling, HorizonReport, VideoHorizonFacts,
    VideoPathPhase, VideoProbeSinkDiagnostics, ViewfinderDiagnostics,
};
use support::{FakeBackend, FakeClock, FakeCommands, Journal, Probe, SIZE, fake_surface, wait_until};

const DEADLINE: Duration = Duration::from_secs(5);

struct Rig {
    handle: RenderLoopHandle,
    probe: Arc<Probe>,
    journal: Arc<Journal>,
    clock_stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.clock_stop.store(true, Ordering::SeqCst);
    }
}

fn start_rig() -> Rig {
    let journal = Arc::new(Journal::default());
    let probe = Probe::new(Arc::clone(&journal));
    let (clock, clock_stop) = FakeClock::new();
    let handle = RenderLoop::spawn(RenderLoopParts {
        time: SystemTimeSource::shared(),
        config: RenderLoopConfig {
            preferred_frame_rate_hz: 120.0,
            // Опрос диагностики на каждом пробуждении: тест не ждёт четверть секунды между публикациями.
            diagnostics_poll_interval_ms: 1,
            ..RenderLoopConfig::default()
        },
        backend: FakeBackend::new(Arc::clone(&probe)),
        clock,
        commands: Arc::new(FakeCommands::default()),
        performance_hints: Arc::new(shell_contract::performance_hint::NoPerformanceHints::new(
            "тест без ADPF",
        )),
    })
    .expect("поток запускается");
    Rig {
        handle,
        probe,
        journal,
        clock_stop,
    }
}

impl Rig {
    fn show_surface(&self) {
        let inbox = self.handle.inbox();
        inbox.surface_created(fake_surface(&self.journal, 1));
        inbox.surface_changed(shell_contract::surface::SurfaceGeneration::new(1), SIZE);
    }

    /// Бэкенд с этого момента сообщает такое состояние видоискателя.
    fn backend_reports(&self, viewfinder: Option<ViewfinderDiagnostics>) {
        *self.probe.viewfinder.lock().expect("видоискатель") = viewfinder;
    }
}

fn level_facts(counter_rotation_rad: f64) -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad,
        file_tilt_rad: Some(0.0),
        leveling: HorizonLeveling::Level,
        missing_reference: false,
    }
}

fn viewfinder_with(phase: VideoPathPhase, horizon: Option<VideoHorizonFacts>) -> ViewfinderDiagnostics {
    let display_roll = horizon.map(|facts| AppliedDisplayRoll {
        screen_clockwise_rad: facts.counter_rotation_rad as f32,
        zoom: 1.18,
    });
    viewfinder_with_probe(VideoProbeSinkDiagnostics {
        phase,
        horizon,
        display_roll,
        ..VideoProbeSinkDiagnostics::default()
    })
}

/// Текущее значение доски: первое чтение от нулевого номера (после любой публикации оно непусто по номеру).
fn current(board: &HorizonFactsBoard) -> Option<HorizonReport> {
    board
        .read_if_newer(BoardSequence::default())
        .and_then(|read| read.report)
}

#[test]
fn the_render_thread_publishes_horizon_facts_and_the_applied_roll_to_the_board() {
    let rig = start_rig();
    let board = rig.handle.horizon_facts_board();
    rig.show_surface();
    rig.backend_reports(Some(viewfinder_with(VideoPathPhase::Armed, Some(level_facts(0.17)))));

    assert!(
        wait_until(DEADLINE, || current(&board).is_some()),
        "факты взведённого пути не дошли до доски"
    );
    let report = current(&board).expect("факты есть");
    assert!((report.horizon.counter_rotation_rad - 0.17).abs() < 1e-12);
    let roll = report.display_roll.expect("поворот показа дошёл вместе с фактами");
    assert!((roll.screen_clockwise_rad - 0.17).abs() < 1e-6);
    assert!((roll.zoom - 1.18).abs() < 1e-6);
}

#[test]
fn disarming_the_path_or_losing_the_viewfinder_session_clears_the_board_instead_of_leaving_the_last_frame() {
    let rig = start_rig();
    let board = rig.handle.horizon_facts_board();
    rig.show_surface();
    rig.backend_reports(Some(viewfinder_with(VideoPathPhase::Armed, Some(level_facts(0.17)))));
    assert!(wait_until(DEADLINE, || current(&board).is_some()));

    // Путь снят: диагностика ещё хранит последние факты, но фазы «взведён» нет — доска обязана очиститься.
    rig.backend_reports(Some(viewfinder_with(VideoPathPhase::Disarmed, Some(level_facts(0.17)))));
    assert!(
        wait_until(DEADLINE, || current(&board).is_none()),
        "доска зависла на кадре снятого пути"
    );

    // Путь снова взведён, затем исчезла сама сессия показа (surface ушла): тоже «фактов нет».
    rig.backend_reports(Some(viewfinder_with(VideoPathPhase::Armed, Some(level_facts(-0.2)))));
    assert!(wait_until(DEADLINE, || current(&board).is_some()));
    rig.backend_reports(None);
    assert!(
        wait_until(DEADLINE, || current(&board).is_none()),
        "доска зависла после потери сессии показа"
    );
}

/// Диагностика видоискателя без лишнего: поля подобраны под тесты фактов горизонта.
fn viewfinder_with_probe(video_probe: VideoProbeSinkDiagnostics) -> ViewfinderDiagnostics {
    use render_loop::viewfinder::{
        ContinuityDiagnostics, EffectivePlacement, GpuWorkSuppression, HeadroomBenchDiagnostics, StatisticsDiagnostics,
        ViewfinderColorSpace, ViewfinderCounters, ViewfinderExtent, ViewfinderGpuTimes, ViewfinderPainter,
        ViewfinderStorage, WhiteBalanceDiagnostics,
    };
    ViewfinderDiagnostics {
        painter: ViewfinderPainter::Isp,
        mosaic_path: Default::default(),
        preview_scale: Default::default(),
        denoise: Default::default(),
        placement: EffectivePlacement::Configured(render_loop::config::ViewfinderPlacement::default()),
        stages: Default::default(),
        look: Arc::new(look_contract::LookSettings::NEUTRAL),
        tone_base: look_contract::ToneBaseModel::Agx,
        scopes: Default::default(),
        gpu_work_suppression: GpuWorkSuppression::NONE,
        pipeline_variants: Default::default(),
        display_color_space: Some(ViewfinderColorSpace::DisplayP3),
        storage: Some(ViewfinderStorage::TenBitUnorm),
        output_extent: Some(ViewfinderExtent {
            width: 1920,
            height: 1080,
        }),
        gpu_time: ViewfinderGpuTimes::default(),
        counters: ViewfinderCounters::default(),
        headroom: HeadroomBenchDiagnostics::default(),
        white_balance: WhiteBalanceDiagnostics::idle(),
        auto_exposure: None,
        statistics: Some(StatisticsDiagnostics {
            every_n_frames: 1,
            requested: 0,
            skipped_by_period: 0,
        }),
        ui_overlay: Default::default(),
        continuity: ContinuityDiagnostics::default(),
        video_probe,
    }
}
