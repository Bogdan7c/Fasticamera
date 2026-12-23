//! Дорожка кадров-эталонов (FR124): эталоны доходят до запечатанных файлов сцены, выключенная дорожка не
//! оставляет следов, а отстающий писатель кадров сенсора важнее эталона.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use common::*;
use raw_series::reference::{
    REFERENCE_INDEX_FILE_NAME, ReferenceFrameInfo, ReferenceGamut, ReferenceKey, ReferencePixelFormat, ReferenceReader,
    ReferenceSkipReason, ReferenceTransfer,
};
use raw_series_recorder::{ReferenceInput, ReferencePixelSource, ReferenceTrackRequest, StopReason};

/// Пиксели с отметкой «буфер отпущен»: по ней тест знает, что дорожка эталон уже разобрала.
struct Pixels {
    bytes: Result<Vec<u8>, String>,
    released: Arc<AtomicBool>,
}

impl ReferencePixelSource for Pixels {
    fn read(&self) -> Result<Vec<u8>, String> {
        self.bytes.clone()
    }
}

impl Drop for Pixels {
    fn drop(&mut self) {
        self.released.store(true, Ordering::SeqCst);
    }
}

fn info(sequence: u64) -> ReferenceFrameInfo {
    ReferenceFrameInfo {
        key: ReferenceKey {
            sequence,
            sensor_ns: 1_000 + sequence as i64,
        },
        width: 4,
        height: 2,
        format: ReferencePixelFormat::A2b10g10r10Unorm,
        gamut: ReferenceGamut::Srgb,
        transfer: ReferenceTransfer::Sdr,
    }
}

/// Отдаёт эталон и ждёт, пока дорожка отпустит его буфер.
fn offer(input: &ReferenceInput, sequence: u64, bytes: Result<Vec<u8>, String>) {
    let released = Arc::new(AtomicBool::new(false));
    let pixels = Pixels {
        bytes,
        released: Arc::clone(&released),
    };
    input.frame(info(sequence), Box::new(pixels)).expect("сцена открыта");
    wait_for("дорожка отпустила буфер эталона", || {
        released.load(Ordering::SeqCst)
    });
}

fn with_references() -> SceneSetup {
    SceneSetup {
        reference_frames: ReferenceTrackRequest::Record,
        ..SceneSetup::default()
    }
}

#[test]
fn offered_references_end_up_in_the_sealed_scene_with_skips_named() {
    let rig = SceneRig::new("reference-recorded");
    let run = rig.prepare("scene-ref", with_references()).expect("сцена готовится");
    let input = run.scene.reference_input().expect("дорожка открыта");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 4);

    offer(&input, 1, Ok(vec![7; 32]));
    offer(&input, 2, Err("буфер не отобразился".to_owned()));
    input
        .skipped(info(3).key, ReferenceSkipReason::BuffersBusy)
        .expect("сцена открыта");
    offer(&input, 4, Ok(vec![9; 32]));
    let directory = run.directory.clone();
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    finished.assert_verifies();

    let reader = ReferenceReader::open(&directory).unwrap().expect("эталоны есть");
    assert_eq!(
        reader.frames().iter().map(|frame| frame.info).collect::<Vec<_>>(),
        vec![info(1), info(4)]
    );
    assert_eq!(reader.read_pixels(&reader.frames()[1]).unwrap(), vec![9; 32]);
    assert_eq!(
        reader.skipped().iter().map(|skip| skip.reason).collect::<Vec<_>>(),
        vec![ReferenceSkipReason::CopyFailed, ReferenceSkipReason::BuffersBusy]
    );
    assert!(
        input
            .frame(
                info(5),
                Box::new(Pixels {
                    bytes: Ok(vec![0; 32]),
                    released: Arc::default(),
                })
            )
            .is_err(),
        "после конца сцены эталон не принимается"
    );
}

#[test]
fn without_a_request_the_scene_has_no_reference_files() {
    let rig = SceneRig::new("reference-off");
    let run = rig.prepare_ok("scene-off");
    assert!(run.scene.reference_input().is_none());
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 2);
    let directory = run.directory.clone();
    rig.stop_and_finish(run, StopReason::ByUser).assert_verifies();
    assert!(!directory.join(REFERENCE_INDEX_FILE_NAME).exists());
}

#[test]
fn a_reference_yields_to_sensor_frames_waiting_for_the_writer() {
    let gate = WriteGate::closed();
    let _reopen = OpenGateOnDrop(Arc::clone(&gate));
    let (storage, probe) = ScriptedStorage::new(SinkBehavior {
        gate: Some(Arc::clone(&gate)),
        ..SinkBehavior::default()
    });
    let mut config = test_config();
    config.reference_frames.max_writer_backlog_frames = 0;
    let rig = SceneRig::with_options(
        "reference-writer-busy",
        RigOptions {
            config,
            storage,
            ..RigOptions::default()
        },
    );
    let run = rig.prepare("scene-busy", with_references()).expect("сцена готовится");
    let input = run.scene.reference_input().expect("дорожка открыта");
    rig.start_recording(&run, 1);
    // Первый кадр стоит в записи, остальные ждут писателя.
    rig.main.offer_settled(1 + 3);
    wait_for("писатель застрял на кадре", || {
        probe.started.load(Ordering::SeqCst) >= 1
    });
    offer(&input, 1, Ok(vec![1; 32]));

    gate.open();
    wait_for("писатель догнал", || {
        run.scene.snapshot().main.frames_written == 3
    });
    offer(&input, 2, Ok(vec![2; 32]));
    let directory = run.directory.clone();
    rig.stop_and_finish(run, StopReason::ByUser).assert_verifies();

    let reader = ReferenceReader::open(&directory).unwrap().expect("эталоны есть");
    assert_eq!(reader.skipped().len(), 1);
    assert_eq!(reader.skipped()[0].reason, ReferenceSkipReason::WriterBusy);
    assert_eq!(reader.skipped()[0].key, info(1).key);
    assert_eq!(
        reader.frames().iter().map(|frame| frame.info).collect::<Vec<_>>(),
        vec![info(2)]
    );
}

#[test]
fn a_tight_storage_gives_the_whole_scene_to_sensor_frames_and_none_to_references() {
    let config = test_config();
    let reserve = config.free_space_reserve_bytes;
    // Свободного ровно на запас и меньше предела сцены из конфига: всё сверх запаса достаётся кадрам сенсора.
    let free_space_bytes = reserve + config.scene_limit_bytes / 2;
    let rig = SceneRig::with_options(
        "reference-tight-storage",
        RigOptions {
            config,
            free_space_bytes,
            ..RigOptions::default()
        },
    );
    let run = rig.prepare("scene-tight", with_references()).expect("сцена готовится");
    let input = run.scene.reference_input().expect("дорожка открыта");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 2);
    offer(&input, 1, Ok(vec![1; 32]));
    let directory = run.directory.clone();
    rig.stop_and_finish(run, StopReason::ByUser).assert_verifies();

    let reader = ReferenceReader::open(&directory).unwrap().expect("эталоны есть");
    assert!(reader.frames().is_empty(), "эталон жертвуется первым");
    assert_eq!(
        reader.skipped().iter().map(|skip| skip.reason).collect::<Vec<_>>(),
        vec![ReferenceSkipReason::SceneLimit]
    );
}
