//! Общее для тестов снимка ПК: временная папка, журнал прогона и декодер JPEG.
#![allow(dead_code, reason = "каждый тестовый бинарь берёт свою часть")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в тестах падение — способ сообщить о провале"
)]

pub mod heic;

use std::path::{Path, PathBuf};

use desktop_platform::run_journal::RunJournal;
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;

/// Временная папка теста; имя уникально по метке и процессу.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("desktop-still-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("временная папка {} не убрана: {error}", self.0.display());
        }
    }
}

pub fn journal(dir: &TestDir) -> RunJournal {
    // Журналу этих проверок время не нужно: часы стоят.
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
    RunJournal::open(dir.path(), time).unwrap()
}

/// Что декодер прочитал из файла.
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// RGB построчно.
    pub rgb: Vec<u8>,
    pub icc: Option<Vec<u8>>,
    /// Прореживание компонент Y, Cb, Cr из заголовка кадра.
    pub sampling: [(u8, u8); 3],
    pub exif: Option<Vec<u8>>,
}

pub fn decode(jpeg: &[u8]) -> Picture {
    let mut decoder = JpegDecoder::new(ZCursor::new(jpeg));
    let rgb = decoder.decode().expect("JPEG декодируется");
    let info = decoder.info().unwrap();
    Picture {
        width: usize::from(info.width),
        height: usize::from(info.height),
        rgb,
        icc: decoder.icc_profile(),
        sampling: frame_sampling(jpeg),
        exif: decoder.exif().cloned(),
    }
}

/// Факторы прореживания из сегмента SOF0: декодер их наружу не отдаёт.
fn frame_sampling(jpeg: &[u8]) -> [(u8, u8); 3] {
    let mut at = 2;
    while jpeg[at + 1] != 0xC0 {
        at += 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
    }
    // FF C0, длина, точность, высота, ширина, число компонент, дальше тройки «номер, факторы, таблица».
    let factors = |component: usize| {
        let byte = jpeg[at + 11 + component * 3];
        (byte >> 4, byte & 0x0F)
    };
    [factors(0), factors(1), factors(2)]
}

pub fn assert_pixel(picture: &Picture, x: usize, y: usize, expected: [u8; 3], tolerance: u8) {
    let at = (y * picture.width + x) * 3;
    let actual = &picture.rgb[at..at + 3];
    assert!(
        actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= tolerance),
        "точка ({x}, {y}): {actual:?}, ждали {expected:?}"
    );
}
