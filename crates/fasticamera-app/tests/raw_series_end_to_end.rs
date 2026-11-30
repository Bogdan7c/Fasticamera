//! Сквозной тест записи серий (denoise 01, пакет P5): камера → рекордер → файлы → читатель → GPU.
//!
//! Камера подставная (настоящий `RawFrameStream`, кадры с байтами RAW10), всё остальное настоящее: рекордер,
//! рабочий начала серий, сервис затвора, формат серии, предпросмотр мозаики на GPU.
//!
//! Что доказывается:
//! * затвор пишет серию, и кадры из неё, прогнанные через ISP на GPU вместе с паспортом из файла, дают ТЕ ЖЕ пиксели,
//!   что исходные байты с исходным паспортом (запись ничего не испортила: ни байты, ни паспорт);
//! * два входа (затвор и граница сценария) на одной камере пишут одинаковые кадры: байты и паспорт те же,
//!   различаются только номер серии, время и происхождение;
//! * плашка оператора показывает статус записи, пока идёт серия, и итог после неё;
//! * сборка без GPU пропускает только GPU-часть (политика соседних GPU-тестов).

#![cfg(all(feature = "raw-series", not(target_os = "android")))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod raw_series_support;

use std::sync::Arc;
use std::time::Duration;

use camera_screen::ScreenAction;
use camera_screen::shutter::{CaptureOutcome, ShotRequest, ShotRequestId};
use fasticamera::camera_screen_capture::{SubmitOutcome, SubmitRejection};
use fasticamera::camera_screen_input::{ScreenInput, screen_input_channel};
use fasticamera::series_recording::series_run::{RunPoll, SeriesRun};
use raw_series::{RecordedFrame, SeriesOrigin, SeriesOutcome, SeriesReader, verify};
use raw_series_recorder::{RegionPlan, SeriesTarget};
use raw_series_support::gpu::{gpu_context_or_skip, params_of, pixels_of, render_frame};
use raw_series_support::{CYCLE, Stand, bytes_of_frame, capture_details_of, wait_for};
use shell_contract::clock::MonotonicNanos;

fn shot(id: u64) -> ShotRequest {
    use camera_contract::ids::LensFacing;
    use camera_contract::zoom::{ZoomCatalog, ZoomFraming, ZoomRatio};
    use camera_screen::settings::{AspectRatio, FlashMode, RawCapture};
    use camera_screen::shutter::PrimaryFormat;
    use shell_contract::orientation::DeviceOrientation;
    ShotRequest {
        request: ShotRequestId(id),
        pressed_at: MonotonicNanos::from_nanos(0),
        framing: ZoomFraming {
            aspect: AspectRatio::FourByThree.crop_aspect(),
            facing: LensFacing::Back,
            ratio: ZoomRatio::ONE,
            catalog: Arc::new(ZoomCatalog::default()),
        },
        orientation: DeviceOrientation::Portrait,
        primary_format: PrimaryFormat::Heif,
        flash: FlashMode::Off,
        raw: RawCapture::Off,
        aspect: AspectRatio::FourByThree,
    }
}

/// Серия ровно по `CYCLE` кадров: по длине она покрывает цикл камеры один раз.
fn cycle_target() -> SeriesTarget {
    SeriesTarget::ByFrames(u32::try_from(CYCLE).expect("цикл мал").try_into().expect("не ноль"))
}

/// Снимает серию через затвор и возвращает каталог серии (после `Finished(Saved)`).
fn shoot_with_shutter(stand: &Stand) -> std::path::PathBuf {
    let (sender, mut receiver) = screen_input_channel(16);
    stand.session.completion_slot().attach(sender.injector());
    let service = stand.session.capture_service();
    let outcome = service.submit(shot(1), look_neutral(), MonotonicNanos::from_nanos(0));
    assert_eq!(outcome, SubmitOutcome::Accepted);
    let mut answers = Vec::new();
    wait_for("ответы экрану: Secured и Finished", || {
        while let Some(answer) = receiver.try_next() {
            answers.push(answer);
        }
        answers.len() >= 2
    });
    assert_eq!(
        answers,
        vec![
            ScreenInput::action(ScreenAction::CaptureSecured {
                request: ShotRequestId(1)
            }),
            ScreenInput::action(ScreenAction::CaptureFinished {
                request: ShotRequestId(1),
                outcome: CaptureOutcome::Saved
            }),
        ],
        "затвор: серия началась, затем сохранена"
    );
    last_series_directory(stand)
}

fn look_neutral() -> look_contract::LookRecipe {
    look_contract::LookRecipe {
        base: look_contract::ToneBaseModel::Agx,
        settings: look_contract::LookSettings::NEUTRAL,
    }
}

fn last_series_directory(stand: &Stand) -> std::path::PathBuf {
    let raw_series_recorder::RecorderStatus::Idle { last: Some(last) } = stand.session.access().recorder.status()
    else {
        panic!("после серии ждали итог");
    };
    last.directory
}

#[test]
fn shutter_series_replayed_through_the_isp_gives_the_same_pixels_as_the_source_frames() {
    let mut stand = Stand::start("shutter-gpu", Duration::from_millis(100));
    // Длина серии по затвору — 100 мс сцены: около шести кадров при 60 к/с.
    let directory = shoot_with_shutter(&stand);
    stand.stop_camera();

    let mut reader = SeriesReader::open(&directory).expect("серия читается");
    let written = reader.written_frames().len();
    assert!(written >= 3, "в серии есть кадры: {written}");
    assert_eq!(reader.manifest().origin, SeriesOrigin::Shutter);
    let report = verify(&directory).expect("проверка");
    assert!(report.is_usable(), "серия годна: {:?}", report.problems);

    let Some(context) = gpu_context_or_skip() else { return };
    let mut distinct_images = std::collections::BTreeSet::new();
    for position in 0..written {
        let frame: RecordedFrame = reader
            .read_frame(raw_series::FrameIndex(position as u64))
            .expect("кадр");
        let region = frame.region("full").expect("весь кадр");
        let sequence = frame.passport.sequence.0;
        // Записанная сторона: байты и паспорт ИЗ ФАЙЛА.
        let recorded_params = params_of(&frame.passport.stream, &frame.passport.capture);
        let recorded = render_frame(
            &context,
            region.rect.size.width,
            region.rect.size.height,
            region.row_stride_bytes,
            &region.bytes,
            &recorded_params,
        );
        // Исходная сторона: байты камеры и паспорт, который ей отдали.
        let original_capture = camera_contract::frame_passport::FrameCaptureMeta::Paired(capture_details_of(sequence));
        let original_params = params_of(&stand.passport, &original_capture);
        let direct = render_frame(
            &context,
            raw_series_support::BUFFER_SIZE.width,
            raw_series_support::BUFFER_SIZE.height,
            raw_series_support::ROW_STRIDE_BYTES,
            &bytes_of_frame(sequence),
            &original_params,
        );
        assert_eq!(
            pixels_of(&recorded),
            pixels_of(&direct),
            "кадр {sequence}: после записи и чтения картинка отличается от исходной"
        );
        distinct_images.insert(pixels_of(&recorded));
    }
    assert!(
        distinct_images.len() > 1,
        "кадры цикла различаются: сравнение не пустое"
    );
    raw_series_support::gpu::assert_clean(&context);
}

/// Серия по входу «сценарий»: та же рабочая нить, что у затвора, происхождение `Scenario`.
fn record_with_scenario_boundary(stand: &Stand) -> std::path::PathBuf {
    let access = stand.session.access();
    let run = SeriesRun::submit(
        &access.worker,
        Arc::clone(&access.refusals),
        cycle_target(),
        RegionPlan::FullFrame,
    )
    .expect("рекордер свободен");
    let mut ended = None;
    wait_for("конец серии сценария", || match run.poll() {
        RunPoll::Ended { end, .. } => {
            ended = Some(end);
            true
        }
        RunPoll::Refused(outcome) => panic!("серия сценария не началась: {outcome:?}"),
        RunPoll::Pending { .. } => false,
    });
    assert!(ended.is_some());
    last_series_directory(stand)
}

/// Серия по входу «затвор» с той же длиной в кадрах (через общий вход, чтобы длина совпала точно).
fn record_with_shutter_boundary(stand: &Stand) -> std::path::PathBuf {
    let access = stand.session.access();
    // Затвор строит свою заявку внутри сервиса (длина в секундах); для сравнения кадров нужна та же длина в
    // кадрах, поэтому здесь затвор представлен тем же рабочим, а происхождение задаётся как у затвора.
    let (events, receiver) = std::sync::mpsc::channel();
    access
        .worker
        .try_submit(
            raw_series_recorder::SeriesRequest {
                origin: SeriesOrigin::Shutter,
                target: cycle_target(),
                regions: RegionPlan::FullFrame,
            },
            Box::new(move |event| {
                let _ = events.send(event);
            }),
        )
        .expect("рекордер свободен");
    let mut terminal = None;
    wait_for("конец серии затвора", || {
        while let Ok(event) = receiver.try_recv() {
            terminal = Some(event);
        }
        matches!(
            terminal,
            Some(fasticamera::series_recording::begin_worker::SeriesEvent::Ended(_))
        )
    });
    last_series_directory(stand)
}

/// Кадры серии как наборы (байты области, паспорт потока, метаданные кадра без номеров и времени).
fn frame_contents(directory: &std::path::Path) -> Vec<(Vec<u8>, String)> {
    let mut reader = SeriesReader::open(directory).expect("серия читается");
    let count = reader.written_frames().len();
    let mut contents = Vec::new();
    for position in 0..count {
        let frame = reader
            .read_frame(raw_series::FrameIndex(position as u64))
            .expect("кадр");
        let bytes = frame.region("full").expect("весь кадр").bytes.clone();
        let capture = match &frame.passport.capture {
            camera_contract::frame_passport::FrameCaptureMeta::Paired(details) => {
                (details.result.sensitivity_iso, details.result.exposure_time)
            }
            camera_contract::frame_passport::FrameCaptureMeta::Missing { .. } => (None, None),
        };
        contents.push((bytes, format!("{:?}", capture)));
    }
    contents.sort();
    contents
}

#[test]
fn shutter_and_scenario_entries_write_the_same_frames_and_differ_only_in_identity() {
    let mut stand = Stand::start("two-entries", Duration::from_millis(100));
    let shutter_dir = record_with_shutter_boundary(&stand);
    let scenario_dir = record_with_scenario_boundary(&stand);
    stand.stop_camera();
    assert_ne!(shutter_dir, scenario_dir, "две серии — два каталога");

    let shutter = SeriesReader::open(&shutter_dir).expect("серия затвора");
    let scenario = SeriesReader::open(&scenario_dir).expect("серия сценария");
    // Различается происхождение, номер и время — это ожидаемо.
    assert_eq!(shutter.manifest().origin, SeriesOrigin::Shutter);
    assert_eq!(
        scenario.manifest().origin,
        SeriesOrigin::Scenario {
            name: "raw-series".to_owned()
        }
    );
    assert_ne!(shutter.manifest().series_id, scenario.manifest().series_id);
    // Совпадает всё, что относится к кадрам: паспорт потока, раскладка буфера, области, размер кадра.
    assert_eq!(shutter.manifest().stream, scenario.manifest().stream);
    assert_eq!(shutter.manifest().buffer, scenario.manifest().buffer);
    assert_eq!(shutter.manifest().regions, scenario.manifest().regions);
    assert_eq!(shutter.manifest().frame_bytes, scenario.manifest().frame_bytes);
    assert_eq!(shutter.manifest().counters.written, CYCLE);
    assert_eq!(scenario.manifest().counters.written, CYCLE);
    // Кадры (байты и метаданные) те же: камера циклична, обе серии покрыли цикл целиком.
    assert_eq!(frame_contents(&shutter_dir), frame_contents(&scenario_dir));
    for directory in [&shutter_dir, &scenario_dir] {
        let report = verify(directory).expect("проверка");
        assert!(report.is_usable(), "{directory:?}: {:?}", report.problems);
    }
}

#[test]
fn recorder_busy_with_a_scenario_series_rejects_the_shutter_as_busy_and_the_plate_follows_the_state() {
    let mut stand = Stand::start("busy-plate", Duration::from_millis(100));
    let access = stand.session.access();
    // Длинная серия по кадрам, пока её не отменят.
    let long = SeriesRun::submit(
        &access.worker,
        Arc::clone(&access.refusals),
        SeriesTarget::ByFrames(100_000.try_into().expect("не ноль")),
        RegionPlan::FullFrame,
    )
    .expect("свободен");
    wait_for("серия началась", || {
        matches!(long.poll(), RunPoll::Pending { started: Some(_) })
    });
    assert_eq!(
        stand
            .session
            .capture_service()
            .submit(shot(9), look_neutral(), MonotonicNanos::from_nanos(0)),
        SubmitOutcome::Rejected(SubmitRejection::Busy),
        "пока идёт серия сценария, затвор отказывает"
    );
    wait_for("плашка показала запись", || {
        stand
            .prompts
            .shown
            .lock()
            .expect("замок")
            .iter()
            .any(|prompt| prompt.headline() == "REC · идёт запись")
    });
    access.recorder.cancel();
    wait_for("серия закончилась", || {
        matches!(long.poll(), RunPoll::Ended { .. })
    });
    let RunPoll::Ended { end, .. } = long.poll() else {
        panic!("серия не закончилась");
    };
    let fasticamera::series_recording::begin_worker::SeriesEnd::Closed(last) = end else {
        panic!("итог серии пропал");
    };
    let raw_series_recorder::SeriesResult::Closed(summary) = &last.result else {
        panic!("манифест не закрыт");
    };
    assert_eq!(summary.outcome, SeriesOutcome::Cancelled);
    wait_for(
        "плашка показала итог последней серии",
        || {
            stand
                .prompts
                .shown
                .lock()
                .expect("замок")
                .iter()
                .any(|prompt| prompt.detail().contains("отменена"))
        },
    );
    stand.stop_camera();
    assert_eq!(stand.stream.counters().leaked_leases, 0, "рекордер не ломает лизинг");
}

/// Исчерпание пула reader-а посреди серии — задержка кадра, а не потеря: в итоге, манифесте, проверке и на
/// плашке — «исчерпаний пула 1», потери камеры посчитаны и равны нулю, кадры серии без дыр.
#[test]
fn pool_exhaustion_during_a_series_is_reported_as_exhaustion_with_zero_camera_losses() {
    let mut stand = Stand::start("pool-exhausted", Duration::from_millis(100));
    let access = stand.session.access();
    let run = SeriesRun::submit(
        &access.worker,
        Arc::clone(&access.refusals),
        SeriesTarget::ByFrames(40.try_into().expect("не ноль")),
        RegionPlan::FullFrame,
    )
    .expect("рекордер свободен");
    wait_for("серия началась", || {
        matches!(run.poll(), RunPoll::Pending { started: Some(_) })
    });
    stand.note_reader_pool_exhausted();
    wait_for("серия закончилась", || {
        matches!(run.poll(), RunPoll::Ended { .. })
    });
    let RunPoll::Ended { end, .. } = run.poll() else {
        panic!("серия не закончилась");
    };
    let fasticamera::series_recording::begin_worker::SeriesEnd::Closed(last) = end else {
        panic!("итог серии пропал");
    };
    assert_eq!(last.reader_pool_exhaustions, 1);
    assert_eq!(last.camera_lost_frames, raw_series::CameraLostFrames::Counted(0));

    // Манифест на диске: оба счётчика под новыми ключами.
    let manifest_text = std::fs::read_to_string(last.directory.join("series.json")).expect("манифест");
    let manifest: serde_json::Value = serde_json::from_str(&manifest_text).expect("JSON");
    assert_eq!(manifest["counters"]["reader_pool_exhaustions"], 1);
    assert_eq!(
        manifest["counters"]["camera_lost_frames"],
        serde_json::json!({ "counted": 0 })
    );
    let report = verify(&last.directory).expect("проверка");
    assert!(report.is_usable(), "{:?}", report.problems);
    assert!(
        report.timestamps.gaps.is_empty(),
        "кадр задержан, а не потерян: {:?}",
        report.timestamps
    );
    assert_eq!(report.sequence_losses.unnamed_total, 0);

    wait_for(
        "плашка показала итог с исчерпанием пула",
        || {
            stand
                .prompts
                .shown
                .lock()
                .expect("замок")
                .iter()
                .any(|prompt| prompt.detail().ends_with("годна, исчерпаний пула 1"))
        },
    );
    stand.stop_camera();
    assert_eq!(stand.stream.camera_losses().lost_frames, 0);
}
