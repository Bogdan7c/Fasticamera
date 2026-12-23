//! Отложенный показ картинок кодера: учёт кормления идёт в момент сабмита, а `vkQueuePresentKHR` — только после
//! завершения шага на GPU. Подставной приёмник считает вызовы показа и сообщает, что именно показано.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ash::vk::{self, Handle};
use camera_contract::ids::LensFacing;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::video_encoder_target::{AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderError};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::time_source::{SystemTimeSource, TimeSource};
use video_contract::VideoFps;

use super::super::image_reservation::ImageReservation;
use super::*;
use crate::viewfinder::{RecordBoundary, VideoProbeTargetExtent};

pub(super) const PERIOD: i64 = 16_666_666;
pub(super) const BASE: i64 = 1_000_000_000;

/// Что видел подставной приёмник.
#[derive(Debug, Default)]
pub(super) struct SinkLog {
    /// `(present_id, pts)` каждого вызова `queue_present` в порядке вызовов.
    pub(super) presented: Vec<(u32, i64)>,
    /// Сколько раз приёмник пометили «висящим семафором».
    tainted: u32,
    /// Сколько раз вызвали `detach`.
    detached: u32,
    /// Сколько раз спросили картинку кодера (`acquire_nonblocking`).
    acquire_calls: u32,
    /// В какие картинки (`image_index`) записывались копии кадров.
    composed_into: Vec<u32>,
}

/// Приёмник без GPU: `queue_present` падает на номерах из `fail_present_ids`.
struct FakeSink {
    log: Arc<Mutex<SinkLog>>,
    fail_present_ids: Vec<u32>,
    /// Кодер держит все картинки: каждый `acquire` отвечает `Busy`.
    always_busy: bool,
}

impl VideoProbeSinkBackend for FakeSink {
    fn target_extent(&self) -> VideoProbeTargetExtent {
        VideoProbeTargetExtent { width: 64, height: 64 }
    }

    fn display_timing_supported(&self) -> bool {
        true
    }

    fn acquire_nonblocking(&mut self, lane: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        let mut log = self.log.lock().expect("журнал приёмника");
        log.acquire_calls += 1;
        if self.always_busy {
            return Ok(VideoEncoderAcquire::Busy);
        }
        // Номер картинки = номер вызова: по нему видно, какая именно картинка досталась копии.
        Ok(VideoEncoderAcquire::Ready(AcquiredEncoderImage {
            image_index: log.acquire_calls,
            frame_slot: lane,
            acquire_semaphore: vk::Semaphore::from_raw(0),
            render_finished_semaphore: vk::Semaphore::from_raw(0),
        }))
    }

    fn record_compose(
        &mut self,
        _command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        _source: SampledImageView,
        _source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.log
            .lock()
            .expect("журнал приёмника")
            .composed_into
            .push(acquired.image_index);
        Ok(())
    }

    fn collect_slot(&mut self, _lane: usize) -> Result<(), GpuError> {
        Ok(())
    }

    fn queue_present(
        &mut self,
        _acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        self.log
            .lock()
            .expect("журнал приёмника")
            .presented
            .push((present_id, sensor_timestamp_ns));
        if self.fail_present_ids.contains(&present_id) {
            return Err(VideoEncoderError::Gpu(GpuError::InvalidState {
                what: "показ отклонён подставным приёмником".to_owned(),
            }));
        }
        Ok(())
    }

    fn mark_acquire_tainted(&mut self) {
        self.log.lock().expect("журнал приёмника").tainted += 1;
    }

    fn detach(self: Box<Self>) -> Result<(), String> {
        self.log.lock().expect("журнал приёмника").detached += 1;
        Ok(())
    }
}

pub(super) fn session(fail_present_ids: Vec<u32>) -> (EncoderSession, Arc<Mutex<SinkLog>>) {
    session_with(fail_present_ids, false)
}

pub(super) fn session_with(fail_present_ids: Vec<u32>, always_busy: bool) -> (EncoderSession, Arc<Mutex<SinkLog>>) {
    let log = Arc::new(Mutex::new(SinkLog::default()));
    let sink = FakeSink {
        log: Arc::clone(&log),
        fail_present_ids,
        always_busy,
    };
    let feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    (
        EncoderSession::new(Box::new(sink), feed, SystemTimeSource::shared()),
        log,
    )
}

pub(super) fn step(index: usize) -> StepSlot {
    StepSlot {
        index,
        resource_slot: 3 + index,
    }
}

/// Кадр основной копии: метка сенсора = `BASE + number * PERIOD`.
pub(super) fn primary(number: i64) -> PendingEncoderFrame {
    let ts = BASE + number * PERIOD;
    PendingEncoderFrame {
        acquired: AcquiredEncoderImage {
            image_index: number as u32,
            frame_slot: 0,
            acquire_semaphore: vk::Semaphore::from_raw(0),
            render_finished_semaphore: vk::Semaphore::from_raw(0),
        },
        pts_ns: ts,
        copy: EncoderCopy::Primary,
        frame: Some(FeedFrame {
            sensor_ts_ns: ts,
            facing: LensFacing::Back,
            stream: 1,
        }),
        sequence: Some(number as u64),
        used_pip: false,
        arrived_at: None,
        acquire_wait_stage: super::COMPOSE_ACQUIRE_WAIT_STAGE,
    }
}

/// Планирует кадр у правил кормления, как это делает шаг до записи копий (иначе `commit` не знает границы).
pub(super) fn plan(session: &mut EncoderSession, number: i64) {
    let ts = BASE + number * PERIOD;
    let decision = session.feed_mut().plan(FeedFrame {
        sensor_ts_ns: ts,
        facing: LensFacing::Back,
        stream: 1,
    });
    assert!(
        matches!(
            decision,
            crate::vulkan_backend::camera::video_path::encoder_feed::FeedDecision::Write(_)
        ),
        "кадр {number} должен идти в файл"
    );
}

pub(super) fn stats() -> ViewfinderStats {
    ViewfinderStats::new(8)
}

fn presented_ids(log: &Arc<Mutex<SinkLog>>) -> Vec<u32> {
    log.lock()
        .expect("журнал приёмника")
        .presented
        .iter()
        .map(|(id, _)| *id)
        .collect()
}

#[test]
fn a_submitted_step_is_accounted_at_once_but_its_picture_waits_for_the_gpu() {
    let (mut session, log) = session(vec![]);
    let mut stats = stats();
    plan(&mut session, 0);
    let report = session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);

    // Учёт кормления уже есть: следующее планирование видит кадр записанным.
    assert_eq!(report.written_live_ts, vec![BASE]);
    assert_eq!(session.feed().last_written_sensor_ts_ns(), Some(BASE));
    assert_eq!(
        stats.video_probe().snapshot().frames_composed,
        0,
        "в пробу кадр попадает, когда он действительно показан кодеру"
    );
    // А вызова `vkQueuePresentKHR` ещё не было: шаг не завершён.
    assert!(
        presented_ids(&log).is_empty(),
        "показ сразу после сабмита заблокировал бы поток рендера"
    );
    assert_eq!(session.pending_present_count(), 1);

    // GPU закончил другой шаг: показ нашего не трогается.
    session.present_finished_steps(|index| index == 1, &mut stats);
    assert!(presented_ids(&log).is_empty());

    // GPU закончил наш шаг: картинка показана с её меткой.
    session.present_finished_steps(|index| index == 0, &mut stats);
    assert_eq!(log.lock().unwrap().presented, vec![(1, BASE)]);
    assert_eq!(session.pending_present_count(), 0);
    let snapshot = stats.video_probe().snapshot();
    assert_eq!(snapshot.frames_composed, 1);
    assert_eq!(snapshot.submitted_stamps.len(), 1);
    assert_eq!(snapshot.submitted_stamps[0].present_id, 1);
    assert_eq!(snapshot.submitted_stamps[0].sensor_timestamp_ns, BASE);
}

#[test]
fn pictures_are_presented_in_submission_order_even_when_a_later_step_finished_first() {
    let (mut session, log) = session(vec![]);
    let mut stats = stats();
    for number in 0..3 {
        plan(&mut session, number);
        session.present_submitted(step(number as usize), vec![primary(number)], 0, &mut stats);
    }
    // Шаги 1 и 2 завершены, шаг 0 ещё работает: ничего не показано (порядок очереди кодера не нарушается).
    session.present_finished_steps(|index| index != 0, &mut stats);
    assert!(presented_ids(&log).is_empty());

    session.present_finished_steps(|_| true, &mut stats);
    assert_eq!(presented_ids(&log), vec![1, 2, 3]);
}

#[test]
fn closing_an_idle_gpu_presents_the_last_frames_before_detaching() {
    let (mut session, log) = session(vec![]);
    let mut stats = stats();
    plan(&mut session, 0);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);

    session.close(true, &mut stats);

    let log = log.lock().unwrap();
    assert_eq!(
        log.presented,
        vec![(1, BASE)],
        "последний кадр записи дошёл до кодера до отсоединения"
    );
    assert_eq!(log.detached, 1);
}

#[test]
fn closing_a_busy_gpu_never_presents_pictures_of_unfinished_steps() {
    let (mut session, log) = session(vec![]);
    let mut stats = stats();
    plan(&mut session, 0);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);

    session.close(false, &mut stats);

    let log = log.lock().unwrap();
    assert!(
        log.presented.is_empty(),
        "шаг мог ещё читать картинку: показывать нельзя"
    );
    assert_eq!(log.detached, 0, "занятый приёмник остаётся в учтённой утечке");
    assert!(stats.video_probe().snapshot().failed, "потеря кадров не молчит");
}

#[test]
fn a_failed_present_fails_the_recording_and_later_pictures_are_dropped_not_presented() {
    let (mut session, log) = session(vec![1]);
    let mut stats = stats();
    for number in 0..2 {
        plan(&mut session, number);
        session.present_submitted(step(number as usize), vec![primary(number)], 0, &mut stats);
    }

    session.present_finished_steps(|_| true, &mut stats);

    let snapshot = stats.video_probe().snapshot();
    assert!(session.is_failed(), "ошибка показа переводит запись в сбой");
    assert!(snapshot.failed);
    assert_eq!(
        snapshot.drops_encoder_error, 1,
        "ошибка показа посчитана как потеря кадра"
    );
    let log = log.lock().unwrap();
    assert_eq!(
        log.presented,
        vec![(1, BASE)],
        "после сбоя вторая картинка не показывается"
    );
    assert_eq!(
        log.tainted, 2,
        "оба семафора acquire помечены висящими: отключение дождётся простоя"
    );
}

/// Записывает основную копию кадра `number` на полосе `lane` (как шаг видео после ISP).
pub(super) fn record_primary(
    session: &mut EncoderSession,
    lane: usize,
    number: i64,
    stats: &mut ViewfinderStats,
) -> Option<PendingEncoderFrame> {
    let extent = vk::Extent2D { width: 64, height: 64 };
    let source = passthrough_source(
        SampledImageView {
            view: vk::ImageView::null(),
            extent,
            format: vk::Format::R8G8B8A8_UNORM,
        },
        SourceWindow::full(extent),
    );
    let frame = primary(number);
    session.record_copy(
        vk::CommandBuffer::null(),
        lane,
        &source,
        EncoderCopy::Primary,
        frame.frame,
        frame.pts_ns,
        frame.sequence,
        0,
        stats,
    )
}

#[test]
fn a_step_gets_its_picture_before_recording_and_the_copy_takes_that_very_picture() {
    let (mut session, log) = session(vec![]);
    let mut stats = stats();

    assert_eq!(session.reserve_image(0), ImageReservation::Reserved);
    assert_eq!(log.lock().unwrap().acquire_calls, 1);
    assert_eq!(session.reserved_image_count(), 1);
    // Резерв ничего не записал в кормление и не показал.
    assert_eq!(session.feed().counters().encoder_busy, 0);
    assert_eq!(session.pending_present_count(), 0);

    let copy = record_primary(&mut session, 0, 0, &mut stats).expect("копия записана");
    assert_eq!(copy.acquired.image_index, 1, "копия получила заранее взятую картинку");
    assert_eq!(
        log.lock().unwrap().acquire_calls,
        1,
        "второго acquire на полосе нет: семафор ещё сигналит"
    );
    assert_eq!(log.lock().unwrap().composed_into, vec![1]);
    assert_eq!(session.reserved_image_count(), 0);
}

#[test]
fn asking_again_for_the_same_lane_reuses_the_reservation_instead_of_acquiring_twice() {
    let (mut session, log) = session(vec![]);
    assert_eq!(session.reserve_image(0), ImageReservation::Reserved);
    assert_eq!(session.reserve_image(0), ImageReservation::Reserved);
    assert_eq!(log.lock().unwrap().acquire_calls, 1);
    assert_eq!(session.reserved_image_count(), 1);
}

#[test]
fn a_busy_encoder_makes_the_step_wait_without_limit_and_never_hands_the_frame_on() {
    let (mut session, log) = session_with(vec![], true);
    let stats = stats();
    // Никакого «срока ожидания»: сколько бы пробуждений ни прошло, шаг не начинается и кадр не тратится.
    for wake in 0..50 {
        assert_eq!(
            session.reserve_image(0),
            ImageReservation::WaitForImage,
            "пробуждение {wake}: кадр ждёт в очереди"
        );
    }
    let snapshot = stats.video_probe().snapshot();
    assert_eq!(snapshot.drops_encoder_busy, 0, "ожидание кадр не теряет");
    assert_eq!(session.feed().counters().encoder_busy, 0);
    assert_eq!(
        log.lock().unwrap().composed_into,
        Vec::<u32>::new(),
        "без картинки кодера ничего не скомпоновано"
    );
}

/// Номер вытесненного кадра стенда: число периодов в его метке (у разных кадров разный).
pub(super) fn evicted_sequence(ts_ns: i64) -> u64 {
    u64::try_from(ts_ns / PERIOD).expect("метки стенда положительны")
}

/// Вытесненный кадр с меткой `ts_ns`, перед которым камера потеряла `camera_lost_before` кадров.
pub(super) fn evicted(ts_ns: i64, camera_lost_before: u64) -> raw_frame_stream::OverflowedFrame {
    raw_frame_stream::OverflowedFrame {
        sequence: evicted_sequence(ts_ns),
        sensor_timestamp_ns: ts_ns,
        camera_lost_before,
    }
}

#[test]
fn a_frame_evicted_while_the_encoder_has_no_image_is_lost_as_encoder_busy_not_as_camera_loss() {
    let (mut session, _) = session_with(vec![], true);
    let mut stats = stats();
    session.note_camera_frame_arrived();
    assert_eq!(session.reserve_image(0), ImageReservation::WaitForImage);

    session.note_frame_evicted_from_queue(evicted(BASE + PERIOD, 0), &mut stats);

    let snapshot = stats.video_probe().snapshot();
    assert_eq!(
        snapshot.drops_encoder_busy, 1,
        "кодер не принимал дольше глубины очереди"
    );
    assert_eq!(snapshot.drops_camera_lost, 0, "камера кадр доставила: это не её потеря");
    assert_eq!(snapshot.drops_queue_overflow, 0);
    assert_eq!(snapshot.queue_overflow_outside_recording, 0);
    assert_eq!(
        snapshot.drop_events.last().and_then(|event| event.sensor_timestamp_ns),
        Some(BASE + PERIOD),
        "потеря привязана к метке кадра"
    );
}

#[test]
fn a_frame_evicted_while_the_encoder_is_free_is_a_render_queue_overflow() {
    let (mut session, _) = session_with(vec![], false);
    let mut stats = stats();
    session.note_camera_frame_arrived();
    assert_eq!(session.reserve_image(0), ImageReservation::Reserved);

    session.note_frame_evicted_from_queue(evicted(BASE + 2 * PERIOD, 0), &mut stats);

    let snapshot = stats.video_probe().snapshot();
    assert_eq!(
        snapshot.drops_queue_overflow, 1,
        "кодер был готов: отстал сам поток рендера"
    );
    assert_eq!(snapshot.drops_encoder_busy, 0);
    assert_eq!(snapshot.drops_camera_lost, 0);
}

#[test]
fn a_frame_evicted_before_the_recording_start_is_not_a_file_loss_but_is_still_counted() {
    let (mut session, _) = session_with(vec![], true);
    let mut stats = stats();
    session.note_camera_frame_arrived();
    assert_eq!(session.reserve_image(0), ImageReservation::WaitForImage);

    session.note_frame_evicted_from_queue(evicted(BASE - PERIOD, 0), &mut stats);

    let snapshot = stats.video_probe().snapshot();
    assert_eq!(
        snapshot.queue_overflow_outside_recording, 1,
        "до границы старта кадр в файл не шёл бы"
    );
    assert_eq!(
        snapshot.drops_encoder_busy + snapshot.drops_queue_overflow + snapshot.drops_camera_lost,
        0
    );
    assert!(
        snapshot.drop_events.is_empty(),
        "потери файла нет: события пропуска нет"
    );
}

#[test]
fn camera_gaps_carried_by_an_evicted_frame_are_counted_as_camera_loss_next_to_its_own_overflow() {
    let (mut session, _) = session_with(vec![], false);
    let mut stats = stats();
    session.note_camera_frame_arrived();

    session.note_frame_evicted_from_queue(evicted(BASE + 3 * PERIOD, 2), &mut stats);

    let snapshot = stats.video_probe().snapshot();
    assert_eq!(
        snapshot.drops_camera_lost, 2,
        "две дыры в метках сенсора перед кадром — потеря камеры"
    );
    assert_eq!(snapshot.drops_queue_overflow, 1, "и сам кадр — потеря очереди");
}

#[test]
fn a_failed_recording_needs_no_picture_and_asks_the_encoder_for_nothing() {
    let (mut session, log) = session(vec![1]);
    let mut stats = stats();
    plan(&mut session, 0);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);
    session.present_finished_steps(|_| true, &mut stats);
    assert!(session.is_failed());
    let calls_before = log.lock().unwrap().acquire_calls;

    assert_eq!(session.reserve_image(0), ImageReservation::NotNeeded);
    assert_eq!(log.lock().unwrap().acquire_calls, calls_before);
}

#[test]
fn an_unused_reservation_is_not_presented_and_taints_the_sink_on_close() {
    let (mut session, log) = session(vec![]);
    let mut stats = stats();
    assert_eq!(session.reserve_image(0), ImageReservation::Reserved);

    session.close(true, &mut stats);

    let log = log.lock().unwrap();
    assert!(log.presented.is_empty(), "картинка без кадра не показывается");
    assert_eq!(
        log.tainted, 1,
        "висящий семафор acquire: отключение дождётся простоя устройства"
    );
    assert_eq!(log.detached, 1);
}

// ---- измеритель (сессия video 11a) ----

use crate::path_timing::PathTimingRecorder;

/// Сессия кодера с общим измерителем.
fn metered_session(always_busy: bool) -> (EncoderSession, Arc<Mutex<SinkLog>>, Arc<PathTimingRecorder>) {
    let (session, log) = session_with(vec![], always_busy);
    let recorder = Arc::new(PathTimingRecorder::default());
    (session.with_timing(Arc::clone(&recorder)), log, recorder)
}

#[test]
fn the_picture_waits_for_its_step_before_it_is_shown_to_the_encoder() {
    let (mut session, log, _) = metered_session(false);
    let mut stats = stats();
    plan(&mut session, 0);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);
    assert!(presented_ids(&log).is_empty(), "показ ждёт завершения шага");
    assert_eq!(session.pending_present_count(), 1);
    session.present_finished_steps(|_| true, &mut stats);
    assert_eq!(
        log.lock().unwrap().presented,
        vec![(1, BASE)],
        "после шага картинка показана с её меткой"
    );
    assert_eq!(session.pending_present_count(), 0);
}

#[test]
fn acquire_attempts_are_measured_apart_by_outcome_and_failed_ones_are_not_counted() {
    // Занятый кодер: две попытки — обе «свободной нет», ни одной «взяли».
    let (mut busy, _, busy_timing) = metered_session(true);
    busy.reserve_image(0);
    busy.reserve_image(0);
    let measured = busy_timing.snapshot().encoder;
    assert_eq!(measured.acquire_no_free_image.samples, 2);
    assert_eq!(measured.acquire_taken.samples, 0);

    // Свободный кодер: «взяли» растёт, «свободной нет» молчит; повторный вопрос о резерве acquire не делает.
    let (mut free, _, free_timing) = metered_session(false);
    free.reserve_image(0);
    free.reserve_image(0);
    let measured = free_timing.snapshot().encoder;
    assert_eq!(
        measured.acquire_taken.samples, 1,
        "резерв уже есть — второго acquire нет"
    );
    assert_eq!(measured.acquire_no_free_image.samples, 0);
}

#[test]
fn queue_present_and_arrival_times_are_measured_for_frames_that_carry_an_arrival_instant() {
    let (mut session, _, timing) = metered_session(false);
    let mut stats = stats();
    plan(&mut session, 0);
    plan(&mut session, 1);
    let arrived = Instant::now() - Duration::from_millis(30);
    let mut with_arrival = primary(0);
    with_arrival.arrived_at = Some(arrived);
    // Копия без прихода кадра (дубль, заполнитель) в «от прихода» не попадает, но показ измеряется.
    let without_arrival = primary(1);
    session.present_submitted(step(0), vec![with_arrival], 0, &mut stats);
    session.present_submitted(step(1), vec![without_arrival], 0, &mut stats);
    session.present_finished_steps(|_| true, &mut stats);

    let measured = timing.snapshot().encoder;
    assert_eq!(measured.queue_present.samples, 2, "оба показа кодеру измерены");
    assert_eq!(measured.arrival_to_submit.samples, 1);
    assert_eq!(measured.arrival_to_present.samples, 1);
    assert!(
        measured.arrival_to_submit.max >= Duration::from_millis(30),
        "возраст кадра не меньше заданных 30 мс: {:?}",
        measured.arrival_to_submit.max
    );
    assert!(measured.arrival_to_present.max >= measured.arrival_to_submit.max);
}

/// «От прихода кадра до кодера» считается по часам порта: `arrived_at` кадра поставлен по ним, и настоящие часы
/// на стоящей сцене дали бы выдуманный возраст.
#[test]
fn arrival_age_at_the_encoder_is_measured_by_port_time() {
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(0));
    let log = Arc::new(Mutex::new(SinkLog::default()));
    let sink = FakeSink {
        log,
        fail_present_ids: Vec::new(),
        always_busy: false,
    };
    let feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let timing = Arc::new(PathTimingRecorder::default());
    let mut session = EncoderSession::new(Box::new(sink), feed, time.clone()).with_timing(Arc::clone(&timing));
    let mut stats = stats();
    plan(&mut session, 0);
    let mut arrived = primary(0);
    arrived.arrived_at = Some(time.instant());
    time.advance(Duration::from_millis(30));
    session.present_submitted(step(0), vec![arrived], 0, &mut stats);
    session.present_finished_steps(|_| true, &mut stats);

    let measured = timing.snapshot().encoder;
    assert_eq!(measured.arrival_to_submit.max, Duration::from_millis(30));
    assert_eq!(measured.arrival_to_present.max, Duration::from_millis(30));
}
