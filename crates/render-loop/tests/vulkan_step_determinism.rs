//! Пошаговый прогон потока рендера на настоящем `VulkanDisplayBackend` (RADV, headless; `sim-10`).
//!
//! Что доказывается (наблюдаемый итог):
//! * одна и та же «сцена» из `N` кадров, прогнанная дважды за очередью ходов при РАЗНЫХ настоящих задержках, даёт
//!   побитово одинаковые суммы кадров кодера и экрана и одинаковые записи журнала (кроме замеров времени);
//! * всё, что решил кадр `k` (сбор слота, вердикт совмещения), учтено до записи шага кадра `k + 1`;
//! * один изменённый отсчёт сенсора меняет сумму своего кадра и не меняет суммы кадров до него.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

#[path = "flight_journal_rig/probe.rs"]
mod probe;
mod support;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::HashMap;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use camera_contract::geometry::PixelSize;
use frame_journal::measured::mask_measured;
use frame_journal::{JournalClock, JournalDesired, LayerSet};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use raw_frame_stream::{RawFrameLease, RawFrameStream, RawFrameStreamConfig};
use render_loop::config::RenderLoopConfig;
use render_loop::thread::{RenderLoop, RenderLoopParts, VsyncFrameClock};
use render_loop::viewfinder::{
    RecordBoundary, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoProbeChainMode,
    VideoProbeColorMode, VideoProbeCommand, VideoProbeTargetExtent,
};
use render_loop::vulkan_backend::{
    CameraFrameImporter, CameraImportError, FrameSumSink, PictureSum, ScreenFrameSum, SubmissionSerial, VideoFrameSum,
    VulkanDisplayBackend,
};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::surface::{SurfaceGeneration, SurfaceSize};
use shell_contract::time_source::TimeSource;
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::turns::table::{DismissOnDrop, TurnLimits, TurnTable};
use shell_contract::vsync::{FrameTimelines, VsyncSlot, VsyncSubscription, VsyncTick, VsyncTimeline};
use video_contract::{VideoFps, VideoSourceFrame};

use probe::JournalProbe;
use support::{FakeCommands, Journal, fake_surface};
use viewfinder_rig::{Returned, offer, stream_passport};

/// Сколько кадров в «сцене».
const FRAMES: usize = 8;
/// Кадр, в котором третий прогон меняет один отсчёт.
const CHANGED_FRAME: usize = 4;
const SENSOR_STEP_NS: i64 = 16_666_667;
const FIRST_SENSOR_NS: i64 = 1_000_000_000;
const SCREEN: SurfaceSize = SurfaceSize {
    width_px: 128,
    height_px: 96,
};
const ENCODER: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };

/// Чем прогоны различаются.
#[derive(Debug, Clone, Copy)]
struct Scenario {
    /// Зерно настоящих задержек на потоке рендера и водителя (`0` — без задержек).
    delay_seed: u64,
    /// Изменить один отсчёт в кадре [`CHANGED_FRAME`].
    change_one_sample: bool,
}

/// Настоящая задержка, не влияющая на часы прогона.
fn delay(seed: u64, at: u64) {
    if seed != 0 {
        std::thread::sleep(Duration::from_millis((seed * 7 + at * 5) % 13));
    }
}

/// Импортёр: каждый кадр — свой узор по номеру кадра; умеет изменить один отсчёт одного кадра.
struct PatternImporter {
    context: GpuContext,
    size: PixelSize,
    scenario: Scenario,
    entries: HashMap<i64, (SyntheticRaw16, u64)>,
    counters: ImportCacheCounters,
}

impl CameraFrameImporter for PatternImporter {
    fn import_frame(
        &mut self,
        lease: &RawFrameLease,
        submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        let sensor_ns = lease.passport().sensor_timestamp.as_nanos();
        if let Some((source, last_use)) = self.entries.get_mut(&sensor_ns) {
            *last_use = submission.0;
            self.counters.hits += 1;
            return Ok(source.source());
        }
        self.counters.misses += 1;
        let index = u32::try_from((sensor_ns - FIRST_SENSOR_NS) / SENSOR_STEP_NS).unwrap_or(0);
        delay(self.scenario.delay_seed, u64::from(index));
        let (width, height) = (self.size.width, self.size.height);
        let mut texels: Vec<u16> = (0..height)
            .flat_map(|y| (0..width).map(move |x| ((x * 13 + y * 29 + index * 31) % 700 + 100) as u16))
            .collect();
        if self.scenario.change_one_sample && index as usize == CHANGED_FRAME {
            let middle = (height / 2 * width + width / 2) as usize;
            texels[middle] = 1_000;
        }
        let source = SyntheticRaw16::new(&self.context, width, height, &texels)?;
        let mosaic = source.source();
        self.entries.insert(sensor_ns, (source, submission.0));
        Ok(mosaic)
    }

    fn retire_completed(&mut self, completed: SubmissionSerial) {
        self.entries.retain(|_, (_, last_use)| *last_use > completed.0);
    }

    fn release_all_imports_gpu_idle(&mut self) {
        self.entries.clear();
    }

    fn imports_alive(&self) -> usize {
        self.entries.len()
    }

    fn cache_counters(&self) -> ImportCacheCounters {
        self.counters
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
struct Sums {
    video: Vec<VideoFrameSum>,
    screen: Vec<ScreenFrameSum>,
}

#[derive(Debug)]
struct Collector {
    sums: Mutex<Sums>,
    delay_seed: u64,
}

impl Collector {
    fn snapshot(&self) -> Sums {
        self.sums.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl FrameSumSink for Collector {
    fn video(&self, frame: &VideoFrameSum) {
        delay(self.delay_seed, frame.sequence.unwrap_or(0) + 3);
        self.sums
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .video
            .push(*frame);
    }

    fn screen(&self, frame: &ScreenFrameSum) {
        delay(self.delay_seed, frame.tick + 1);
        self.sums
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .screen
            .push(*frame);
    }
}

/// Метки журнала — по часам водителя.
struct DriverJournalClock(Arc<ManualTimeSource>);

impl JournalClock for DriverJournalClock {
    fn boottime_ns(&self) -> u64 {
        let now = self.0.boottime().expect("ручные часы читаются");
        u64::try_from(now.as_nanos()).unwrap_or(0)
    }
}

struct Run {
    sums: Sums,
    journal: Vec<serde_json::Value>,
}

fn arm_spec() -> VideoArmSpec {
    VideoArmSpec {
        target_extent: ENCODER,
        source_frame: VideoSourceFrame::MatchesFile,
        fps: VideoFps::Fps60,
        color_mode: VideoProbeColorMode::Sdr8,
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        stab_margin_cells: StabilizationMarginCells::NONE,
        stabilization: StabilizationRequest::Off,
        dual_cam: render_loop::viewfinder::DualCamArm::Off,
        framing: video_stabilization::FramingPolicy::FullFieldOfView,
    }
}

/// Прогоняет сцену за очередью ходов. `None` — осознанный пропуск без GPU.
fn run_scene(scenario: Scenario) -> Option<Run> {
    let render_config = RenderLoopConfig::default();
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        video_queue_demand: raw_frame_stream::VideoQueueDemand::VideoDepth,
        ..RawFrameStreamConfig::default()
    });
    let passport = stream_passport();
    let size = passport.buffer_size;
    let collector = Arc::new(Collector {
        sums: Mutex::default(),
        delay_seed: scenario.delay_seed,
    });
    let time = ManualTimeSource::starting_at(
        MonotonicNanos::from_nanos(FIRST_SENSOR_NS),
        BoottimeNanos::from_nanos(FIRST_SENSOR_NS),
    );
    let config = vulkan_support::stand_backend_config(&render_config)
        .expect("конфиг бэкенда")
        .with_frame_sums(Arc::clone(&collector) as _);
    let backend = match VulkanDisplayBackend::new_headless_camera_preview(
        config,
        stream.viewfinder(),
        Box::new(move |context: &GpuContext| {
            Ok(Box::new(PatternImporter {
                context: context.clone(),
                size,
                scenario,
                entries: HashMap::new(),
                counters: ImportCacheCounters::default(),
            }) as Box<dyn CameraFrameImporter>)
        }),
        vulkan_support::held_white(5500.0),
    ) {
        Ok(backend) => backend,
        Err(error) if std::env::var("FASTICAMERA_SKIP_GPU_TESTS").as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК GPU-теста: {error}");
            return None;
        }
        Err(error) => panic!("GPU недоступен: {error}"),
    };
    let probe = JournalProbe::recording_on_clock(
        "steps",
        JournalDesired::enabled(LayerSet::all()),
        Arc::new(DriverJournalClock(Arc::clone(&time))),
    );
    let backend = backend.with_journal(probe.sink());
    let context = backend.context().clone();

    let table = TurnTable::new(
        Arc::clone(&time) as _,
        TurnLimits {
            longest_turn: Duration::from_secs(120),
            most_rounds: 1_000,
        },
    );
    let dismiss = DismissOnDrop(Arc::clone(&table));
    let settle = || table.settle().expect("потоки успокаиваются");
    // Поток рендера обязан родиться от участника очереди: тогда он получает место, и ходы ему даёт водитель.
    let vsync = Arc::new(VsyncSlot::new());
    let (handle_sender, handle_receiver) = channel();
    let app = {
        let vsync = Arc::clone(&vsync);
        let time = Arc::clone(&time);
        let config = render_config.clone();
        table
            .spawn("app", move || {
                let handle = RenderLoop::spawn(RenderLoopParts {
                    time,
                    config,
                    backend,
                    clock: VsyncFrameClock::new(VsyncSubscription::new(vsync, Box::new(()))),
                    commands: Arc::new(FakeCommands::default()),
                    performance_hints: Arc::new(shell_contract::performance_hint::NoPerformanceHints::new(
                        "тест без ADPF",
                    )),
                })
                .expect("поток рендера запускается");
                handle_sender.send(handle).expect("водитель ждёт");
            })
            .expect("участник запускается")
    };
    settle();
    let handle = handle_receiver.recv().expect("ручка потока рендера");
    app.join().expect("участник без паники");

    let mut sequence = VsyncSlot::FIRST_SEQUENCE;
    let mut publish_tick = || {
        let now = time.monotonic().expect("ручные часы");
        let period = SENSOR_STEP_NS / 2;
        vsync.publish(VsyncTick::from_timelines(
            sequence,
            now,
            FrameTimelines::only(VsyncTimeline {
                vsync_id: i64::try_from(sequence).expect("номер тика"),
                expected_present: MonotonicNanos::from_nanos(now.as_nanos() + 2 * period),
                deadline: MonotonicNanos::from_nanos(now.as_nanos() + period),
            }),
        ));
        sequence += 1;
    };

    let inbox = handle.inbox();
    let windows = Arc::new(Journal::default());
    inbox.surface_created(fake_surface(&windows, 1));
    inbox.surface_changed(SurfaceGeneration::new(1), SCREEN);
    settle();
    let epoch = stream.producer().begin_stream(Arc::new(passport)).epoch;
    inbox.video_probe_command(VideoProbeCommand::Arm(arm_spec()));
    publish_tick();
    settle();
    inbox.video_probe_command(VideoProbeCommand::AttachEncoder(
        render_loop::viewfinder::EncoderAttachRequest {
            surface: fake_surface(&windows, 2),
            expected: arm_spec().encoder_format(),
            starts_at: RecordBoundary::from_nanos(0),
            file_orientation: arm_spec().orientation_hint().unwrap_or_default(),
        },
    ));
    publish_tick();
    settle();

    let returned = Arc::new(Returned::default());
    for index in 0..FRAMES {
        let number = i64::try_from(index).expect("номер кадра");
        time.advance(Duration::from_nanos(SENSOR_STEP_NS as u64));
        settle();
        delay(scenario.delay_seed, index as u64);
        offer(
            &stream,
            epoch,
            FIRST_SENSOR_NS + number * SENSOR_STEP_NS,
            number,
            &returned,
        );
        settle();
        delay(scenario.delay_seed, index as u64 + 11);
        publish_tick();
        settle();
    }
    let sums = collector.snapshot();
    let status = handle.status();
    assert!(status.fault.is_none(), "поток рендера исправен: {:?}", status.fault);

    // Прогон окончен: очередь распускается, поток останавливается по-настоящему.
    drop(dismiss);
    handle.stop();
    let report = context.validation_report();
    assert_eq!(report.errors, 0, "validation нашла ошибки: {report:?}");
    let file = probe.finish();
    assert_eq!(file.records_lost, 0, "журнал без потерь");
    let mut journal = file.lines;
    journal.iter_mut().for_each(mask_measured);
    // Порядок строк в файле решает поток записи (он сливает полосы как успел), порядок СОБЫТИЙ — сквозной номер `n`.
    // Заголовок и подвал номера не имеют и остаются первыми (сортировка устойчивая).
    journal.sort_by_key(|line| line["n"].as_u64());
    Some(Run { sums, journal })
}

/// Номер строки первой записи вида `kind` про кадр `seq`.
fn line_of(journal: &[serde_json::Value], kind: &str, seq: u64) -> usize {
    journal
        .iter()
        .position(|line| line["k"] == kind && line["seq"] == seq)
        .unwrap_or_else(|| panic!("в журнале нет записи {kind} кадра {seq}"))
}

#[test]
fn a_stepped_scene_repeats_bit_for_bit_under_different_real_delays_and_sees_a_single_changed_sample() {
    let quiet = Scenario {
        delay_seed: 0,
        change_one_sample: false,
    };
    let Some(first) = run_scene(quiet) else {
        return;
    };
    let second = run_scene(Scenario { delay_seed: 5, ..quiet }).expect("GPU есть");

    // Сцена действительно прошла насквозь: каждый кадр дошёл и до кодера, и до экрана.
    let written: Vec<Option<u64>> = first.sums.video.iter().map(|frame| frame.sequence).collect();
    let all_frames: Vec<Option<u64>> = (0..FRAMES as u64).map(Some).collect();
    assert_eq!(written, all_frames, "кодер получил каждый кадр по порядку");
    for seq in 0..FRAMES as u64 {
        assert!(
            first.sums.screen.iter().any(|frame| frame.shown_sequence == Some(seq)),
            "кадр {seq} показан на экране: {:?}",
            first.sums.screen
        );
    }
    let distinct: std::collections::HashSet<u32> = first.sums.video.iter().map(|frame| frame.picture.crc32c).collect();
    assert_eq!(distinct.len(), FRAMES, "разные кадры дают разные картинки");

    assert_eq!(first.sums, second.sums, "суммы кадров не зависят от настоящих задержек");
    assert_eq!(first.journal.len(), second.journal.len(), "число записей журнала");
    for (number, (one, other)) in first.journal.iter().zip(&second.journal).enumerate() {
        assert_eq!(one, other, "строка {number} журнала разошлась между прогонами");
    }

    // Итоги кадра k (сбор слота шага с его вердиктами) учтены до записи шага кадра k + 1.
    for seq in 0..FRAMES as u64 - 1 {
        assert!(
            line_of(&first.journal, "video_step_gpu", seq) < line_of(&first.journal, "video_step", seq + 1),
            "кадр {seq} собран позже, чем начат кадр {}",
            seq + 1
        );
    }

    let changed = run_scene(Scenario {
        change_one_sample: true,
        ..quiet
    })
    .expect("GPU есть");
    let sums_of = |run: &Run| -> Vec<PictureSum> { run.sums.video.iter().map(|frame| frame.picture).collect() };
    let (before, after) = (sums_of(&first), sums_of(&changed));
    assert_eq!(
        before[..CHANGED_FRAME],
        after[..CHANGED_FRAME],
        "кадры до изменения те же"
    );
    assert_ne!(
        before[CHANGED_FRAME], after[CHANGED_FRAME],
        "один изменённый отсчёт меняет сумму своего кадра"
    );
}
