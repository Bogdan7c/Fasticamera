//! Приём картинок: берутся только кадры окна просьбы, отказ диска не теряется молча.

use std::num::{NonZeroU32, NonZeroUsize};

use render_loop::vulkan_backend::PictureSum;

use super::*;
use crate::test_dirs::ScratchDir;

fn config() -> FrameExportConfig {
    FrameExportConfig {
        queue_pictures: NonZeroUsize::MIN,
        picture_lag_frames: NonZeroU32::new(3).unwrap(),
        png_threads: NonZeroUsize::MIN,
    }
}

fn offer(spool: &PictureSpool, sequence: u64) {
    let picture = ReadyPicture {
        width: 1,
        height: 1,
        format: SumPixelFormat::Rgba8,
        bytes: sequence.to_le_bytes()[..4].to_vec(),
    };
    let frame = VideoFrameSum {
        sequence: Some(sequence),
        pts_ns: 100,
        picture: PictureSum {
            crc32c: 0,
            width: 1,
            height: 1,
            format: SumPixelFormat::Rgba8,
        },
    };
    spool.offer(&frame, picture);
}

#[test]
fn only_pictures_close_to_a_wanted_frame_reach_the_disk() {
    let scratch = ScratchDir::new("export-spool").unwrap();
    let selection = Arc::new(ExportSelection::Listed([10].into()));
    let spool = PictureSpool::start(scratch.path(), selection, config()).unwrap();
    offer(&spool, 1);
    spool.begin();
    offer(&spool, 2);
    for index in 0..20 {
        spool.reached(index);
        offer(&spool, 100 + index);
    }
    let written = spool.finish().unwrap();
    // Картинки до начала и до первого кадра материала не взяты; дальше — пока кадр 10 в окне из трёх назад.
    let sequences: Vec<u64> = written.iter().map(|picture| picture.seq).collect();
    assert_eq!(sequences, [110, 111, 112, 113]);
    assert_eq!(std::fs::read(&written[1].path).unwrap(), 111_u32.to_le_bytes());
}

#[test]
fn a_failed_write_is_reported_and_does_not_stall_the_renderer() {
    let scratch = ScratchDir::new("export-spool-broken").unwrap();
    let spool = PictureSpool::start(scratch.path(), Arc::new(ExportSelection::All), config()).unwrap();
    std::fs::remove_dir(scratch.path().join(PENDING_DIR)).unwrap();
    spool.begin();
    spool.reached(0);
    // Картинок больше, чем мест в очереди: поток записи обязан вычитывать их и после сбоя.
    for sequence in 0..8 {
        offer(&spool, sequence);
    }
    assert!(matches!(spool.finish(), Err(ExportError::Spool(_))));
}
