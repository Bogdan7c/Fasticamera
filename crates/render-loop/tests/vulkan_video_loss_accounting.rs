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
//!
//! # Как тесты не зависят от скорости машины
//! Потери здесь считаются ТОЧНО, а точная арифметика верна только тогда, когда поток рендера «успевает» между
//! событиями сценария. Скорость GPU и число повторных проходов стенда (показ экрана ждёт GPU, проход повторяется)
//! зависят от чужой нагрузки, поэтому ни паузы (`sleep`), ни номера вызовов `acquire`, ни настоящее время камеры
//! сценарий не задают. Вместо них:
//! * «поток застрял в показе» = за это время пришло N кадров камеры, а пробуждений не было (число кадров, не
//!   миллисекунды);
//! * «кодер занят» = ворота ([`EncoderBusyGate`]), которые тест закрывает и открывает между кадрами камеры;
//! * «поток успевает» = после пробуждения тест ждёт наблюдаемого состояния «очередь видоискателя пуста»
//!   ([`wake_until_viewfinder_queue_is_empty`]), а не фиксированного числа пробуждений.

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

use std::sync::{Arc, Mutex};

use raw_frame_stream::{RawFrameStreamConfig, VideoQueueDemand, ViewfinderPacing};
use render_loop::backend::DisplayBackend as _;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    RecordBoundary, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeSinkDiagnostics,
    VideoProbeTargetExtent,
};
use video_contract::VideoFps;
use video_path_rig::{
    EncoderBusyGate, EncoderLog, RecordingSink, arm_and_attach_sink, arm_spec, stop_and_disarm,
    wake_until_viewfinder_queue_is_empty,
};
use viewfinder_rig::{ViewfinderBench, flush_encoder_presents, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };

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

/// Медленный показ: поток рендера периодически застревает в `acquire`/`queue_present`, а камера в это время шлёт кадры.
///
/// Длительность застоя выражена числом кадров камеры, пришедших за него, а не миллисекундами: застой в 50 мс при
/// 60 к/с — это три кадра, и очередь переживает или не переживает именно их число.
#[derive(Clone, Copy)]
struct SlowDisplay {
    /// После каждого `every_wakes`-го пробуждения поток застревает в показе.
    every_wakes: u32,
    /// Сколько кадров камеры приходит за один застой (пробуждений за это время нет). К ним добавляется обычный кадр
    /// следующего тика: он тоже приходит ДО первого пробуждения после застоя.
    backlog_frames: usize,
    /// Медленный показ только на первых `until_wake` пробуждениях: хвост записи идёт без застоев (кадр границы стопа
    /// обязан дойти).
    until_wake: u32,
}

/// Сколько кадров стенд прогоняет синхронно до начала записи: первый шаг видео компилирует пайплайны (сотни мс), и
/// это холодный старт, а не то, что проверяют тесты ниже. Кадры прогрева лежат до границы старта.
const WARMUP_FRAMES: usize = 8;

/// Глубина очереди видеопути (`VideoDepth`): из конфига потока, а не число «из головы» в проверках потерь.
fn video_queue_depth() -> usize {
    usize::try_from(stream_config(VideoQueueDemand::VideoDepth).video_queue_depth_frames).expect("глубина очереди")
}

/// Стенд записи: бэкенд с подставным кодером и пробуждения потока рендера, которыми тест управляет по событиям
/// сценария (см. шапку файла).
struct RecordingStand {
    bench: ViewfinderBench,
    log: Arc<Mutex<EncoderLog>>,
    busy_gate: EncoderBusyGate,
    /// Номер следующего пробуждения (номер кадра показа в `FrameTiming`).
    next_wake: u64,
    /// Сколько кадров рассчитан весь сценарий (метка последнего кадра закрывает запись).
    total_frames: usize,
}

impl RecordingStand {
    /// Бэкенд, взвод и кодер; запись начинается с кадра `recording_starts_at_frame`. `None` — GPU пропущен осознанно.
    fn start(queue: VideoQueueDemand, total_frames: usize, recording_starts_at_frame: usize) -> Option<Self> {
        let mut bench = ViewfinderBench::start_with_stream_config(
            &bench_config(),
            neutral_gray(),
            total_frames,
            stream_config(queue),
        )?;
        let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
        let busy_gate = sink.busy_gate();
        arm_and_attach_sink(
            &mut bench.backend,
            spec_60(),
            Box::new(sink),
            RecordBoundary::from_nanos(frame_timestamp(recording_starts_at_frame)),
        );
        Some(Self {
            bench,
            log,
            busy_gate,
            next_wake: 0,
            total_frames,
        })
    }

    /// Камера присылает кадр номер `index` (метка сенсора — функция номера; номер кадра камеры — `index + 1`).
    fn camera_delivers(&self, index: usize) {
        offer(
            &self.bench.stream,
            self.bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &self.bench.returned,
        );
    }

    /// Одно пробуждение потока рендера: шаги видео по очереди и кадр показа.
    fn wake(&mut self) {
        self.bench.backend.render_with_video_steps(timing(self.next_wake));
        self.next_wake += 1;
    }

    /// Пробуждение и ожидание, пока поток разберёт очередь до конца («поток успевает за камерой»).
    fn wake_and_catch_up(&mut self) {
        self.wake();
        let Self { bench, next_wake, .. } = self;
        wake_until_viewfinder_queue_is_empty(&bench.stream, || {
            bench.backend.render_with_video_steps(timing(*next_wake));
            *next_wake += 1;
        });
    }

    /// Дописывает запись: поток разбирает очередь, GPU заканчивает отправленное, кодеру отдаются все готовые кадры.
    /// Затем снимает итог, останавливает запись на последнем кадре и освобождает стенд.
    fn finish(mut self) -> Recording {
        self.wake_and_catch_up();
        flush_encoder_presents(&mut self.bench.backend, frame_timestamp(self.total_frames));
        let probe = self.bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
        let steps_submitted = self
            .bench
            .backend
            .diagnostics()
            .video_path_timing
            .video_step_cpu
            .steps_submitted;
        let presented_pts = self
            .log
            .lock()
            .expect("log")
            .presented
            .iter()
            .map(|&(_, pts)| pts)
            .collect();
        stop_and_disarm(
            &mut self.bench.backend,
            RecordBoundary::from_nanos(frame_timestamp(self.total_frames - 1)),
        );
        self.bench.finish();
        Recording {
            presented_pts,
            probe,
            steps_submitted,
        }
    }
}

/// Запись, в которой камера шлёт кадры по одному на пробуждение, а `slow` периодически застревает в показе.
/// Запись начинается с кадра `WARMUP_FRAMES` и кончается на последнем; `frames` — всего кадров вместе с прогревом.
fn record_with_slow_display(queue: VideoQueueDemand, frames: usize, slow: SlowDisplay) -> Option<Recording> {
    let mut stand = RecordingStand::start(queue, frames, WARMUP_FRAMES)?;
    // Прогрев: кадры до границы старта идут по одному на пробуждение.
    for index in 0..WARMUP_FRAMES {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
    let mut next_frame = WARMUP_FRAMES;
    let mut wakes = 0_u32;
    while next_frame < frames {
        stand.camera_delivers(next_frame);
        next_frame += 1;
        stand.wake_and_catch_up();
        wakes += 1;
        if wakes <= slow.until_wake && wakes.is_multiple_of(slow.every_wakes) {
            // Поток застрял в показе: пробуждений нет, а камера шлёт кадры в очередь.
            for _ in 0..slow.backlog_frames.min(frames - next_frame) {
                stand.camera_delivers(next_frame);
                next_frame += 1;
            }
        }
    }
    Some(stand.finish())
}

#[test]
fn a_slow_display_does_not_cost_the_file_a_frame_with_the_deep_video_queue_but_does_with_the_photo_queue() {
    const RECORDED: usize = 90;
    const FRAMES: usize = WARMUP_FRAMES + RECORDED;
    // После каждого 4-го пробуждения (в начале записи) поток стоит в показе: за это время приходят 3 кадра камеры
    // (50 мс при 60 к/с).
    let slow = SlowDisplay {
        every_wakes: 4,
        backlog_frames: 3,
        until_wake: 40,
    };
    let Some(deep) = record_with_slow_display(VideoQueueDemand::VideoDepth, FRAMES, slow) else {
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
    let Some(shallow) = record_with_slow_display(VideoQueueDemand::PhotoDepth, FRAMES, slow) else {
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
    // Два застоя (после 20-го и 40-го пробуждений) по 12 кадров камеры (200 мс при 60 к/с) при очереди в 6 кадров;
    // кадр следующего тика приходит ещё до первого пробуждения после застоя, поэтому до пробуждения ждут 13 кадров.
    const STALLS: usize = 2;
    let slow = SlowDisplay {
        every_wakes: 20,
        backlog_frames: 12,
        until_wake: 40,
    };
    let Some(run) = record_with_slow_display(VideoQueueDemand::VideoDepth, FRAMES, slow) else {
        return;
    };
    // К началу каждого застоя очередь пуста («поток успевает»): из 13 ждущих кадров остаются самые новые, по глубине
    // очереди, остальные вытеснены. Число вытесненных точное, а не «не меньше».
    let evicted_per_stall = slow.backlog_frames + 1 - video_queue_depth();
    assert_eq!(
        run.probe.drops_queue_overflow,
        (STALLS * evicted_per_stall) as u64,
        "очередь в {} кадров не держит остановку в {} кадров (и кадр следующего тика): {:?}",
        video_queue_depth(),
        slow.backlog_frames,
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

/// Окно «кодер занят» в кадрах камеры: ворота кодера закрыты на `busy_frames` кадров начиная с кадра `first_busy_frame`
/// (кадры приходят, а картинок кодер не отдаёт).
#[derive(Clone, Copy)]
struct EncoderBusyWindow {
    first_busy_frame: usize,
    busy_frames: usize,
}

/// Запись без застоев показа: `frames` кадров, по одному на пробуждение; в окне `busy` кодер «занят».
fn record_with_busy_encoder(frames: usize, busy: EncoderBusyWindow) -> Option<Recording> {
    let mut stand = RecordingStand::start(VideoQueueDemand::VideoDepth, frames, 0)?;
    let busy_end = busy.first_busy_frame + busy.busy_frames;
    for index in 0..frames {
        if index == busy.first_busy_frame {
            stand.busy_gate.hold_encoder_busy();
        }
        if index == busy_end {
            // Кодер освободился до прихода следующего кадра: поток успевает разобрать накопленное, не получив лишнего.
            stand.busy_gate.release_encoder();
            stand.wake_and_catch_up();
        }
        stand.camera_delivers(index);
        if (busy.first_busy_frame..busy_end).contains(&index) {
            // Кодер занят: поток просыпается, но разобрать очередь не может — кадры копятся.
            stand.wake();
        } else {
            stand.wake_and_catch_up();
        }
    }
    Some(stand.finish())
}

#[test]
fn an_encoder_busy_for_fewer_wakes_than_the_queue_depth_loses_no_frame_and_wastes_no_gpu() {
    const FRAMES: usize = 24;
    // Кадры 2..=4 приходят, пока кодер занят: три кадра подряд кодер не отдаёт картинку (3 <= глубины очереди 6).
    let busy = EncoderBusyWindow {
        first_busy_frame: 2,
        busy_frames: 3,
    };
    assert!(busy.busy_frames <= video_queue_depth());
    let Some(run) = record_with_busy_encoder(FRAMES, busy) else {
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
    run.assert_balanced(FRAMES, "кодер занят 3 кадра");
}

#[test]
fn an_encoder_busy_for_more_wakes_than_the_queue_depth_loses_the_oldest_frames_as_encoder_busy_with_no_gpu_spent() {
    const FRAMES: usize = 30;
    // Кадры 1..=14 приходят, пока кодер занят: 14 кадров подряд кодер не отдаёт картинку (14 > глубины очереди 6).
    let busy = EncoderBusyWindow {
        first_busy_frame: 1,
        busy_frames: 14,
    };
    let Some(run) = record_with_busy_encoder(FRAMES, busy) else {
        return;
    };
    let lost = (FRAMES - run.presented_pts.len()) as u64;
    // К началу окна очередь пуста («поток успевает»): из 14 ждущих кадров остаются самые новые, по глубине очереди,
    // остальные вытеснены как «кодер занят». Число точное.
    let expected_lost = (busy.busy_frames - video_queue_depth()) as u64;
    assert_eq!(
        lost,
        expected_lost,
        "{} ждущих кадров в очереди из {}: вытеснено ровно {expected_lost}, потеряно {lost}",
        busy.busy_frames,
        video_queue_depth()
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
    // Запись начинается с кадра BEFORE_START; предыдущие 12 приходят, пока поток рендера не просыпается.
    let Some(mut stand) = RecordingStand::start(VideoQueueDemand::VideoDepth, frames, BEFORE_START) else {
        return;
    };
    for index in 0..BEFORE_START {
        stand.camera_delivers(index);
    }
    for index in BEFORE_START..frames {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
    let run = stand.finish();

    assert_eq!(
        run.probe.queue_overflow_outside_recording,
        (BEFORE_START + 1 - video_queue_depth()) as u64,
        "13 кадров пришли до первого пробуждения в очередь из 6: вытеснено 7 самых старых, все до границы старта: {:?}",
        run.probe
    );
    assert_eq!(run.probe.drops_queue_overflow, 0, "в запись вытеснение не попало");
    let recorded: Vec<i64> = (BEFORE_START..frames).map(frame_timestamp).collect();
    assert_eq!(
        run.presented_pts, recorded,
        "в файле ровно кадры от границы старта, ни один не потерян"
    );
    assert_eq!(run.lost_total(), 0);
    run.assert_balanced(RECORDED, "вытеснение до старта");
}

#[test]
fn a_camera_gap_is_counted_as_camera_loss_next_to_the_file_and_the_sum_balances() {
    const FRAMES: usize = 24;
    // Камера не донесла кадры 8, 9 и 10: метки сенсора идут дальше, номера кадров камеры тоже.
    const GAP: std::ops::Range<usize> = 8..11;
    let Some(mut stand) = RecordingStand::start(VideoQueueDemand::VideoDepth, FRAMES, 0) else {
        return;
    };
    for index in 0..FRAMES {
        if !GAP.contains(&index) {
            stand.camera_delivers(index);
        }
        stand.wake_and_catch_up();
    }
    let run = stand.finish();

    let expected: Vec<i64> = (0..FRAMES)
        .filter(|index| !GAP.contains(index))
        .map(frame_timestamp)
        .collect();
    assert_eq!(run.presented_pts, expected, "в файле все доставленные кадры");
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
