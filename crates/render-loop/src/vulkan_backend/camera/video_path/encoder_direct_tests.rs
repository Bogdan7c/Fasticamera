//! Границы прямой записи у сессии кодера без GPU: отсутствующий ресурс, отказ приёмника, занятый кодер и учёт дубля.
//! Активная запись (настоящие картинки swapchain) проверяется интеграционными тестами `vulkan_video_direct_*`.

use std::sync::{Arc, Mutex};

use ash::vk::{self, Handle};
use camera_contract::ids::LensFacing;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::video_encoder_target::{AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderError};
use shell_contract::time_source::SystemTimeSource;
use video_contract::VideoFps;

use crate::path_timing::ThroughChainReason;
use crate::viewfinder::{RecordBoundary, VideoProbeTargetExtent};
use crate::vulkan_backend::camera::video_path::encoder::EncoderSession;
use crate::vulkan_backend::camera::video_path::encoder::direct::DirectWriteTarget;
use crate::vulkan_backend::camera::video_path::encoder_feed::{EncoderFeed, FeedDecision, FeedFrame};
use crate::vulkan_backend::camera::video_path::image_reservation::ImageReservation;
use crate::vulkan_backend::camera::video_probe::VideoProbeSinkBackend;
use crate::vulkan_backend::camera::viewfinder_stats::ViewfinderStats;

const BASE: i64 = 1_000_000_000;

/// Как подставной приёмник отвечает на вопросы про прямую запись.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectBehaviour {
    /// Поверхность без `STORAGE`: прямой записи нет.
    NotSupported,
    /// Умеет, но картинку для записи не отдаёт.
    RefusesTheImage,
    /// Умеет, но все картинки заняты кодером.
    EncoderBusy,
}

#[derive(Debug, Default)]
struct SinkLog {
    acquire_calls: u32,
    tainted: u32,
}

struct ProbeSink {
    log: Arc<Mutex<SinkLog>>,
    behaviour: DirectBehaviour,
}

impl VideoProbeSinkBackend for ProbeSink {
    fn target_extent(&self) -> VideoProbeTargetExtent {
        VideoProbeTargetExtent { width: 64, height: 64 }
    }

    fn display_timing_supported(&self) -> bool {
        true
    }

    fn acquire_nonblocking(&mut self, lane: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        let mut log = self.log.lock().expect("журнал приёмника");
        log.acquire_calls += 1;
        if self.behaviour == DirectBehaviour::EncoderBusy {
            return Ok(VideoEncoderAcquire::Busy);
        }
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
        _acquired: AcquiredEncoderImage,
        _source: SampledImageView,
        _source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        Ok(())
    }

    fn collect_slot(&mut self, _lane: usize) -> Result<(), GpuError> {
        Ok(())
    }

    fn queue_present(
        &mut self,
        _acquired: AcquiredEncoderImage,
        _present_id: u32,
        _sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        Ok(())
    }

    fn mark_acquire_tainted(&mut self) {
        self.log.lock().expect("журнал приёмника").tainted += 1;
    }

    fn supports_direct_write(&self) -> bool {
        self.behaviour != DirectBehaviour::NotSupported
    }

    fn detach(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn session(behaviour: DirectBehaviour, fps: VideoFps) -> (EncoderSession, Arc<Mutex<SinkLog>>) {
    let log = Arc::new(Mutex::new(SinkLog::default()));
    let sink = ProbeSink {
        log: Arc::clone(&log),
        behaviour,
    };
    let feed = EncoderFeed::new(fps, RecordBoundary::from_nanos(BASE));
    (
        EncoderSession::new(Box::new(sink), feed, SystemTimeSource::shared()),
        log,
    )
}

/// Планирует кадр у правил кормления, как шаг до записи копий. `facing` решает, обещан ли дубль (фронталка в файле 60).
fn plan_frame(session: &mut EncoderSession, facing: LensFacing) {
    let decision = session.feed_mut().plan(FeedFrame {
        sensor_ts_ns: BASE,
        facing,
        stream: 1,
    });
    assert!(matches!(decision, FeedDecision::Write(_)), "кадр должен идти в файл");
}

#[test]
fn without_direct_write_support_a_duplicate_claim_takes_no_picture_and_touches_no_reserve() {
    let (mut session, log) = session(DirectBehaviour::NotSupported, VideoFps::Fps60);
    assert!(session.claim_duplicate_write_target(1).is_none());
    assert_eq!(log.lock().expect("журнал").acquire_calls, 0, "картинку не спрашивали");
    assert_eq!(session.reserved_image_count(), 0);
}

#[test]
fn a_sink_that_refuses_the_picture_gets_it_back_into_the_reserve_not_lost() {
    let (mut session, log) = session(DirectBehaviour::RefusesTheImage, VideoFps::Fps60);
    assert!(session.claim_duplicate_write_target(1).is_none());
    assert_eq!(log.lock().expect("журнал").acquire_calls, 1);
    assert_eq!(
        session.reserved_image_count(),
        1,
        "полученная картинка осталась в резерве (её семафор acquire не потрачен)"
    );
    // Следующая попытка берёт ту же картинку, а не просит новую.
    assert!(session.claim_duplicate_write_target(1).is_none());
    assert_eq!(log.lock().expect("журнал").acquire_calls, 1);
}

#[test]
fn a_busy_encoder_gives_no_duplicate_picture_and_reserves_nothing() {
    let (mut session, log) = session(DirectBehaviour::EncoderBusy, VideoFps::Fps60);
    assert!(session.claim_duplicate_write_target(1).is_none());
    assert_eq!(log.lock().expect("журнал").acquire_calls, 1);
    assert_eq!(session.reserved_image_count(), 0);
    assert!(!session.is_failed(), "занятость не ломает кодер");
}

#[test]
fn a_promised_duplicate_without_a_picture_is_counted_as_encoder_busy_and_the_promise_is_cleared() {
    let (mut session, _log) = session(DirectBehaviour::EncoderBusy, VideoFps::Fps60);
    plan_frame(&mut session, LensFacing::Front);
    assert!(
        session.feed().owes_front_duplicate_of_current_frame(),
        "фронталка в файле 60: дубль обещан"
    );
    let mut stats = ViewfinderStats::new(8);
    let pending = session.pending_direct_duplicate(None, &mut stats);
    assert!(pending.is_none(), "картинки нет: в сабмит ничего не идёт");
    let counters = session.feed().counters();
    assert_eq!(
        counters.encoder_busy_duplicate, 1,
        "дубль честно считается «кодер занят»"
    );
    assert_eq!(counters.encoder_busy, 0, "живой кадр этим не затронут");
    assert!(
        !session.feed().owes_front_duplicate_of_current_frame(),
        "обещание снято"
    );
    assert_eq!(counters.front_doubled_frames, 0);
}

#[test]
fn a_step_without_a_promised_duplicate_leaves_the_counters_untouched() {
    let (mut session, _log) = session(DirectBehaviour::EncoderBusy, VideoFps::Fps60);
    plan_frame(&mut session, LensFacing::Back);
    assert!(!session.feed().owes_front_duplicate_of_current_frame());
    let before = session.feed().counters();
    let mut stats = ViewfinderStats::new(8);
    assert!(session.pending_direct_duplicate(None, &mut stats).is_none());
    assert_eq!(
        session.feed().counters(),
        before,
        "задняя камера не дублируется: счётчики не двигаются"
    );
}

/// Исход захвата без подробностей картинки: тестовый приёмник настоящей картинки не отдаёт.
fn unavailable_reason(target: DirectWriteTarget) -> ThroughChainReason {
    match target {
        DirectWriteTarget::Unavailable(reason) => reason,
        DirectWriteTarget::Claimed(_) => panic!("подставной приёмник картинку для записи не отдаёт"),
    }
}

#[test]
fn a_primary_claim_without_a_reserve_takes_a_fresh_picture_itself() {
    // Резерв полосы забрал заполнитель перехода: основной кадр берёт новую картинку без ожидания.
    let (mut session, log) = session(DirectBehaviour::RefusesTheImage, VideoFps::Fps60);
    let reason = unavailable_reason(session.claim_direct_write_target(2));
    assert_eq!(
        reason,
        ThroughChainReason::DirectWriteUnavailable,
        "картинка есть, отказал приёмник"
    );
    assert_eq!(
        log.lock().expect("журнал").acquire_calls,
        1,
        "новая картинка получена один раз"
    );
    assert_eq!(
        session.reserved_image_count(),
        1,
        "отказанная картинка вернулась в резерв нетронутой"
    );
}

#[test]
fn a_primary_claim_with_the_reserve_in_place_never_acquires_again() {
    let (mut session, log) = session(DirectBehaviour::RefusesTheImage, VideoFps::Fps60);
    assert_eq!(session.reserve_image(2), ImageReservation::Reserved);
    let reason = unavailable_reason(session.claim_direct_write_target(2));
    assert_eq!(reason, ThroughChainReason::DirectWriteUnavailable);
    assert_eq!(
        log.lock().expect("журнал").acquire_calls,
        1,
        "полученная заранее картинка берётся как есть: семафор acquire полосы второй раз не используется"
    );
}

#[test]
fn a_primary_claim_with_every_picture_busy_names_the_missing_picture_and_reserves_nothing() {
    let (mut session, log) = session(DirectBehaviour::EncoderBusy, VideoFps::Fps60);
    let reason = unavailable_reason(session.claim_direct_write_target(2));
    assert_eq!(reason, ThroughChainReason::NoReservedImage);
    assert_eq!(log.lock().expect("журнал").acquire_calls, 1);
    assert_eq!(session.reserved_image_count(), 0);
}

#[test]
fn a_primary_claim_without_direct_write_support_never_touches_the_encoder_images() {
    let (mut session, log) = session(DirectBehaviour::NotSupported, VideoFps::Fps60);
    let reason = unavailable_reason(session.claim_direct_write_target(2));
    assert_eq!(reason, ThroughChainReason::DirectWriteUnavailable);
    assert_eq!(log.lock().expect("журнал").acquire_calls, 0);
    assert_eq!(session.reserved_image_count(), 0);
}
