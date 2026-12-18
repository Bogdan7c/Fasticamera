//! Полный ответ камеры едет с результатом и спаривается с кадром по `SENSOR_TIMESTAMP` (сцена, E97).

use std::sync::Arc;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameCaptureMeta;
use camera_contract::raw_metadata::{BlobWriter, EntryType, FullCaptureResult, FullCaptureResultHandle};

use super::support::{Rig, latest_wins_config, result_for};
use crate::stream::{OfferOutcome, ResultOutcome, ViewfinderPoll};

/// Ручка ответа с «подписью»: в капле одна запись, tag которой равен метке кадра, — так тест видит, чей это ответ.
struct SignedResult {
    signature: u32,
}

impl FullCaptureResult for SignedResult {
    fn write_blob(&self, out: &mut Vec<u8>) {
        let mut writer = BlobWriter::begin(out);
        writer
            .push_entry(self.signature, EntryType::Int32, 1, &7_i32.to_le_bytes())
            .expect("запись капли");
        writer.finish();
    }
}

fn handle_signed(signature: u32) -> FullCaptureResultHandle {
    Arc::new(SignedResult { signature })
}

/// Подпись, которую оставила ручка в капле лизинга (`None` — ручки нет).
fn signature_of(lease: &crate::RawFrameLease) -> Option<u32> {
    let handle = lease.full_capture_result()?;
    let mut blob = Vec::new();
    handle.write_blob(&mut blob);
    let parsed = camera_contract::raw_metadata::RawMetadataBlob::parse(&blob).expect("капля читается");
    let first = parsed.entries().next()?.expect("запись читается");
    Some(first.tag)
}

fn offer_result_with_handle(rig: &Rig, timestamp: i64, signature: u32, millis: u64) -> ResultOutcome {
    rig.producer.offer_capture_result_with_full_result(
        rig.epoch,
        result_for(timestamp),
        Some(handle_signed(signature)),
        rig.at(millis),
    )
}

fn take_frame(rig: &Rig, millis: u64) -> crate::RawFrameLease {
    match rig.stream.viewfinder().poll_for_vsync(rig.at(millis)) {
        ViewfinderPoll::NewFrame(lease) => lease,
        other => panic!("ожидался кадр видоискателя, пришло {other:?}"),
    }
}

#[test]
fn full_result_arriving_before_the_frame_is_available_on_the_lease_and_writes_its_blob() {
    let rig = Rig::new(latest_wins_config());
    assert_eq!(offer_result_with_handle(&rig, 5_000, 0xA5, 0), ResultOutcome::Buffered);
    assert_eq!(rig.offer_frame(5_000, 1), OfferOutcome::PublishedPaired);

    let lease = take_frame(&rig, 2);
    assert_eq!(signature_of(&lease), Some(0xA5));
    assert!(matches!(lease.passport().capture, FrameCaptureMeta::Paired(_)));
    lease.release_unused();
}

#[test]
fn full_result_arriving_after_the_frame_is_paired_by_sensor_timestamp() {
    let rig = Rig::new(latest_wins_config());
    assert_eq!(rig.offer_frame(5_000, 0), OfferOutcome::AwaitingResult);
    assert_eq!(
        offer_result_with_handle(&rig, 5_000, 0xB6, 4),
        ResultOutcome::PairedWithFrame
    );

    let lease = take_frame(&rig, 5);
    assert_eq!(signature_of(&lease), Some(0xB6));
    lease.release_unused();
}

#[test]
fn each_frame_gets_the_full_result_of_its_own_timestamp_never_a_neighbours() {
    let rig = Rig::new(latest_wins_config());
    let consumer = rig.stream.attach_lossless_consumer(super::support::queue_only(4));
    let mut rig = rig;
    rig.restart();
    consumer.start_receiving();

    // Результаты приходят вперемешку с кадрами и в другом порядке, чем кадры.
    assert_eq!(rig.offer_frame(1_000, 0), OfferOutcome::AwaitingResult);
    assert_eq!(rig.offer_frame(2_000, 0), OfferOutcome::AwaitingResult);
    assert_eq!(
        offer_result_with_handle(&rig, 2_000, 22, 1),
        ResultOutcome::PairedWithFrame
    );
    assert_eq!(
        offer_result_with_handle(&rig, 1_000, 11, 1),
        ResultOutcome::PairedWithFrame
    );

    let mut seen = Vec::new();
    while let Some(lease) = super::support::take_queued_frame(&consumer) {
        seen.push((lease.passport().sensor_timestamp.as_nanos(), signature_of(&lease)));
        lease.release_unused();
    }
    seen.sort_unstable();
    assert_eq!(seen, [(1_000, Some(11)), (2_000, Some(22))]);
}

#[test]
fn frame_without_a_handle_has_no_full_result_even_when_the_result_was_paired() {
    let rig = Rig::new(latest_wins_config());
    // Старый путь предложения результата — без ручки: ничего не меняется, ответа целиком нет.
    assert_eq!(rig.offer_result(5_000, 0), ResultOutcome::Buffered);
    assert_eq!(rig.offer_frame(5_000, 1), OfferOutcome::PublishedPaired);

    let lease = take_frame(&rig, 2);
    assert!(lease.full_capture_result().is_none());
    assert!(
        matches!(lease.passport().capture, FrameCaptureMeta::Paired(_)),
        "обычные метаданные на месте"
    );
    lease.release_unused();
}

#[test]
fn frame_published_without_a_pair_never_receives_somebody_elses_full_result() {
    let rig = Rig::new(latest_wins_config());
    assert_eq!(rig.offer_frame(1_000, 0), OfferOutcome::AwaitingResult);
    // Чужой результат (другая метка) с ручкой: кадр его не получает.
    assert_eq!(offer_result_with_handle(&rig, 9_000, 99, 1), ResultOutcome::Buffered);
    // Время ожидания пары вышло: кадр уходит без метаданных и без полного ответа.
    rig.producer.expire_pending(rig.at(10_000));

    let lease = take_frame(&rig, 10_001);
    assert!(matches!(lease.passport().capture, FrameCaptureMeta::Missing { .. }));
    assert!(lease.full_capture_result().is_none());
    lease.release_unused();
}

#[test]
fn result_without_sensor_timestamp_drops_its_handle_and_is_counted_unpaired() {
    let rig = Rig::new(latest_wins_config());
    let handle = handle_signed(1);
    let mut details = result_for(5_000);
    details.result.sensor_timestamp = None;
    let outcome =
        rig.producer
            .offer_capture_result_with_full_result(rig.epoch, details, Some(Arc::clone(&handle)), rig.at(0));
    assert_eq!(outcome, ResultOutcome::WithoutTimestamp);
    assert_eq!(rig.stream.counters().results_unpaired, 1);
    assert_eq!(Arc::strong_count(&handle), 1, "поток ручку не удерживает");
}

#[test]
fn evicted_unpaired_result_releases_its_handle() {
    let config = crate::config::RawFrameStreamConfig {
        max_buffered_results: 2,
        ..latest_wins_config()
    };
    let rig = Rig::new(config);
    let oldest = handle_signed(1);
    for (index, timestamp) in [1_000_i64, 2_000, 3_000].into_iter().enumerate() {
        let handle = if index == 0 {
            Arc::clone(&oldest)
        } else {
            handle_signed(0)
        };
        let outcome = rig.producer.offer_capture_result_with_full_result(
            rig.epoch,
            result_for(timestamp),
            Some(handle),
            rig.at(0),
        );
        assert_eq!(outcome, ResultOutcome::Buffered);
    }
    // Буфер на 2 результата: старейший вытеснен и посчитан, ручка вытесненного отпущена.
    assert_eq!(rig.stream.counters().results_unpaired, 1);
    assert_eq!(Arc::strong_count(&oldest), 1);
}

#[test]
fn full_result_buffered_in_a_standby_epoch_pairs_with_the_first_frame_after_promotion() {
    use crate::stream::{StandbyBegin, StandbyPromotion};
    let rig = Rig::new(latest_wins_config());
    let standby_passport = Arc::new(super::support::passport(
        camera_contract::raw_format::RawFormat::Raw10,
        camera_contract::geometry::PixelSize::new(4096, 3072),
    ));
    let StandbyBegin::Started(standby) = rig.producer.begin_standby_stream(standby_passport) else {
        panic!("тёплая эпоха должна начаться");
    };
    let outcome = rig.producer.offer_capture_result_with_full_result(
        standby.epoch,
        result_for(7_000),
        Some(handle_signed(0x77)),
        rig.at(0),
    );
    assert_eq!(outcome, ResultOutcome::BufferedForStandby);
    assert!(matches!(
        rig.producer.promote_standby(standby.epoch),
        StandbyPromotion::Promoted { .. }
    ));

    let offered = rig.producer.offer_frame(standby.epoch, rig.frame(7_000), rig.at(1));
    assert_eq!(offered, OfferOutcome::PublishedPaired);
    let lease = take_frame(&rig, 2);
    assert_eq!(lease.passport().sensor_timestamp, SensorTimestamp::from_nanos(7_000));
    assert_eq!(signature_of(&lease), Some(0x77), "ответ пережил обмен эпох");
    lease.release_unused();
}
