//! Сквозные сценарии «всё идёт хорошо»: подставная камера → настоящий поток → рекордер → файлы →
//! читатель серии. Проверяется результат на диске, а не вызовы.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::num::NonZeroU32;
use std::sync::atomic::Ordering;
use std::time::Duration;

use camera_contract::frame_passport::FrameCaptureMeta;
use camera_contract::geometry::{PixelRect, PixelSize};
use common::*;
use raw_series::{GyroCoverage, GyroPolicy, SeriesOrigin, SeriesOutcome, verify};
use raw_series_recorder::{
    BeginOutcome, CropPlacement, CropRequest, CropSize, RegionPlan, SeriesRequest, SeriesResult, SeriesTarget,
    UnavailableReason,
};

fn full_frame_request(target: SeriesTarget) -> SeriesRequest {
    SeriesRequest {
        origin: SeriesOrigin::Shutter,
        target,
        regions: RegionPlan::FullFrame,
    }
}

fn by_frames(count: u32) -> SeriesTarget {
    SeriesTarget::ByFrames(NonZeroU32::new(count).expect("кадров больше нуля"))
}

fn closed_summary(last: &raw_series_recorder::LastSeries) -> &raw_series::SeriesSummary {
    match &last.result {
        SeriesResult::Closed(summary) => summary,
        SeriesResult::CloseFailed { message } => panic!("манифест не закрыт: {message}"),
    }
}

#[test]
fn recorded_series_reads_back_byte_exact_with_passports_and_leases_return() {
    let rig = Rig::new("flow");
    let outcome = rig.begin_with_first_frame(full_frame_request(by_frames(20)));
    let BeginOutcome::Started(series_id) = outcome else {
        panic!("серия не началась: {outcome:?}");
    };
    let viewfinder_frames = rig.feed_until_idle(400);

    let (last, mut reader) = rig.finished_series();
    assert_eq!(last.series_id, series_id);
    assert!(last.directory.ends_with(&series_id.0));
    let summary = closed_summary(&last);
    assert_eq!(summary.outcome, SeriesOutcome::Completed, "ни пропусков, ни обрывов");
    assert_eq!(summary.counters.written, 20);
    assert_eq!(reader.written_frames().len(), 20);

    let first_frame_number = frame_of(reader.written_frames()[0].sensor_timestamp);
    for index in 0..20_u64 {
        let frame = Rig::read_frame(&mut reader, index);
        let camera_frame = frame_of(frame.passport.sensor_timestamp);
        assert_eq!(camera_frame, first_frame_number + index, "кадры подряд, без дыр");
        assert_eq!(frame.regions.len(), 1);
        assert_eq!(
            frame.regions[0].bytes,
            bytes_of_frame(camera_frame),
            "байты кадра {camera_frame} как у камеры"
        );
        assert_eq!(frame.passport.sequence.0, camera_frame, "номер потока из лизинга");
        assert_eq!(
            frame.passport.capture,
            FrameCaptureMeta::Paired(capture_details_of(camera_frame)),
            "паспорт кадра — метаданные его же запроса"
        );
        assert_eq!(frame.passport.stream.camera.as_str(), "2");
    }
    let report = verify(&last.directory).expect("серия проверяется");
    assert!(report.is_usable(), "проверка нашла нарушения: {:?}", report.problems);

    assert!(viewfinder_frames > 0, "видоискатель во время записи получает кадры");
    rig.assert_no_leaked_leases();
    assert!(last.free_space_bytes_after.is_some());
    assert_eq!(last.reader_pool_exhaustions, 0);
    assert_eq!(last.camera_lost_frames, raw_series::CameraLostFrames::Counted(0));
}

#[test]
fn series_name_carries_local_time_and_camera() {
    let rig = Rig::new("name");
    let BeginOutcome::Started(series_id) = rig.begin_with_first_frame(full_frame_request(by_frames(2))) else {
        panic!("серия не началась");
    };
    rig.feed_until_idle(50);
    assert_eq!(series_id.0, "20261129-143005_cam2");
    let (_, reader) = rig.finished_series();
    assert_eq!(reader.manifest().started.wall_clock_millis, 1_795_000_000_000);
    assert_eq!(
        reader.manifest().started.boottime.as_nanos(),
        reader.written_frames()[0].sensor_timestamp.as_nanos(),
        "метка начала — метка первого кадра на часах сенсора"
    );
}

#[test]
fn duration_is_measured_by_sensor_timestamps_with_exclusive_boundary() {
    // 30 кадров по 16,67 мс покрывают 500 мс: 29-й кадр отстоит на 483 мс, 30-й — ровно за границей.
    let rig = Rig::new("duration");
    let BeginOutcome::Started(_) =
        rig.begin_with_first_frame(full_frame_request(SeriesTarget::ByDuration(Duration::from_millis(500))))
    else {
        panic!("серия не началась");
    };
    rig.feed_until_idle(400);
    let (last, reader) = rig.finished_series();
    assert_eq!(closed_summary(&last).outcome, SeriesOutcome::Completed);
    assert_eq!(reader.written_frames().len(), 30);
    rig.assert_no_leaked_leases();
}

#[test]
fn frame_exactly_on_the_duration_boundary_is_outside_the_series() {
    // Длительность ровно 5 шагов меток: кадры 0..4 внутри, кадр 5 на границе — снаружи.
    let rig = Rig::new("boundary");
    let five_steps = Duration::from_nanos(5 * FRAME_STEP_NANOS as u64);
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(full_frame_request(SeriesTarget::ByDuration(five_steps)))
    else {
        panic!("серия не началась");
    };
    rig.feed_until_idle(100);
    let (_, reader) = rig.finished_series();
    assert_eq!(reader.written_frames().len(), 5);
    rig.assert_no_leaked_leases();
}

#[test]
fn gyro_covers_the_series_with_margins_even_when_the_ring_is_shorter_than_the_series() {
    // Кольцо на 60 показаний = 150 мс, серия — 500 мс: без дочитки по ходу середина пропала бы.
    let rig = Rig::with_options(
        "gyro",
        RigOptions {
            gyro_ring_capacity: 60,
            ..RigOptions::default()
        },
    );
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(full_frame_request(by_frames(30))) else {
        panic!("серия не началась");
    };
    rig.feed_until_idle(400);
    let (last, mut reader) = rig.finished_series();
    assert!(
        rig.motion.stats().evicted > 0,
        "предпосылка: кольцо переписывалось во время серии"
    );
    assert_eq!(last.gyro_tail, raw_series_recorder::GyroTailState::Covered);

    let first = reader.written_frames()[0].sensor_timestamp.as_nanos();
    let last_frame = reader.written_frames()[29].sensor_timestamp.as_nanos();
    let slice = reader
        .gyro_between(
            shell_contract::clock::BoottimeNanos::from_nanos(first - 30_000_000),
            shell_contract::clock::BoottimeNanos::from_nanos(last_frame + 30_000_000),
            GyroPolicy::default(),
        )
        .expect("гироскоп читается");
    assert_eq!(
        slice.coverage,
        GyroCoverage::Full,
        "запас 30 мс с обеих сторон, дыр нет"
    );
    let times: Vec<i64> = slice.samples.iter().map(|sample| sample.time.as_nanos()).collect();
    assert!(
        times.windows(2).all(|pair| pair[1] - pair[0] == GYRO_STEP_NANOS),
        "400 Гц без дублей и дыр"
    );
    assert!(times[0] <= first - 30_000_000 + GYRO_STEP_NANOS);
    assert!(*times.last().expect("есть показания") >= last_frame + 30_000_000 - GYRO_STEP_NANOS);
}

#[test]
fn center_and_corner_crops_lie_inside_valid_area_and_hold_the_right_bytes() {
    // Полезная область — верхние 32 строки буфера 64×48 (как 16:9 внутри 4:3: ниже нули).
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(64, 32),
    };
    let rig = Rig::with_options(
        "crops",
        RigOptions {
            valid_area,
            ..RigOptions::default()
        },
    );
    let request = SeriesRequest {
        origin: SeriesOrigin::Scenario {
            name: "crops".to_owned(),
        },
        target: by_frames(5),
        regions: RegionPlan::Crops(vec![
            CropRequest {
                placement: CropPlacement::Center,
                size: CropSize::Explicit(PixelSize::new(16, 8)),
            },
            CropRequest {
                placement: CropPlacement::BottomRightCorner,
                size: CropSize::Explicit(PixelSize::new(8, 6)),
            },
        ]),
    };
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request) else {
        panic!("серия не началась");
    };
    rig.feed_until_idle(100);
    let (last, mut reader) = rig.finished_series();
    assert_eq!(closed_summary(&last).outcome, SeriesOutcome::Completed);

    let regions = reader.manifest().regions.clone();
    assert_eq!(regions.len(), 2);
    let center = regions
        .iter()
        .find(|region| region.name == "center")
        .expect("область center");
    let corner = regions
        .iter()
        .find(|region| region.name == "corner_bottom_right")
        .expect("область угла");
    assert_eq!(center.rect.left, 24);
    assert_eq!(center.rect.top, 12);
    assert_eq!(center.rect.size, PixelSize::new(16, 8));
    assert_eq!(corner.rect.size, PixelSize::new(8, 6));
    assert_eq!(
        (corner.rect.left, corner.rect.top),
        (56, 26),
        "угол полезной области, а не буфера"
    );
    for region in &regions {
        assert!(
            region.rect.top + region.rect.size.height <= 32,
            "вырезка {} внутри valid_area",
            region.name
        );
        assert_eq!(region.rect.left % 4, 0);
        assert_eq!(region.rect.size.width % 4, 0);
        assert_eq!(region.rect.top % 2, 0);
        assert_eq!(region.rect.size.height % 2, 0);
    }

    for index in 0..5_u64 {
        let frame = Rig::read_frame(&mut reader, index);
        let source = bytes_of_frame(frame_of(frame.passport.sensor_timestamp));
        for region in [center, corner] {
            let recorded = frame.region(&region.name).expect("область в кадре");
            assert_eq!(
                recorded.bytes,
                crop_of(&source, region.rect),
                "байты области {}",
                region.name
            );
        }
    }
}

/// Независимая от рекордера вырезка: RAW10, 4 пикселя = 5 байт.
fn crop_of(buffer: &[u8], rect: PixelRect) -> Vec<u8> {
    let mut bytes = Vec::new();
    for row in rect.top..rect.top + rect.size.height {
        let start = row as usize * ROW_STRIDE_BYTES as usize + (rect.left / 4 * 5) as usize;
        bytes.extend_from_slice(&buffer[start..start + (rect.size.width / 4 * 5) as usize]);
    }
    bytes
}

#[test]
fn second_begin_while_recording_is_busy_and_changes_nothing() {
    let rig = Rig::new("busy");
    let BeginOutcome::Started(running) =
        rig.begin_with_first_frame(full_frame_request(SeriesTarget::ByDuration(Duration::from_secs(3600))))
    else {
        panic!("серия не началась");
    };
    rig.offer_frames_paced(3);
    assert_eq!(rig.recorder.begin(full_frame_request(by_frames(1))), BeginOutcome::Busy);
    match rig.recorder.status() {
        raw_series_recorder::RecorderStatus::Recording(progress) => assert_eq!(progress.series_id, running),
        other => panic!("Busy не должен менять идущую серию: {other:?}"),
    }
    rig.recorder.cancel();
    assert!(rig.recorder.wait_idle(WAIT));
    assert_eq!(rig.root.entries().len(), 1, "вторая команда не создала каталога");
}

#[test]
fn cancel_ends_the_series_as_cancelled_and_keeps_what_was_written() {
    let rig = Rig::new("cancel");
    let BeginOutcome::Started(_) =
        rig.begin_with_first_frame(full_frame_request(SeriesTarget::ByDuration(Duration::from_secs(3600))))
    else {
        panic!("серия не началась");
    };
    rig.offer_frames_paced(5);
    rig.recorder.cancel();
    let (last, mut reader) = rig.finished_series();
    assert_eq!(closed_summary(&last).outcome, SeriesOutcome::Cancelled);
    let written = reader.written_frames().len();
    assert!(written >= 1, "записанное осталось");
    for index in 0..written as u64 {
        let frame = Rig::read_frame(&mut reader, index);
        assert_eq!(
            frame.regions[0].bytes,
            bytes_of_frame(frame_of(frame.passport.sensor_timestamp))
        );
    }
    rig.assert_no_leaked_leases();
}

#[test]
fn cancel_without_a_series_does_nothing_and_does_not_poison_the_next_one() {
    let rig = Rig::new("idle-cancel");
    rig.recorder.cancel();
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(full_frame_request(by_frames(3))) else {
        panic!("устаревшая отмена не должна убивать новую серию");
    };
    rig.feed_until_idle(50);
    let (last, _) = rig.finished_series();
    assert_eq!(closed_summary(&last).outcome, SeriesOutcome::Completed);
}

#[test]
fn dropping_the_recorder_mid_series_cancels_it_and_returns_every_frame() {
    let Rig {
        stream,
        root,
        recorder,
        registry: _registry,
        ..
    } = {
        let rig = Rig::new("drop");
        let BeginOutcome::Started(_) =
            rig.begin_with_first_frame(full_frame_request(SeriesTarget::ByDuration(Duration::from_secs(3600))))
        else {
            panic!("серия не началась");
        };
        rig.offer_frames_paced(4);
        rig
    };
    drop(recorder);
    let counters = stream.counters();
    assert_eq!(counters.leaked_leases, 0, "{counters:?}");
    assert_eq!(counters.frames_outstanding, 0, "{counters:?}");
    let series: Vec<_> = root.entries();
    assert_eq!(series.len(), 1);
    let reader = raw_series::SeriesReader::open(&series[0]).expect("серия читается");
    assert_eq!(
        reader.completion(),
        raw_series::SeriesCompletion::Finished(SeriesOutcome::Cancelled),
        "уничтожение ручки закрывает серию честным исходом"
    );
}

#[test]
fn invalid_requests_are_refused_before_touching_the_camera() {
    let rig = Rig::new("invalid");
    let zero_duration = full_frame_request(SeriesTarget::ByDuration(Duration::ZERO));
    let empty_crops = SeriesRequest {
        regions: RegionPlan::Crops(Vec::new()),
        ..full_frame_request(by_frames(1))
    };
    let twice = CropRequest {
        placement: CropPlacement::Center,
        size: CropSize::ConfigDefault,
    };
    let duplicate_crops = SeriesRequest {
        regions: RegionPlan::Crops(vec![twice, twice]),
        ..full_frame_request(by_frames(1))
    };
    for request in [zero_duration, empty_crops, duplicate_crops] {
        assert!(
            matches!(
                rig.recorder.begin(request),
                BeginOutcome::Unavailable(UnavailableReason::InvalidRequest(_))
            ),
            "запрос противоречит сам себе"
        );
    }
    assert!(matches!(
        rig.recorder.status(),
        raw_series_recorder::RecorderStatus::Idle { last: None }
    ));
}

#[test]
fn viewfinder_counters_show_recorder_did_not_starve_the_viewfinder() {
    let rig = Rig::new("viewfinder");
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(full_frame_request(by_frames(10))) else {
        panic!("серия не началась");
    };
    let viewfinder_frames = rig.feed_until_idle(100);
    let counters = rig.stream.counters();
    assert!(
        viewfinder_frames >= 5,
        "видоискатель получил {viewfinder_frames} кадров за серию"
    );
    assert!(
        counters.lossless_frames_queued >= 10,
        "очередь рекордера приняла кадры: {counters:?}"
    );
    assert!(
        rig.reads.load(Ordering::SeqCst) >= 10,
        "порт прочитал каждый записанный кадр"
    );
}
