//! Снимок на ПК до файлов на диске: настоящая служба `photo-output` с частями настольной сборки.
//! Подставлены только рендер (тест сам шлёт его события), часы и каталог камер.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

/// Кадр-образец из тестов службы: те же факты, что проверяет сам `photo-output`.
#[path = "../../photo-output/tests/service_support/facts.rs"]
#[allow(dead_code, reason = "из образца берётся не всё")]
mod facts;
mod still_support;

use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use camera_contract::ids::CameraId;
use camera_source::{NoticeBoard, NoticeKind};
use desktop_platform::run_journal::RunJournal;
use desktop_platform::still::heif_config::DesktopStillConfig;
use desktop_platform::stubs::media_store::DesktopMediaStore;
use desktop_platform::stubs::still_encoders::{DesktopHeifEncoder, DesktopJpegCompressor, HEIF_NOTICE_KEY};
use photo_output::exif::{CameraDescription, CaptureMoment};
use photo_output::service::{
    CameraCatalog, PhotoFileFormats, PrimaryTargetSink, RenderUnavailable, StillPhaseSink, StillService,
    StillServiceConfig, StillServiceDeps, WallClock,
};
use shell_contract::time_source::SystemTimeSource;
use still_contract::develop::{DevelopEvent, PrimaryTarget, PrimaryTargetOffer};
use still_contract::phase::{StillFailure, StillPhase};
use still_contract::plan::{PrimaryFormat, RawOutput, StillId};
use still_contract::shot::{OwnedPixels, Rgba8Image};
use still_support::heic::{assert_quadrants_rotated_clockwise, quadrant_rgba, read_heic};
use still_support::{TestDir, assert_pixel, decode, journal};

const WAIT: Duration = Duration::from_secs(10);
/// 2026-11-22 10:15:30.123 UTC.
const SHOT_MILLIS: i64 = 1_795_342_530_123;
const SHOT_STEM: &str = "IMG_20261122_101530_123";

struct Clock;

impl WallClock for Clock {
    fn now(&self) -> CaptureMoment {
        CaptureMoment {
            utc_millis: SHOT_MILLIS,
            utc_offset_minutes: 0,
        }
    }
}

struct Cameras;

impl CameraCatalog for Cameras {
    fn describe_camera(&self, _camera: &CameraId) -> Option<CameraDescription> {
        Some(CameraDescription {
            make: "PC".to_owned(),
            model: "fasticamera-desktop".to_owned(),
            unique_camera_model: "PC scene camera".to_owned(),
            software: "test".to_owned(),
            lens: None,
        })
    }
}

struct Phases(Mutex<Sender<StillPhase>>);

impl StillPhaseSink for Phases {
    fn report_phase(&self, phase: StillPhase) {
        self.0.lock().unwrap().send(phase).unwrap();
    }
}

struct Targets(Mutex<Sender<PrimaryTargetOffer>>);

impl PrimaryTargetSink for Targets {
    fn offer_primary_target(&self, offer: PrimaryTargetOffer) -> Result<(), RenderUnavailable> {
        self.0.lock().unwrap().send(offer).map_err(|_| RenderUnavailable)
    }
}

/// Что рендер отдаёт службе как прочитанную картинку.
fn quadrant_image() -> Rgba8Image {
    let size = camera_contract::geometry::PixelSize {
        width: still_support::heic::WIDTH,
        height: still_support::heic::HEIGHT,
    };
    Rgba8Image::new(size, Arc::new(OwnedPixels(quadrant_rgba()))).unwrap()
}

/// Настройки снимка, в которых вместо `heif-enc` стоит `program`.
fn still_config(program: &str) -> DesktopStillConfig {
    DesktopStillConfig {
        heif_enc_program: program.into(),
        ..DesktopStillConfig::default()
    }
}

/// Один снимок с DNG в папку `photos`: возвращает итоговую фазу.
fn shoot(
    photos: &Path,
    journal: &RunJournal,
    notices: &NoticeBoard,
    format: PrimaryFormat,
    config: DesktopStillConfig,
    image: Rgba8Image,
) -> StillPhase {
    let (phase_tx, phases) = mpsc::channel();
    let (target_tx, targets) = mpsc::channel();
    let deps = StillServiceDeps {
        store: Arc::new(DesktopMediaStore::new(photos.to_owned(), journal.clone())),
        heif: Arc::new(DesktopHeifEncoder::new(journal.clone(), config).with_notices(notices.clone())),
        jpeg: Arc::new(DesktopJpegCompressor::new(journal.clone())),
        formats: Arc::new(PhotoFileFormats),
        clock: Arc::new(Clock),
        time: SystemTimeSource::shared(),
        cameras: Arc::new(Cameras),
        phases: Arc::new(Phases(Mutex::new(phase_tx))),
        targets: Arc::new(Targets(Mutex::new(target_tx))),
    };
    let service = StillService::start(StillServiceConfig::default(), deps).unwrap();
    let handle = service.handle();
    handle.begin_still(handle.try_admit(StillId(1)).unwrap()).unwrap();
    handle
        .submit_develop_event(DevelopEvent::Secured {
            facts: facts::facts_for(1, format, RawOutput::Dng),
            raw: Some(facts::raw_for()),
        })
        .unwrap();
    let offer = targets.recv_timeout(WAIT).expect("служба предложила цель");
    assert!(
        matches!(
            offer,
            PrimaryTargetOffer::Ready {
                target: PrimaryTarget::Readback,
                ..
            }
        ),
        "{offer:?}"
    );
    handle
        .submit_develop_event(DevelopEvent::PrimaryReadback { id: StillId(1), image })
        .unwrap();
    loop {
        let phase = phases.recv_timeout(WAIT).expect("снимок дошёл до итога");
        if !matches!(phase, StillPhase::Secured { .. }) {
            return phase;
        }
    }
}

/// Имена всех файлов склада, включая скрытые черновики.
fn files_under(root: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// В папке ровно `.JPG` и `.DNG` без черновиков; JPEG читается и несёт цвет кадра, ICC и Exif.
fn assert_jpeg_and_dng(photos: &Path) {
    let files = files_under(photos);
    let names: Vec<_> = files.iter().filter_map(|path| path.file_name()?.to_str()).collect();
    assert_eq!(
        names,
        [format!("{SHOT_STEM}.DNG"), format!("{SHOT_STEM}.JPG")].as_slice()
    );
    let dng = std::fs::read(&files[0]).unwrap();
    assert!(dng.starts_with(b"II*\0"), "DNG — это TIFF");
    let picture = decode(&std::fs::read(&files[1]).unwrap());
    assert_eq!((picture.width, picture.height), (8, 6));
    assert_pixel(&picture, 4, 3, [90, 90, 90], 3);
    assert!(picture.icc.is_some(), "профиль sRGB в файле снимка");
    assert!(picture.exif.is_some(), "Exif вставлен службой");
}

#[test]
fn a_jpeg_shot_leaves_jpeg_and_dng_without_drafts_and_without_notices() {
    let dir = TestDir::new("shot-jpeg");
    let photos = dir.path().join("photos");
    let notices = NoticeBoard::default();

    let phase = shoot(
        &photos,
        &journal(&dir),
        &notices,
        PrimaryFormat::Jpeg,
        DesktopStillConfig::default(),
        facts::readback_for(90),
    );

    assert!(matches!(phase, StillPhase::Saved { .. }), "{phase:?}");
    assert_jpeg_and_dng(&photos);
    assert!(notices.snapshot().is_empty());
}

#[test]
fn a_heif_shot_leaves_a_real_heic_with_rotation_exif_and_srgb_next_to_the_dng() {
    let dir = TestDir::new("shot-heic");
    let photos = dir.path().join("photos");
    let notices = NoticeBoard::default();

    let phase = shoot(
        &photos,
        &journal(&dir),
        &notices,
        PrimaryFormat::Heif,
        DesktopStillConfig::default(),
        quadrant_image(),
    );

    assert!(matches!(phase, StillPhase::Saved { .. }), "{phase:?}");
    assert!(notices.snapshot().is_empty(), "замены формата не было");
    let files = files_under(&photos);
    let names: Vec<_> = files.iter().filter_map(|path| path.file_name()?.to_str()).collect();
    assert_eq!(
        names,
        [format!("{SHOT_STEM}.DNG"), format!("{SHOT_STEM}.HEIC")].as_slice()
    );
    assert!(std::fs::read(&files[0]).unwrap().starts_with(b"II*\0"));
    let heic = read_heic(&files[1]);
    // Поворот записан свойством контейнера (90° по часовой = 270° против), пиксели не вращались.
    assert!(heic.info.contains("angle (ccw): 270"), "{}", heic.info);
    assert!(
        heic.info.contains("transfer characteristics: 13") && heic.info.contains("matrix coefficients: 6"),
        "{}",
        heic.info
    );
    assert!(heic.icc.is_some(), "профиль sRGB в файле снимка");
    assert_quadrants_rotated_clockwise(&heic);
    let exif = heic.exif.expect("Exif в HEIC");
    for expected in ["PC", "fasticamera-desktop", "2026:11:22 10:15:30"] {
        assert!(
            exif.windows(expected.len()).any(|window| window == expected.as_bytes()),
            "в Exif нет «{expected}»"
        );
    }
}

#[test]
fn a_heif_shot_without_the_program_is_written_as_jpeg_and_the_board_says_what_is_missing() {
    let dir = TestDir::new("shot-heif-missing");
    let photos = dir.path().join("photos");
    let notices = NoticeBoard::default();

    let phase = shoot(
        &photos,
        &journal(&dir),
        &notices,
        PrimaryFormat::Heif,
        still_config("/nonexistent/heif-enc"),
        facts::readback_for(90),
    );

    assert!(matches!(phase, StillPhase::Saved { .. }), "{phase:?}");
    assert_jpeg_and_dng(&photos);
    let board = notices.snapshot();
    assert_eq!(board.len(), 1);
    assert_eq!(
        (board[0].key.as_str(), board[0].kind),
        (HEIF_NOTICE_KEY, NoticeKind::NotFulfilled)
    );
    let text = &board[0].text;
    assert!(
        text.contains("/nonexistent/heif-enc не найдена") && text.contains("libheif") && text.contains("JPEG"),
        "{text}"
    );
}

#[test]
fn a_crashing_heif_program_fails_the_shot_with_the_reason_and_leaves_no_files() {
    let dir = TestDir::new("shot-heif-crash");
    let photos = dir.path().join("photos");
    let notices = NoticeBoard::default();

    let phase = shoot(
        &photos,
        &journal(&dir),
        &notices,
        PrimaryFormat::Heif,
        // Запускается, но всегда кончается кодом 1.
        still_config("false"),
        quadrant_image(),
    );

    let StillPhase::Failed {
        failure: StillFailure::Encode(reason),
        ..
    } = phase
    else {
        panic!("ждали отказ кодера, а не {phase:?}");
    };
    assert!(
        reason.contains("heif-enc") && reason.contains("exit status: 1"),
        "{reason}"
    );
    assert!(files_under(&photos).is_empty(), "ни HEIC, ни DNG, ни черновиков");
}
