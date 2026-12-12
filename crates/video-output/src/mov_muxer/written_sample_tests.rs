//! Размер сэмпла, который муксер возвращает после записи видеокадра, — это размер В ФАЙЛЕ.
//!
//! Журнал «чёрного ящика» пишет именно его, и инструмент на ПК сверяет по нему пакеты файла с журналом.
//! Стенд ПК поймал расхождение на 2 байта у ключевых кадров: кодер стенда отдаёт стартовые коды по 3 байта,
//! а муксер кладёт длины по 4 байта. Эти тесты закрепляют, что возвращается размер после перевода.

use std::io::Cursor;

use video_contract::{ContainerFormat, SegmentPolicy, VideoCodec, VideoColorProfile};

use super::{MovMuxerConfig, MovVideoTrackConfig, QuickTimeMovMuxer, WrittenVideoSample};

/// Муксер HEVC без звука в память (запись на диск здесь не нужна).
fn new_hevc_muxer() -> QuickTimeMovMuxer<Cursor<Vec<u8>>> {
    QuickTimeMovMuxer::create(
        Cursor::new(Vec::new()),
        MovMuxerConfig {
            container: ContainerFormat::Mov,
            video: MovVideoTrackConfig {
                codec: VideoCodec::Hevc,
                width: 128,
                height: 96,
                fps: 60,
                orientation_hint_degrees: 0,
                color: VideoColorProfile::Sdr8Rec709,
                hdr_peak_nits: 1000,
            },
            audio: None,
            segment_policy: SegmentPolicy::SingleFile,
        },
    )
    .expect("муксер создаётся")
}

#[test]
fn three_byte_start_codes_grow_by_one_byte_per_nal_in_the_file() {
    let mut muxer = new_hevc_muxer();
    // Два NAL по 3 байта, каждый со стартовым кодом 00 00 01: пакет кодера 12 байт.
    let payload = [0, 0, 1, 0x26, 0x01, 0xAA, 0, 0, 1, 0x02, 0x01, 0xBB];

    let written = muxer.write_video_frame(0, true, &payload).expect("кадр принят");

    // В файле каждый NAL — длина 4 байта + 3 байта NAL: 2 × 7 = 14, на 2 байта больше пакета кодера.
    assert_eq!(written, WrittenVideoSample { size_bytes: 14 });
}

#[test]
fn four_byte_start_codes_keep_the_packet_size() {
    let mut muxer = new_hevc_muxer();
    // Так отдаёт MediaCodec на телефоне: код 00 00 00 01 заменяется длиной того же размера.
    let payload = [0, 0, 0, 1, 0x26, 0x01, 0xAA, 0, 0, 0, 1, 0x02, 0x01, 0xBB];

    let written = muxer.write_video_frame(0, true, &payload).expect("кадр принят");

    assert_eq!(written.size_bytes as usize, payload.len());
}

#[test]
fn a_rejected_frame_reports_no_sample_and_does_not_count_as_written() {
    let mut muxer = new_hevc_muxer();
    let payload = [0, 0, 0, 1, 0x26, 0x01, 0xAA];
    muxer
        .write_video_frame(16_667, true, &payload)
        .expect("первый кадр принят");

    // Метка не выросла — муксер отказывает, сэмпла в файле нет, и размера для журнала тоже нет.
    let rejected = muxer.write_video_frame(16_667, false, &payload);

    assert!(rejected.is_err(), "повтор метки отвергается: {rejected:?}");
    assert_eq!(muxer.video_frames_written(), 1, "в файле только первый кадр");
}
