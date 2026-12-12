//! Журнал звука Rust-муксера: пометка «ждал старта файла» (`buffered_before_start`) у пакетов, записанных сбросом
//! накопленного при первом видеопакете, и её отсутствие у остальных. Муксер настоящий (в память), журнал настоящий.

use std::io::Cursor;

use frame_journal::BeginOutcome;
use frame_journal::record::MuxerBackend;
use serde_json::Value;
use settings_contract::{DebugSettings, FlightRecorderSwitch};
use video_contract::{ContainerFormat, PcmBitDepth, SegmentPolicy, VideoCodec, VideoColorProfile};
use video_output::{MovAudioTrackConfig, MovMuxerConfig, MovVideoTrackConfig, QuickTimeMovMuxer, SeekableFdWriter};

use super::*;
use crate::flight_recorder::launch::FlightRecorderSection;
use crate::flight_recorder::service_wiring::FlightRecorder;
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, read_journal, sample_start, test_identity};

const SAMPLE_RATE_HZ: u32 = 48_000;
/// Метка первого видеопакета: ноль файла.
const ORIGIN_US: i64 = 1_000_000;

fn lpcm_muxer() -> QuickTimeMovMuxer<SeekableFdWriter<Cursor<Vec<u8>>>> {
    QuickTimeMovMuxer::create(
        SeekableFdWriter::new(Cursor::new(Vec::new())),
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
            audio: Some(MovAudioTrackConfig::lpcm(SAMPLE_RATE_HZ, 2, PcmBitDepth::Bits16)),
            segment_policy: SegmentPolicy::SingleFile,
        },
    )
    .expect("муксер создаётся")
}

/// Чанк в 480 кадров (10 мс) стерео 16 бит, начинающийся через `offset_ms` после нуля файла.
fn chunk(offset_ms: i64) -> MovAudioChunk {
    MovAudioChunk {
        pts_us: ORIGIN_US + offset_ms * 1000,
        frames: 480,
        pcm_bytes: vec![0; 480 * 4],
    }
}

#[test]
fn audio_flushed_at_the_first_video_packet_is_marked_buffered_and_later_audio_is_not() {
    let directory = TempDirectory::new("audio-arrival");
    let section: FlightRecorderSection = serde_json::from_str(&format!(
        r#"{{"directory": {:?}, "launch_override": "on", "layers": ["speed_encoder"]}}"#,
        directory.path().to_string_lossy()
    ))
    .expect("секция разбирается");
    let recorder = FlightRecorder::start(&section.validate().expect("секция верна"), test_identity());
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let recording = link.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mov")) else {
        panic!("запись открылась");
    };

    let mut muxer = lpcm_muxer();
    let mut track = AudioTrackState::new(recording.packet_journal(MuxerBackend::RustMov));
    let bytes_per_frame = 4;
    // Так ведёт себя рабочий цикл: сброс накопленного звука при первом видеопакете, потом живой звук.
    track.begin_buffered_flush();
    for offset_ms in [0, 10] {
        assert!(
            write_aligned_lpcm(
                &mut muxer,
                &chunk(offset_ms),
                ORIGIN_US,
                SAMPLE_RATE_HZ,
                bytes_per_frame,
                &mut track,
                0,
            )
            .is_ok(),
            "чанк записан"
        );
    }
    track.end_buffered_flush();
    assert!(
        write_aligned_lpcm(
            &mut muxer,
            &chunk(20),
            ORIGIN_US,
            SAMPLE_RATE_HZ,
            bytes_per_frame,
            &mut track,
            0,
        )
        .is_ok(),
        "чанк записан"
    );
    recording.end().expect("закрыт");

    let lines = read_journal(&path);
    let writes: Vec<&Value> = lines.iter().filter(|line| line["k"] == "muxer_write").collect();
    let packets: Vec<&Value> = lines.iter().filter(|line| line["k"] == "muxer_packet").collect();
    assert_eq!(packets.len(), 3, "основа: пакет на чанк");
    assert_eq!(writes.len(), 3, "и по muxer_write на чанк");
    let flags: Vec<bool> = writes
        .iter()
        .map(|write| write["buffered_before_start"].as_bool().expect("флаг есть"))
        .collect();
    assert_eq!(flags, [true, true, false], "первые два записаны сбросом, третий живой");
    for (packet, write) in packets.iter().zip(&writes) {
        assert_eq!(packet["raw_pts_us"], write["raw_pts_us"], "ключ связи");
        assert_eq!(write["track"], "audio");
        assert_eq!(write["backend"], "rust_mov");
    }
}
