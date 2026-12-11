//! Показ экрана «после готовности GPU» и событие «GPU закончил» на настоящем `VulkanDisplayBackend` (RADV, headless;
//! пакет P3b сессии video 11a).
//!
//! GPU «долго занят» моделируется настоящей работой GPU (многократная заливка большого буфера, `GpuBurner`),
//! отправленной в ту же очередь без ожидания: шаги видео и кадры экрана встают за ней.
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * при занятом GPU поток не блокируется (каждый проход быстрый), экран пропускает такты с отдельной причиной,
//!   `vkQueuePresentKHR` экрана не вызывается; после конца нагрузки показ экрана уходит, время «сабмит -> показ» это
//!   видно, а все кадры файла дошли без потерь;
//! * значение `immediately_after_submit` целиком работает: показ идёт сразу, пропусков «показ не ушёл» нет;
//! * в фото-режиме (видеопуть не взведён) показ всегда немедленный, откладывать нечего;
//! * завершение шагов видео будит поток событием: кадр уходит кодеру на первом же пробуждении после события, без
//!   тика, без следующего кадра камеры и без опроса.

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
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::one_shot_queue::{OneShotSubmitter, SubmittedWork, WorkStatus};
use render_loop::backend::DisplayBackend;
use render_loop::config::{
    DisplayColorConfig, DisplayPresentTiming, RenderLoopConfig, VideoPathAbConfig, ViewfinderConfig, WhiteBalanceConfig,
};
use render_loop::path_timing::{BackendPathTiming, GpuWakeMode};
use render_loop::thread::{RenderWake, WakeTarget};
use render_loop::viewfinder::{
    RecordBoundary, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeTargetExtent,
};
use video_contract::VideoFps;
use video_path_rig::{EncoderLog, RecordingSink, arm_and_attach_sink, arm_spec, stop_and_disarm};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
const WAKE_SPACING: Duration = Duration::from_millis(4);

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

fn spec_60() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::LegacyViewfinderUpscale,
    )
}

fn path_timing(bench: &mut ViewfinderBench) -> BackendPathTiming {
    bench.backend.diagnostics().video_path_timing
}

/// «Занятый GPU»: настоящая работа GPU заданной длительности (заливка большого буфера много раз), отправленная в ту
/// же очередь без ожидания. Более поздние сабмиты (шаги видео, кадры экрана) встают в очередь за ней, как за
/// тяжёлым кадром на нагруженном телефоне. Ворота на ожидании семафора здесь не годятся: драйвер откладывает
/// такие сабмиты на уровне CPU, и экспорт release-fence шага блокировал бы поток, чего с реальной нагрузкой нет.
struct GpuBurner {
    submitter: OneShotSubmitter,
    buffer: DeviceBuffer,
    fill_duration: Duration,
    /// Последняя отправленная работа: по ней стенд узнаёт, идёт ли нагрузка до сих пор.
    last_work: Option<SubmittedWork>,
}

const BURNER_BUFFER_BYTES: u64 = 256 * 1024 * 1024;

impl GpuBurner {
    /// Создаёт нагрузку и замеряет, сколько GPU занимает одна заливка (калибровка под конкретный GPU).
    fn new(bench: &ViewfinderBench) -> Self {
        let context = bench.backend.context();
        let mut burner = Self {
            submitter: OneShotSubmitter::new(context, 2).expect("очередь"),
            buffer: DeviceBuffer::new(context, BURNER_BUFFER_BYTES).expect("буфер"),
            fill_duration: Duration::from_millis(1),
            last_work: None,
        };
        const CALIBRATION_FILLS: u32 = 16;
        let started = Instant::now();
        burner.submit_fills(CALIBRATION_FILLS);
        burner.finish();
        burner.fill_duration = (started.elapsed() / CALIBRATION_FILLS).max(Duration::from_micros(100));
        burner
    }

    fn submit_fills(&mut self, fills: u32) {
        let buffer = &self.buffer;
        let work = self
            .submitter
            .submit::<gpu_vulkan::error::GpuError>(Vec::new(), |command_buffer| {
                for _ in 0..fills {
                    buffer.record_clear_for_compute(command_buffer, BURNER_BUFFER_BYTES)?;
                }
                Ok(())
            })
            .expect("отправка нагрузки");
        self.last_work = Some(work);
    }

    /// Идёт ли нагрузка прямо сейчас (неблокирующий опрос fence). Нагрузка одна на очередь и не возобновляется: если
    /// ответ «идёт», то она шла на всём отрезке времени ДО этого опроса. На этом держатся все утверждения «пока GPU
    /// занят»: стенд проверяет не «прошло столько-то миллисекунд», а наблюдаемый факт, что нагрузка не кончилась.
    fn is_still_running(&mut self) -> bool {
        self.last_work
            .as_ref()
            .is_some_and(|work| matches!(self.submitter.poll(work), WorkStatus::Pending))
    }

    /// Ставит в очередь GPU работу примерно на `duration` и сразу возвращается.
    fn hold_gpu_for(&mut self, duration: Duration) {
        let fills = u32::try_from((duration.as_nanos() / self.fill_duration.as_nanos()).max(1)).expect("число");
        self.submit_fills(fills);
    }

    /// Ждёт конца нагрузки.
    fn finish(&mut self) {
        self.submitter
            .drain(Duration::from_secs(30))
            .expect("нагрузка закончилась");
    }
}

/// Взведённый стенд: кодер-приёмник подключён, прогрев пройден (первый шаг компилирует пайплайны — сотни мс).
struct ArmedBench {
    bench: ViewfinderBench,
    log: Arc<std::sync::Mutex<EncoderLog>>,
    next_frame: usize,
    frame_index: u64,
    total_frames: usize,
}

const WARMUP_FRAMES: usize = 6;

impl ArmedBench {
    fn start(display_present: DisplayPresentTiming, total_frames: usize) -> Option<Self> {
        let mut bench =
            ViewfinderBench::start_with_prebuilt_import(&bench_config(display_present), neutral_gray(), total_frames)?;
        let (sink, log) = RecordingSink::new(bench.backend.context(), ENCODER_EXTENT, Vec::new());
        arm_and_attach_sink(
            &mut bench.backend,
            spec_60(),
            Box::new(sink),
            RecordBoundary::from_nanos(frame_timestamp(0)),
        );
        let mut armed = Self {
            bench,
            log,
            next_frame: 0,
            frame_index: 0,
            total_frames,
        };
        for _ in 0..WARMUP_FRAMES {
            armed.offer_next_frame();
            armed.pass();
            std::thread::sleep(WAKE_SPACING);
        }
        // Дать прогреву дойти до кодера: шаги завершаются, показы кодера и экрана отдаются.
        let target = WARMUP_FRAMES;
        let started = Instant::now();
        while armed.presented().len() < target && started.elapsed() < Duration::from_secs(10) {
            armed.pass();
            std::thread::sleep(WAKE_SPACING);
        }
        assert_eq!(armed.presented().len(), target, "прогрев дошёл до кодера");
        Some(armed)
    }

    fn offer_next_frame(&mut self) {
        let index = self.next_frame;
        offer(
            &self.bench.stream,
            self.bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &self.bench.returned,
        );
        self.next_frame += 1;
    }

    /// Один проход «потока»: шаги видео и кадр экрана. Возвращает, сколько он занял.
    fn pass(&mut self) -> Duration {
        let started = Instant::now();
        let now = render_loop::thread::MonotonicTimer::now(&render_loop::thread::SystemMonotonicTimer).expect("часы");
        self.bench.backend.run_video_steps(now);
        let _ = self.bench.backend.render_and_present(timing(self.frame_index));
        self.frame_index += 1;
        started.elapsed()
    }

    fn presented(&self) -> Vec<i64> {
        self.log
            .lock()
            .expect("log")
            .presented
            .iter()
            .map(|&(_, pts)| pts)
            .collect()
    }

    fn finish(mut self) {
        let last = frame_timestamp(self.total_frames - 1);
        stop_and_disarm(&mut self.bench.backend, RecordBoundary::from_nanos(last));
        self.bench.finish();
    }
}

/// Длина нагрузки первой попытки сценария «занятый GPU»; следующие попытки удваивают её (см. [`busy_gpu_scenario`]).
const BUSY_FOR: Duration = Duration::from_millis(300);
const BUSY_FRAMES: usize = 9;
/// Сколько попыток сценарий «занятый GPU» делает, прежде чем объявить провал.
const BUSY_GPU_ATTEMPTS: u32 = 4;
/// Сколько ждать, пока кадры дойдут до кодера после конца нагрузки: защита от зависания, а не проверяемый срок.
const CATCH_UP_LIMIT: Duration = Duration::from_secs(30);

/// Что сценарий «занятый GPU» снял, пока нагрузка ЗАВЕДОМО шла (каждое значение проверено опросом нагрузки после
/// чтения), и что — после её конца.
struct BusyGpuRun {
    /// Сводка измерителя до нагрузки.
    before: BackendPathTiming,
    /// Сводка измерителя, снятая при идущей нагрузке.
    busy: BackendPathTiming,
    /// Сколько кадров получил кодер, пока нагрузка шла.
    encoder_frames_while_busy: usize,
    /// Столько нагрузка ЗАВЕДОМО шла после первого прохода: показ первого кадра экрана не мог уйти раньше её конца.
    busy_after_first_pass: Duration,
}

/// Одна попытка: занимает GPU на `burn`, подаёт кадры камеры по 60 к/с и пробуждает поток, пока нагрузка идёт, потом
/// ждёт конца нагрузки и доводит всё до кодера.
///
/// `None` — попытка НЕ УБЕДИТЕЛЬНА: нагрузка кончилась раньше, чем стенд успел что-либо проверить. Так бывает в двух
/// случаях, которые по времени не различить: машина так занята, что поток стенда не получил процессор на срок
/// нагрузки, или поток рендера действительно ждал GPU и вернулся только после конца нагрузки. Различает их
/// повторение с удвоенной нагрузкой ([`busy_gpu_scenario`]): первая причина проходит, вторая остаётся.
fn attempt_busy_gpu(armed: &mut ArmedBench, burn: Duration) -> Option<BusyGpuRun> {
    let before = path_timing(&mut armed.bench);
    let mut burner = GpuBurner::new(&armed.bench);
    burner.hold_gpu_for(burn);
    let mut first_pass_done: Option<Instant> = None;
    for _ in 0..BUSY_FRAMES {
        armed.offer_next_frame();
        armed.pass();
        // Проход вернулся, а нагрузка ещё идёт: поток не стоял ни на acquire, ни на показе, ни на шаге.
        if !burner.is_still_running() {
            burner.finish();
            return None;
        }
        first_pass_done.get_or_insert_with(Instant::now);
        std::thread::sleep(Duration::from_millis(16));
    }
    // Чтение наблюдаемого, затем проверка, что нагрузка шла и в момент чтения (она не возобновляется).
    let busy = path_timing(&mut armed.bench);
    let encoder_frames_while_busy = armed.presented().len();
    let checked_at = Instant::now();
    if !burner.is_still_running() {
        burner.finish();
        return None;
    }
    let busy_after_first_pass =
        first_pass_done.map_or(Duration::ZERO, |done| checked_at.saturating_duration_since(done));
    burner.finish();
    let target = WARMUP_FRAMES + BUSY_FRAMES;
    let started = Instant::now();
    while armed.presented().len() < target && started.elapsed() < CATCH_UP_LIMIT {
        armed.pass();
        std::thread::sleep(WAKE_SPACING);
    }
    Some(BusyGpuRun {
        before,
        busy,
        encoder_frames_while_busy,
        busy_after_first_pass,
    })
}

/// Сценарий «занятый GPU» на свежем взведённом стенде. Неубедительную попытку ([`attempt_busy_gpu`]) повторяет с
/// нагрузкой вдвое длиннее: это не «повторять до зелёного», а ответ на ОБНАРУЖЕННОЕ вмешательство, причём каждый
/// повтор печатается. Если убедительной попытки так и нет, тест падает: поток рендера, ждущий GPU, ломает каждую
/// попытку при любой длине нагрузки, и такой дефект не маскируется. `None` — GPU пропущен осознанно.
fn busy_gpu_scenario(display_present: DisplayPresentTiming) -> Option<(ArmedBench, BusyGpuRun)> {
    let mut burn = BUSY_FOR;
    for attempt in 1..=BUSY_GPU_ATTEMPTS {
        let mut armed = ArmedBench::start(display_present, WARMUP_FRAMES + BUSY_FRAMES)?;
        if let Some(run) = attempt_busy_gpu(&mut armed, burn) {
            return Some((armed, run));
        }
        eprintln!(
            "попытка {attempt} из {BUSY_GPU_ATTEMPTS}: нагрузка на {burn:?} кончилась раньше, чем стенд что-либо проверил \
             (машина занята или поток ждал GPU); повтор с нагрузкой вдвое длиннее"
        );
        armed.finish();
        burn *= 2;
    }
    panic!(
        "ни одна из {BUSY_GPU_ATTEMPTS} попыток не убедительна даже с нагрузкой {:?}: проход потока рендера возвращался только \
         после конца нагрузки GPU, то есть поток ждал GPU",
        burn / 2
    );
}

#[test]
fn a_busy_gpu_does_not_block_the_thread_the_screen_skips_ticks_and_every_frame_still_reaches_the_file() {
    // Сценарий убедителен, только если каждый проход потока вернулся, пока нагрузка GPU ещё шла: поток не стоял ни на
    // acquire, ни на показе, ни на шаге (иначе он вернулся бы после конца нагрузки, и попытка отвергается).
    let Some((mut armed, run)) = busy_gpu_scenario(DisplayPresentTiming::AfterGpuDone) else {
        return;
    };
    let BusyGpuRun {
        before,
        busy,
        encoder_frames_while_busy,
        busy_after_first_pass,
    } = run;

    // Экран пропускал такты с отдельной причиной «предыдущий кадр ещё не отдан».
    let skipped = busy.display_frame_cpu.ticks_skipped_previous_present_pending
        - before.display_frame_cpu.ticks_skipped_previous_present_pending;
    assert!(
        skipped >= 3,
        "такты при занятом GPU пропускаются с причиной «показ не ушёл»: {skipped}"
    );
    // vkQueuePresentKHR экрана до конца работы GPU не вызывался (допускается один показ, отложенный до нагрузки).
    let presents_while_busy =
        busy.display_frame_cpu.queue_present.samples - before.display_frame_cpu.queue_present.samples;
    assert!(
        presents_while_busy <= 1,
        "показ экрана ушёл при занятом GPU {presents_while_busy} раз"
    );
    assert_eq!(
        encoder_frames_while_busy, WARMUP_FRAMES,
        "пока GPU занят, кодер не получает новых кадров"
    );

    // После конца нагрузки всё доходит: показ экрана ушёл и его ожидание видно в измерителе. Нижняя граница ожидания
    // — не число «из головы», а время, которое нагрузка заведомо шла после первого прохода: показ первого кадра
    // экрана отдан не раньше её конца.
    let after = path_timing(&mut armed.bench);
    let waited = after.display_frame_cpu.submit_to_present;
    assert!(
        waited.max >= busy_after_first_pass,
        "показ экрана ждал конца нагрузки (не меньше {busy_after_first_pass:?}), а в измерителе максимум {:?}",
        waited.max
    );
    let expected: Vec<i64> = (0..WARMUP_FRAMES + BUSY_FRAMES).map(frame_timestamp).collect();
    assert_eq!(armed.presented(), expected, "все кадры файла дошли, ни один не потерян");
    let probe = armed.bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(
        probe.drops_camera_lost
            + probe.drops_queue_overflow
            + probe.drops_encoder_busy
            + probe.drops_render_not_live
            + probe.drops_encoder_error,
        0,
        "потерь нет: {probe:?}"
    );
    armed.finish();
}

#[test]
fn the_immediate_value_of_the_switch_presents_at_submit_and_never_defers_or_skips_for_it() {
    let Some((mut armed, run)) = busy_gpu_scenario(DisplayPresentTiming::ImmediatelyAfterSubmit) else {
        return;
    };
    let BusyGpuRun { before, busy, .. } = run;
    let after = path_timing(&mut armed.bench);

    // Прежнее поведение целиком: показ идёт сразу после сабмита (QueuePresent считается), отложенного показа нет.
    assert_eq!(
        after.display_frame_cpu.submit_to_present.samples, 0,
        "при `immediately_after_submit` показ не откладывается"
    );
    assert_eq!(
        busy.display_frame_cpu.ticks_skipped_previous_present_pending
            - before.display_frame_cpu.ticks_skipped_previous_present_pending,
        0,
        "причины «показ не ушёл» при немедленном показе не бывает"
    );
    assert!(
        after.display_frame_cpu.queue_present.samples > before.display_frame_cpu.queue_present.samples,
        "показы экрана идут вызовом при сабмите"
    );
    assert_eq!(
        after.switches.display_present,
        DisplayPresentTiming::ImmediatelyAfterSubmit,
        "значение переключателя видно в статусе"
    );
    let expected: Vec<i64> = (0..WARMUP_FRAMES + BUSY_FRAMES).map(frame_timestamp).collect();
    assert_eq!(armed.presented(), expected, "файл полный и в этом режиме");
    armed.finish();
}

#[test]
fn in_photo_mode_the_screen_is_always_presented_immediately_even_with_the_deferred_value() {
    let config = bench_config(DisplayPresentTiming::AfterGpuDone);
    let Some(mut bench) = ViewfinderBench::start(&config, neutral_gray(), 12) else {
        return;
    };
    // Видеопуть не взведён: PHOTO. Кадры камеры идут на экран, показ уходит сразу.
    for (frame_index, index) in (0_u64..12).zip(0_usize..) {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &bench.returned,
        );
        let _ = bench.backend.render_and_present(timing(frame_index));
        std::thread::sleep(WAKE_SPACING);
    }
    let timing_status = bench.backend.diagnostics().video_path_timing;
    assert_eq!(
        timing_status.display_frame_cpu.submit_to_present.samples, 0,
        "в фото-режиме показ не откладывается"
    );
    assert!(
        timing_status.display_frame_cpu.queue_present.samples >= 6,
        "показы экрана идут вызовом при сабмите: {}",
        timing_status.display_frame_cpu.queue_present.samples
    );
    assert_eq!(
        timing_status.display_frame_cpu.ticks_skipped_previous_present_pending,
        0
    );
    assert_eq!(
        timing_status.switches.display_present,
        DisplayPresentTiming::AfterGpuDone,
        "переключатель остался прежним: PHOTO его просто не применяет"
    );
    bench.finish();
}

/// Цель пробуждения, считающая будильники.
struct CountingTarget(AtomicU64);

impl WakeTarget for CountingTarget {
    fn wake(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn a_finished_video_step_wakes_the_thread_by_event_and_the_frame_reaches_the_encoder_with_no_tick_and_no_polling() {
    let Some(mut armed) = ArmedBench::start(DisplayPresentTiming::AfterGpuDone, WARMUP_FRAMES + 6) else {
        return;
    };
    let target = Arc::new(CountingTarget(AtomicU64::new(0)));
    let wake = RenderWake::new(vec![Arc::clone(&target) as Arc<dyn WakeTarget>]);
    wake.note_video_workload(render_loop::viewfinder::VideoWorkload::Armed);
    armed.bench.backend.attach_render_wake(wake.clone());
    assert_eq!(
        path_timing(&mut armed.bench).gpu_wake,
        GpuWakeMode::Event,
        "ожидатель завершений GPU запущен: опроса по таймеру нет"
    );

    for round in 0..6 {
        let presented_before = armed.presented().len();
        let wakes_before = target.0.load(Ordering::SeqCst);
        armed.offer_next_frame();
        // Только шаги видео: ни тика экрана, ни следующего кадра камеры. Шаг уходит на GPU.
        let now = render_loop::thread::MonotonicTimer::now(&render_loop::thread::SystemMonotonicTimer).expect("часы");
        armed.bench.backend.run_video_steps(now);
        // Событие «GPU закончил» приходит само.
        let waited = Instant::now();
        let mut gpu_done_seen = false;
        while !gpu_done_seen && waited.elapsed() < Duration::from_secs(5) {
            gpu_done_seen = wake.take_causes().gpu_done;
            std::thread::sleep(Duration::from_micros(200));
        }
        assert!(
            gpu_done_seen && target.0.load(Ordering::SeqCst) > wakes_before,
            "раунд {round}: завершение шага не разбудило поток событием «GPU закончил»"
        );
        // На первом же пробуждении после события кадр уходит кодеру.
        let now = render_loop::thread::MonotonicTimer::now(&render_loop::thread::SystemMonotonicTimer).expect("часы");
        armed.bench.backend.run_video_steps(now);
        assert_eq!(
            armed.presented().len(),
            presented_before + 1,
            "раунд {round}: кадр обязан уйти кодеру на пробуждении по событию GPU"
        );
    }
    armed.finish();
}

#[test]
fn the_thread_polls_gpu_completion_only_when_no_wake_handle_exists_and_the_status_says_which_mode_is_active() {
    use render_loop::viewfinder::VideoGpuWatch;

    // Без пульта потока (стенд без потока рендера): событий нет, бэкенд просит опрос, статус называет причину.
    let Some(mut polled) = ArmedBench::start(DisplayPresentTiming::AfterGpuDone, WARMUP_FRAMES + 2) else {
        return;
    };
    let mut burner = GpuBurner::new(&polled.bench);
    burner.hold_gpu_for(Duration::from_millis(200));
    polled.offer_next_frame();
    let now = render_loop::thread::MonotonicTimer::now(&render_loop::thread::SystemMonotonicTimer).expect("часы");
    polled.bench.backend.run_video_steps(now);
    assert_eq!(
        polled.bench.backend.video_gpu_watch(),
        VideoGpuWatch::WorkInFlightPolled,
        "без пульта потока завершение GPU замечается опросом"
    );
    assert_eq!(path_timing(&mut polled.bench).gpu_wake, GpuWakeMode::NotAttached);
    burner.finish();
    polled.finish();

    // С пультом: работа в полёте, но опрос не нужен, статус — «event».
    let Some(mut evented) = ArmedBench::start(DisplayPresentTiming::AfterGpuDone, WARMUP_FRAMES + 2) else {
        return;
    };
    let wake = RenderWake::new(vec![Arc::new(CountingTarget(AtomicU64::new(0))) as Arc<dyn WakeTarget>]);
    wake.note_video_workload(render_loop::viewfinder::VideoWorkload::Armed);
    evented.bench.backend.attach_render_wake(wake);
    let mut burner = GpuBurner::new(&evented.bench);
    burner.hold_gpu_for(Duration::from_millis(200));
    evented.offer_next_frame();
    let now = render_loop::thread::MonotonicTimer::now(&render_loop::thread::SystemMonotonicTimer).expect("часы");
    evented.bench.backend.run_video_steps(now);
    assert_eq!(
        evented.bench.backend.video_gpu_watch(),
        VideoGpuWatch::WorkInFlightEventDriven,
        "с ожидателем завершений опрос по таймеру не нужен"
    );
    assert_eq!(path_timing(&mut evented.bench).gpu_wake, GpuWakeMode::Event);
    burner.finish();
    evented.finish();
}

#[test]
fn a_screen_frame_waiting_for_the_gpu_keeps_the_thread_watching_even_when_no_video_step_is_in_flight() {
    use render_loop::viewfinder::VideoGpuWatch;

    let Some(mut armed) = ArmedBench::start(DisplayPresentTiming::AfterGpuDone, WARMUP_FRAMES + 2) else {
        return;
    };
    let wake = RenderWake::new(vec![Arc::new(CountingTarget(AtomicU64::new(0))) as Arc<dyn WakeTarget>]);
    wake.note_video_workload(render_loop::viewfinder::VideoWorkload::Armed);
    armed.bench.backend.attach_render_wake(wake);
    // Всё прежнее закончено: шагов в полёте нет, показ экрана отдан.
    settle_until_nothing_in_flight(&mut armed);

    // GPU занят, кадр камеры не подаётся (шага нет), тик экрана рисует и откладывает показ.
    let mut burner = GpuBurner::new(&armed.bench);
    burner.hold_gpu_for(Duration::from_millis(200));
    let outcome = armed.bench.backend.render_and_present(timing(armed.frame_index));
    assert_ne!(
        outcome,
        render_loop::backend::PresentOutcome::TimedOut,
        "тик экрана при свободном слоте не пропускается"
    );
    assert_eq!(
        armed.bench.backend.video_gpu_watch(),
        VideoGpuWatch::WorkInFlightEventDriven,
        "кадр экрана ждёт GPU: поток обязан заметить конец его работы по событию"
    );
    burner.finish();
    // После конца работы показ уходит на ближайшем пробуждении, и наблюдать больше нечего.
    settle_until_nothing_in_flight(&mut armed);
    armed.finish();
}

/// Будит бэкенд, пока он не скажет «ждать от GPU нечего» (показ экрана отдан, шаги собраны); до 5 с.
fn settle_until_nothing_in_flight(armed: &mut ArmedBench) {
    use render_loop::viewfinder::VideoGpuWatch;
    let started = Instant::now();
    while armed.bench.backend.video_gpu_watch() != VideoGpuWatch::NothingInFlight
        && started.elapsed() < Duration::from_secs(5)
    {
        let now = render_loop::thread::MonotonicTimer::now(&render_loop::thread::SystemMonotonicTimer).expect("часы");
        armed.bench.backend.run_video_steps(now);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(armed.bench.backend.video_gpu_watch(), VideoGpuWatch::NothingInFlight);
}
