//! «Чёрный ящик» на настоящем `VulkanDisplayBackend` (RADV, headless): поток рендера сам отдаёт в журнал записи оси
//! времени видео и свои сбои (план flight-recorder, сессия 01, пакет P4).
//!
//! Журнал здесь настоящий: `JournalService` пишет файл во временный каталог, тест разбирает его построчно. Что
//! доказывается (наблюдаемый итог, а не вызов):
//! * запись из N кадров: подач в кодер ровно столько, сколько показов у подставного кодера, `pts` и номер показа
//!   совпадают один к одному и по порядку, у каждой живой подачи есть шаг с тем же `seq`/`sensor_ns`, время GPU
//!   пришло для шагов;
//! * кодер занят дольше очереди: потерянные кадры названы в журнале (`frame_lost{encoder_busy}`) с меткой сенсора, и
//!   баланс сходится: кадры шагов = подачи, кадры камеры = шаги + потери;
//! * пауза и возобновление: метки подач после паузы те же, что видел кодер, а сдвиг паузы виден в разности меток;
//! * медленный экран: тики с причиной «прошлый показ ещё ждёт GPU» названы, у показанных тиков кадр камеры — тот,
//!   чей шаг отправлен до этого тика;
//! * выключенный журнал: поведение и счётчики потерь те же, что с включённым, файлов нет.
//!
//! Чего здесь нет: времена показа драйвера (`screen_presented`) на headless WSI не приходят — их разбор проверяет
//! модульный тест `journal::screen`, а на телефоне — приёмка.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod flight_journal_rig;
mod support;
mod video_path_rig;
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::JournalSink;
use render_loop::backend::DisplayBackend as _;
use render_loop::config::{
    DisplayColorConfig, DisplayPresentTiming, RenderLoopConfig, VideoPathAbConfig, ViewfinderConfig, WhiteBalanceConfig,
};
use render_loop::viewfinder::{
    PausedOffset, RecordBoundary, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand,
    VideoProbeCommandOutcome, VideoProbeSinkDiagnostics, VideoProbeTargetExtent,
};
use serde_json::Value;
use video_contract::VideoFps;
use video_path_rig::{
    EncoderBusyGate, EncoderLog, RecordingSink, arm_and_attach_sink, arm_spec, stop_and_disarm,
    wake_until_viewfinder_queue_is_empty,
};
use viewfinder_rig::{ViewfinderBench, flush_encoder_presents, frame_timestamp, neutral_gray, offer, timing};
use vulkan_support::gpu_burner::GpuBurner;

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };

fn bench_config(display_present: DisplayPresentTiming) -> RenderLoopConfig {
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
        video_path_ab: VideoPathAbConfig {
            display_present,
            ..VideoPathAbConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

/// Единая видеоцепочка: картинка «для показа» знает, какой кадр в ней лежит (связь «показ ↔ кадр»).
fn unified_spec() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

/// Итог запуска: что увидел подставной кодер и счётчики потерь.
struct Run {
    /// `(present_id, pts)` каждого кадра, принятого `queue_present` кодера.
    presented: Vec<(u32, i64)>,
    probe: VideoProbeSinkDiagnostics,
}

impl Run {
    fn presented_pts(&self) -> Vec<i64> {
        self.presented.iter().map(|&(_, pts)| pts).collect()
    }

    /// Числа, которые обязаны совпасть у запусков с включённым и выключенным журналом.
    fn deterministic_counters(&self) -> [u64; 6] {
        [
            self.probe.frames_composed,
            self.probe.drops_camera_lost,
            self.probe.drops_queue_overflow,
            self.probe.drops_encoder_busy,
            self.probe.drops_render_not_live,
            self.probe.drops_encoder_error,
        ]
    }
}

/// Стенд записи: бэкенд с подставным кодером и пробуждения потока, которыми тест управляет по событиям сценария
/// («поток успевает» = очередь видоискателя пуста, а не пауза).
struct RecordingStand {
    bench: ViewfinderBench,
    log: Arc<Mutex<EncoderLog>>,
    busy_gate: EncoderBusyGate,
    next_wake: u64,
    total_frames: usize,
}

impl RecordingStand {
    /// `None` — GPU пропущен осознанно.
    fn start(journal: JournalSink, total_frames: usize) -> Option<Self> {
        let mut bench = ViewfinderBench::start_with_journal(
            &bench_config(DisplayPresentTiming::default()),
            neutral_gray(),
            total_frames,
            journal,
        )?;
        let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
        let busy_gate = sink.busy_gate();
        arm_and_attach_sink(
            &mut bench.backend,
            unified_spec(),
            Box::new(sink),
            RecordBoundary::from_nanos(frame_timestamp(0)),
        );
        Some(Self {
            bench,
            log,
            busy_gate,
            next_wake: 0,
            total_frames,
        })
    }

    /// Камера присылает кадр `index` (метка сенсора — функция номера; номер кадра камеры — `index + 1`).
    fn camera_delivers(&self, index: usize) {
        offer(
            &self.bench.stream,
            self.bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &self.bench.returned,
        );
    }

    /// Одно пробуждение потока: шаги видео и кадр показа.
    fn wake(&mut self) {
        self.bench.backend.render_with_video_steps(timing(self.next_wake));
        self.next_wake += 1;
    }

    /// Пробуждение и ожидание, пока поток разберёт очередь до конца.
    fn wake_and_catch_up(&mut self) {
        self.wake();
        let Self { bench, next_wake, .. } = self;
        wake_until_viewfinder_queue_is_empty(&bench.stream, || {
            bench.backend.render_with_video_steps(timing(*next_wake));
            *next_wake += 1;
        });
    }

    /// Дописывает запись, останавливает её на последнем кадре, снимает итог и освобождает стенд (после снятия
    /// взвода собраны и времена GPU всех шагов).
    fn finish(mut self) -> Run {
        self.wake_and_catch_up();
        flush_encoder_presents(&mut self.bench.backend, frame_timestamp(self.total_frames));
        let probe = self.bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
        let presented = self.log.lock().expect("log").presented.clone();
        stop_and_disarm(
            &mut self.bench.backend,
            RecordBoundary::from_nanos(frame_timestamp(self.total_frames - 1)),
        );
        self.bench.finish();
        Run { presented, probe }
    }
}

/// Запись без потерь: камера шлёт кадр на пробуждение, поток успевает.
fn steady_run(journal: JournalSink, frames: usize) -> Option<Run> {
    let mut stand = RecordingStand::start(journal, frames)?;
    for index in 0..frames {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
    Some(stand.finish())
}

/// Запись, в которой кодер «занят» для кадров `first_busy..first_busy + busy_frames` (ворота закрывает тест).
fn busy_encoder_run(journal: JournalSink, frames: usize, first_busy: usize, busy_frames: usize) -> Option<Run> {
    let mut stand = RecordingStand::start(journal, frames)?;
    let busy_end = first_busy + busy_frames;
    for index in 0..frames {
        if index == first_busy {
            stand.busy_gate.hold_encoder_busy();
        }
        if index == busy_end {
            stand.busy_gate.release_encoder();
            stand.wake_and_catch_up();
        }
        stand.camera_delivers(index);
        if (first_busy..busy_end).contains(&index) {
            // Кодер занят: поток просыпается, но разобрать очередь не может — кадры копятся.
            stand.wake();
        } else {
            stand.wake_and_catch_up();
        }
    }
    Some(stand.finish())
}

/// Целое поле записи как `u64` (номера кадров и показов).
fn unsigned(record: &Value, field: &str) -> u64 {
    record[field]
        .as_u64()
        .unwrap_or_else(|| panic!("поле `{field}` не неотрицательное целое в {record}"))
}

/// Множество `(seq, sensor_ns, slot)` записей `kind`.
fn step_keys(file: &JournalFile, kind: &str) -> BTreeSet<(u64, i64, u64)> {
    file.of_kind(kind)
        .into_iter()
        .map(|record| {
            (
                unsigned(record, "seq"),
                JournalFile::int(record, "sensor_ns"),
                unsigned(record, "slot"),
            )
        })
        .collect()
}

#[test]
fn a_recording_of_n_frames_journals_every_step_every_encoder_submit_and_the_gpu_time_of_the_steps() {
    const FRAMES: usize = 60;
    let probe = JournalProbe::recording("steady");
    let Some(run) = steady_run(probe.sink(), FRAMES) else {
        return;
    };
    let file = probe.finish();

    assert_eq!(file.records_lost, 0, "очередь журнала не переполнилась");
    assert_eq!(
        file.of_kind("footer")[0]["records_lost"],
        0,
        "итог файла подтверждает: потерь записей нет"
    );
    assert_eq!(run.presented.len(), FRAMES, "кодер получил все кадры");

    // Подачи в кодер = показы кодера, один к одному и по порядку: метка файла и номер показа совпадают.
    let queued = file.submits("queued");
    assert_eq!(queued.len(), run.presented.len(), "по записи на каждую подачу");
    for (record, &(present_id, pts)) in queued.iter().zip(&run.presented) {
        assert_eq!(
            JournalFile::int(record, "pts_ns"),
            pts,
            "метка подачи как у кодера: {record}"
        );
        assert_eq!(
            unsigned(record, "encoder_present_id"),
            u64::from(present_id),
            "номер показа как у кодера: {record}"
        );
        assert_eq!(
            record["kind"], "live",
            "тихая запись без дублей и заполнителей: {record}"
        );
        assert_eq!(
            JournalFile::int(record, "sensor_ns"),
            pts,
            "без пауз метка файла равна метке сенсора: {record}"
        );
    }
    assert!(file.submits("dropped").is_empty(), "кодер ничего не отверг");

    // У каждой живой подачи есть шаг с тем же ключом (seq, sensor_ns): ось времени «до кодера» не рвётся.
    let steps = file.of_kind("video_step");
    assert_eq!(steps.len(), FRAMES, "по записи на каждый шаг");
    for step in &steps {
        assert_eq!(step["outcome"], "submitted", "{step}");
        assert!(
            step["route"].as_str().is_some_and(|route| !route.is_empty()),
            "у шага есть маршрут: {step}"
        );
        assert!(unsigned(step, "cpu_ns") > 0, "CPU шага измерен: {step}");
        assert!(step["wait_ns"].is_u64(), "ожидание кадра в очереди записано: {step}");
    }
    for record in &queued {
        let (seq, sensor_ns) = (unsigned(record, "seq"), JournalFile::int(record, "sensor_ns"));
        assert!(
            steps
                .iter()
                .any(|step| unsigned(step, "seq") == seq && JournalFile::int(step, "sensor_ns") == sensor_ns),
            "у подачи seq={seq} sensor_ns={sensor_ns} нет шага"
        );
    }
    let seqs: Vec<u64> = steps.iter().map(|step| unsigned(step, "seq")).collect();
    assert!(
        seqs.windows(2).all(|pair| pair[0] < pair[1]),
        "шаги идут по порядку кадров: {seqs:?}"
    );

    // Время GPU приходит позже шага; к концу (после снятия взвода) оно собрано для шагов, и ключи те же.
    let step_set = step_keys(&file, "video_step");
    let gpu_set = step_keys(&file, "video_step_gpu");
    assert!(!gpu_set.is_empty(), "время GPU пришло");
    assert!(
        gpu_set.is_subset(&step_set),
        "у каждой записи GPU есть шаг с тем же seq/sensor_ns/slot: {gpu_set:?} против {step_set:?}"
    );
    for record in file.of_kind("video_step_gpu") {
        assert!(unsigned(record, "gpu_total_ns") > 0, "{record}");
    }

    // Зум: кадрирование не менялось, значит запись одна, и это полный кадр.
    let zooms = file.actions("zoom");
    assert_eq!(zooms.len(), 1, "зум отдаётся только при изменении: {zooms:?}");
    let ratio = zooms[0]["ratio"].as_f64().expect("ratio — число");
    assert!((ratio - 1.0).abs() < 1e-3, "полный кадр = зум 1×: {ratio}");
}

#[test]
fn frames_lost_to_a_busy_encoder_are_named_in_the_journal_and_the_sum_balances() {
    const FRAMES: usize = 30;
    // Кадры 1..=14 приходят, пока кодер не отдаёт картинку: дольше глубины очереди, самые старые вытесняются.
    let probe = JournalProbe::recording("busy");
    let Some(run) = busy_encoder_run(probe.sink(), FRAMES, 1, 14) else {
        return;
    };
    let file = probe.finish();
    assert_eq!(file.records_lost, 0);

    let in_file: BTreeSet<i64> = run.presented_pts().into_iter().collect();
    let lost = file.events("frame_lost");
    assert!(!lost.is_empty(), "очередь переполнилась: потери должны быть в журнале");
    let lost_stamps: BTreeSet<i64> = lost
        .iter()
        .map(|record| {
            assert_eq!(record["reason"], "encoder_busy", "причина — кодер занят: {record}");
            assert!(
                record.get("seq").is_none(),
                "у вытесненного кадра номера нет, выдумывать его нельзя: {record}"
            );
            JournalFile::int(record, "sensor_ns")
        })
        .collect();
    assert_eq!(lost_stamps.len(), lost.len(), "каждая потеря — отдельный кадр");
    assert_eq!(
        u64::try_from(lost.len()).expect("число"),
        run.probe.drops_encoder_busy,
        "журнал и счётчик видеопробы считают одни и те же потери"
    );
    assert!(lost_stamps.is_disjoint(&in_file), "потерянный кадр в файл не попал");

    // Баланс: кадры камеры = кадры файла + потери; кадры шагов = подачи.
    let all_frames: BTreeSet<i64> = (0..FRAMES).map(frame_timestamp).collect();
    let accounted: BTreeSet<i64> = in_file.union(&lost_stamps).copied().collect();
    assert_eq!(
        accounted, all_frames,
        "каждый кадр сенсора либо в файле, либо назван потерей"
    );
    let steps = file.of_kind("video_step");
    assert_eq!(steps.len(), in_file.len(), "GPU потрачен только на кадры файла");
    assert_eq!(file.submits("queued").len(), in_file.len(), "кадры шагов = подачи");
    assert_eq!(steps.len() + lost.len(), FRAMES, "кадры шагов + потери = кадры камеры");
    let submitted_stamps: BTreeSet<i64> = file
        .submits("queued")
        .iter()
        .map(|record| JournalFile::int(record, "sensor_ns"))
        .collect();
    assert_eq!(submitted_stamps, in_file, "подачи журнала = кадры, принятые кодером");
}

#[test]
fn a_pause_keeps_the_journal_file_times_equal_to_what_the_encoder_got_and_shows_the_pause_shift() {
    const FRAMES: usize = 12;
    let probe = JournalProbe::recording("pause");
    let Some(mut stand) = RecordingStand::start(probe.sink(), FRAMES) else {
        return;
    };
    // Окно паузы — кадры 2..=4; возобновление с кадра 5 со сдвигом ровно на окно.
    let pause_at = RecordBoundary::from_nanos(frame_timestamp(2));
    let resume_at = RecordBoundary::from_nanos(frame_timestamp(5));
    let paused_offset = PausedOffset::from_nanos(frame_timestamp(5) - frame_timestamp(2));
    for index in 0..FRAMES {
        if index == 2 {
            assert_eq!(
                stand
                    .bench
                    .backend
                    .apply_video_probe_command(VideoProbeCommand::Pause { at: pause_at }),
                VideoProbeCommandOutcome::Applied
            );
        }
        if index == 5 {
            assert_eq!(
                stand
                    .bench
                    .backend
                    .apply_video_probe_command(VideoProbeCommand::Resume {
                        at: resume_at,
                        paused_offset,
                    }),
                VideoProbeCommandOutcome::Applied
            );
        }
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
    let run = stand.finish();
    let file = probe.finish();
    assert_eq!(file.records_lost, 0);

    let queued = file.submits("queued");
    assert_eq!(queued.len(), run.presented.len(), "по записи на каждый показ кодера");
    let shift = paused_offset.as_nanos();
    let mut shifted = 0;
    for (record, &(_, pts)) in queued.iter().zip(&run.presented) {
        assert_eq!(
            JournalFile::int(record, "pts_ns"),
            pts,
            "метка подачи как у кодера: {record}"
        );
        let sensor_ns = JournalFile::int(record, "sensor_ns");
        let difference = sensor_ns - pts;
        assert!(
            difference == 0 || difference == shift,
            "метка файла отличается от времени сенсора на 0 или на паузу ({shift}): {record}"
        );
        shifted += usize::from(difference == shift);
    }
    assert_eq!(
        shifted,
        FRAMES - 5,
        "кадры после возобновления сдвинуты на паузу, до паузы — нет"
    );
    let submitted_sensor: BTreeSet<i64> = queued
        .iter()
        .map(|record| JournalFile::int(record, "sensor_ns"))
        .collect();
    for index in 2..5 {
        assert!(
            !submitted_sensor.contains(&frame_timestamp(index)),
            "кадр {index} в окне паузы в кодер не подан"
        );
    }
    // Шаги окна паузы шли (кадры обрабатываются), просто в файл не попали.
    assert_eq!(file.of_kind("video_step").len(), FRAMES);
    assert_eq!(
        run.presented_pts(),
        (0..FRAMES)
            .filter(|index| !(2..5).contains(index))
            .map(|index| {
                let sensor = frame_timestamp(index);
                if index >= 5 { sensor - shift } else { sensor }
            })
            .collect::<Vec<_>>(),
        "метки кодера: до паузы как есть, после — со сдвигом"
    );
}

/// Сценарий запуска записи: приёмник журнала → итог (`None` — GPU пропущен осознанно).
type Scenario = fn(JournalSink) -> Option<Run>;

/// Один проход «потока» без повторов: шаги видео и кадр экрана (медленный экран нельзя повторять).
fn one_pass(bench: &mut ViewfinderBench, tick: u64) {
    let now = render_loop::thread::MonotonicTimer::now(&render_loop::thread::SystemMonotonicTimer).expect("часы");
    bench.backend.run_video_steps(now);
    let _ = bench.backend.render_and_present(timing(tick));
}

/// Запись при занятом GPU: экран пропускает такты, кодер ждёт. `None` — попытка не убедительна (нагрузка кончилась
/// раньше, чем поток вернулся) или GPU пропущен; повторяется с вдвое длинной нагрузкой (как в
/// `vulkan_screen_present_deferral`).
fn slow_screen_attempt(burn: Duration) -> Option<(JournalFile, u64)> {
    const WARMUP_FRAMES: usize = 6;
    const BUSY_FRAMES: usize = 9;
    let probe = JournalProbe::recording("slow-screen");
    let mut bench = ViewfinderBench::start_with_prebuilt_import_and_journal(
        &bench_config(DisplayPresentTiming::AfterGpuDone),
        neutral_gray(),
        WARMUP_FRAMES + BUSY_FRAMES,
        probe.sink(),
    )?;
    let (sink, log) = RecordingSink::new(bench.backend.context(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        unified_spec(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut ticks = 0_u64;
    let mut next_frame = 0_usize;
    let mut deliver = |bench: &ViewfinderBench| {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(next_frame),
            i64::try_from(next_frame).expect("индекс") + 1,
            &bench.returned,
        );
        next_frame += 1;
    };
    // Прогрев: первый шаг компилирует пайплайны; ждём, пока кадры дойдут до кодера.
    for _ in 0..WARMUP_FRAMES {
        deliver(&bench);
        one_pass(&mut bench, ticks);
        ticks += 1;
        std::thread::sleep(Duration::from_millis(4));
    }
    let started = Instant::now();
    while log.lock().expect("log").presented.len() < WARMUP_FRAMES && started.elapsed() < Duration::from_secs(10) {
        one_pass(&mut bench, ticks);
        ticks += 1;
        std::thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(
        log.lock().expect("log").presented.len(),
        WARMUP_FRAMES,
        "прогрев дошёл до кодера"
    );

    let mut burner = GpuBurner::new(bench.backend.context());
    burner.hold_gpu_for(burn);
    let mut convincing = true;
    for _ in 0..BUSY_FRAMES {
        deliver(&bench);
        one_pass(&mut bench, ticks);
        ticks += 1;
        // Проход вернулся, а нагрузка ещё идёт: поток не стоял ни на acquire, ни на показе, ни на шаге.
        if !burner.is_still_running() {
            convincing = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    burner.finish();
    // Хвост: после конца нагрузки всё доходит до кодера.
    let started = Instant::now();
    while convincing
        && log.lock().expect("log").presented.len() < WARMUP_FRAMES + BUSY_FRAMES
        && started.elapsed() < Duration::from_secs(30)
    {
        one_pass(&mut bench, ticks);
        ticks += 1;
        std::thread::sleep(Duration::from_millis(4));
    }
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(WARMUP_FRAMES + BUSY_FRAMES - 1)),
    );
    bench.finish();
    let file = probe.finish();
    convincing.then_some((file, ticks))
}

#[test]
fn a_slow_screen_is_journaled_tick_by_tick_and_a_shown_tick_names_the_frame_submitted_before_it() {
    let mut burn = Duration::from_millis(300);
    let mut outcome = None;
    for attempt in 1..=4 {
        match slow_screen_attempt(burn) {
            Some(found) => {
                outcome = Some(found);
                break;
            }
            None if attempt == 4 => panic!("ни одна попытка не убедительна даже с нагрузкой {burn:?}"),
            None => {
                eprintln!("попытка {attempt}: нагрузка кончилась раньше прохода; повтор с вдвое длинной");
                burn *= 2;
            }
        }
    }
    let Some((file, ticks)) = outcome else {
        return;
    };
    assert_eq!(file.records_lost, 0);

    // Запись на КАЖДЫЙ тик, дошедший до бэкенда: ни один тик не пропал.
    let tick_records = file.of_kind("screen_tick");
    assert_eq!(
        u64::try_from(tick_records.len()).expect("число"),
        ticks,
        "по записи на каждый тик экрана"
    );
    let outcomes: Vec<&str> = tick_records
        .iter()
        .map(|record| record["outcome"].as_str().expect("исход — строка"))
        .collect();
    assert!(
        outcomes.contains(&"skipped_previous_present_pending"),
        "при занятом GPU экран пропускал такты с названной причиной: {outcomes:?}"
    );
    assert!(
        outcomes.iter().all(|outcome| [
            "presented",
            "deferred",
            "skipped_previous_present_pending",
            "skipped_screen_busy",
            "skipped_unchanged"
        ]
        .contains(outcome)),
        "других исходов в этом сценарии нет: {outcomes:?}"
    );
    assert!(
        tick_records.iter().all(|record| unsigned(record, "swapchain_gen") == 1),
        "цепочка одна: поколение 1"
    );

    // Показанные тики: номер показа есть всегда; кадр камеры — последний шаг, отправленный ДО этого тика (порядок
    // записей в файле = порядок отдачи одним потоком). Кадры растут, но не прыгают назад.
    let mut last_step_seq: Option<u64> = None;
    let mut previous_shown: Option<u64> = None;
    let mut shown_ticks = 0;
    for line in &file.lines {
        match line["k"].as_str() {
            Some("video_step") if line["outcome"] == "submitted" => last_step_seq = Some(unsigned(line, "seq")),
            Some("screen_tick") if matches!(line["outcome"].as_str(), Some("presented" | "deferred")) => {
                assert!(line["present_id"].is_u64(), "показ без номера: {line}");
                if let Some(shown) = line.get("shown_seq").and_then(Value::as_u64) {
                    shown_ticks += 1;
                    assert_eq!(
                        Some(shown),
                        last_step_seq,
                        "тик показал кадр {shown}, а последний отправленный до него шаг — {last_step_seq:?}: {line}"
                    );
                    assert!(
                        previous_shown.is_none_or(|previous| previous <= shown),
                        "показанный кадр не идёт назад: {previous_shown:?} -> {shown}"
                    );
                    assert!(line["shown_sensor_ns"].is_i64(), "{line}");
                    previous_shown = Some(shown);
                }
            }
            Some("screen_tick") => {
                assert!(
                    line.get("present_id").is_none() && line.get("shown_seq").is_none(),
                    "пропущенный тик не несёт ни показа, ни кадра: {line}"
                );
            }
            _ => {}
        }
    }
    assert!(shown_ticks >= 1, "хотя бы один показ назвал кадр камеры");
    let step_seqs: BTreeSet<u64> = file
        .of_kind("video_step")
        .iter()
        .map(|step| unsigned(step, "seq"))
        .collect();
    for record in tick_records.iter().filter_map(|record| record.get("shown_seq")) {
        assert!(
            step_seqs.contains(&record.as_u64().expect("номер")),
            "показанный кадр {record} есть среди шагов видео"
        );
    }
    // Реальные времена показа на headless WSI не приходят (display timing нет): число записей только сообщается.
    eprintln!(
        "screen_presented на PC-стенде: {} записей из {} показов",
        file.of_kind("screen_presented").len(),
        shown_ticks
    );
}

#[test]
fn a_switched_off_journal_changes_neither_the_file_nor_the_loss_counters_of_the_same_scenario() {
    const FRAMES: usize = 30;
    // Те же детерминированные сценарии: без потерь и с кодером, занятым дольше очереди.
    let scenarios: [(&str, Scenario); 2] = [
        ("steady", |journal| steady_run(journal, FRAMES)),
        ("busy", |journal| busy_encoder_run(journal, FRAMES, 1, 14)),
    ];
    for (name, scenario) in scenarios {
        let recording = JournalProbe::recording(name);
        let Some(with_journal) = scenario(recording.sink()) else {
            return;
        };
        let file = recording.finish();
        assert!(!file.lines.is_empty(), "{name}: включённый журнал пишет");

        let switched_off = JournalProbe::switched_off(name);
        assert!(
            !switched_off.sink().is_base_active(),
            "{name}: приёмник выключенного журнала неактивен"
        );
        let Some(without_journal) = scenario(switched_off.sink()) else {
            return;
        };
        assert_eq!(
            switched_off.files_in_directory(),
            0,
            "{name}: выключенный журнал не создал ни одного файла"
        );
        assert_eq!(
            without_journal.presented, with_journal.presented,
            "{name}: кодер получил те же кадры под теми же номерами показов"
        );
        assert_eq!(
            without_journal.deterministic_counters(),
            with_journal.deterministic_counters(),
            "{name}: счётчики кадров и потерь те же"
        );
    }
}

#[test]
fn a_stop_whose_boundary_frame_never_arrives_journals_one_stop_tail_timeout() {
    const FRAMES: usize = 6;
    let probe = JournalProbe::recording("stop-tail");
    let Some(mut stand) = RecordingStand::start(probe.sink(), FRAMES) else {
        return;
    };
    for index in 0..FRAMES {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
    // Стоп с границей, которой не будет: хвост ждёт срока (200 мс реального времени) и закрывается по нему.
    assert_eq!(
        stand
            .bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::DetachEncoder {
                ends_at: RecordBoundary::from_nanos(frame_timestamp(1_000)),
            }),
        VideoProbeCommandOutcome::Applied
    );
    stand.wake();
    std::thread::sleep(Duration::from_millis(260));
    stand.wake();
    video_path_rig::disarm_and_settle(&mut stand.bench.backend);
    stand.bench.finish();
    let file = probe.finish();
    assert_eq!(
        file.events("stop_tail_timeout").len(),
        1,
        "срок хвоста истёк один раз: {:?}",
        file.lines
    );
}

#[test]
fn a_camera_stream_that_goes_away_during_the_recording_is_journaled_once_as_an_action() {
    const FRAMES: usize = 6;
    let probe = JournalProbe::recording("stream-inactive");
    let Some(mut stand) = RecordingStand::start(probe.sink(), FRAMES) else {
        return;
    };
    for index in 0..FRAMES {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
    stand.bench.stream.producer().end_stream(stand.bench.epoch);
    for _ in 0..3 {
        stand.wake();
    }
    video_path_rig::disarm_and_settle(&mut stand.bench.backend);
    stand.bench.finish();
    let file = probe.finish();
    assert_eq!(
        file.actions("camera_stream_inactive").len(),
        1,
        "уход потока отмечен один раз, повторные пробуждения его не множат: {:?}",
        file.lines
    );
}
