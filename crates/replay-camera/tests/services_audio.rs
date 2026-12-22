//! Звук сцены вместо микрофона: настоящий темп, байты на своих местах, тишина там, где звука нет.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(clippy::expect_used, clippy::panic, reason = "тесты: отказ роняет тест с причиной")]

mod services_support;

use std::sync::Arc;

use camera_source::NoticeKind;
use raw_series::scene::{AudioLine, SceneReader};
use services_support::{sleep_until, stand};
use shell_contract::audio_capture::{AudioCaptureError, AudioCaptureSpec, AudioSampleEncoding};

const MS: i64 = 1_000_000;
const RATE: u32 = 8_000;
const LAP_NS: i64 = 400 * MS;

fn spec() -> AudioCaptureSpec {
    AudioCaptureSpec {
        sample_rate_hz: RATE,
        ..AudioCaptureSpec::default()
    }
}

struct Chunk {
    pc_ns: i64,
    frames: u32,
    bytes: Vec<u8>,
    returned_pc_ns: i64,
}

#[test]
fn sound_keeps_real_time_with_recorded_blocks_in_place_and_silence_between_laps() {
    let stand = stand("audio_laps", |_| {});
    let reader = SceneReader::open(&stand.scene.0).expect("сцена");
    let audio = reader.audio().expect("звук");
    let recorded: Vec<(i64, Vec<u8>)> = audio
        .lines()
        .filter_map(|line| match line.expect("индекс") {
            AudioLine::Block(block) => Some((block.time.as_nanos(), audio.read_block(&block).expect("байты"))),
            _ => None,
        })
        .collect();

    let service = stand.services().audio.expect("звук сцены");
    let mut stream = service.open_stream(&spec()).expect("поток");
    assert_eq!(stream.encoding(), AudioSampleEncoding::Pcm16Le);
    assert_eq!((stream.sample_rate_hz(), stream.channel_count()), (RATE, 2));

    let opened = stand.time.boottime_ns();
    let timeline = stand.timeline.clone();
    let name = stand.name.clone();
    let first_frame_ns = stand.first_frame_ns;
    let time = Arc::clone(&stand.time);
    let playback = std::thread::spawn(move || {
        let mut legs = Vec::new();
        for _ in 0..3 {
            let leg = timeline.begin_leg(name.clone(), first_frame_ns, time.boottime_ns());
            sleep_until(&time, leg.pc_start_ns + LAP_NS);
            timeline.end_leg(leg.id, leg.pc_start_ns + LAP_NS);
            legs.push(leg);
            // Замерли на последнем кадре перед следующим витком.
            sleep_until(&time, leg_end(&legs) + 150 * MS);
        }
        legs
    });
    let mut chunks = Vec::new();
    let mut buffer = Vec::new();
    while stand.time.boottime_ns() < opened + 3 * (LAP_NS + 150 * MS) {
        let status = stream.read_chunk(&mut buffer).expect("чтение");
        assert_eq!(status.bytes_read, buffer.len());
        assert_eq!(buffer.len(), status.frames_read as usize * 4);
        chunks.push(Chunk {
            pc_ns: status.timestamp_boottime_ns,
            frames: status.frames_read,
            bytes: buffer.clone(),
            returned_pc_ns: stand.time.boottime_ns(),
        });
    }
    let legs = playback.join().expect("поток показа");

    for (number, leg) in legs.iter().enumerate() {
        let in_leg: Vec<_> = recorded
            .iter()
            .filter(|(time, _)| *time >= leg.scene_start_ns && leg.to_pc(*time) < leg.pc_start_ns + LAP_NS)
            .collect();
        assert!(in_leg.len() >= 15, "виток {number}: блоков {}", in_leg.len());
        for (time, bytes) in in_leg {
            let chunk = chunks
                .iter()
                .find(|chunk| chunk.pc_ns == leg.to_pc(*time))
                .unwrap_or_else(|| panic!("виток {number}: нет блока {time}"));
            assert_eq!(&chunk.bytes, bytes, "виток {number}: байты побитово те же");
        }
    }
    for chunk in &chunks {
        let end = chunk.pc_ns + i64::from(chunk.frames) * 1_000_000_000 / i64::from(RATE);
        assert!(chunk.returned_pc_ns >= end, "звук не отдаётся раньше, чем записался бы");
    }
    // Темп настоящий: кадров ровно столько, сколько прошло времени.
    let frames: u64 = chunks.iter().map(|chunk| u64::from(chunk.frames)).sum();
    let covered = chunks.last().expect("есть").returned_pc_ns - opened;
    let expected = covered as u64 * u64::from(RATE) / 1_000_000_000;
    let tolerance = u64::from(RATE) / 20;
    assert!(
        frames.abs_diff(expected) <= tolerance,
        "кадров {frames}, по часам {expected}"
    );
    // Стык: между концом первого витка и началом второго только тишина.
    let seam: Vec<_> = chunks
        .iter()
        .filter(|chunk| chunk.pc_ns > legs[0].pc_start_ns + LAP_NS && chunk.pc_ns + 40 * MS < legs[1].pc_start_ns)
        .collect();
    assert!(!seam.is_empty());
    assert!(seam.iter().all(|chunk| chunk.bytes.iter().all(|byte| *byte == 0)));
    let silence: Vec<_> = stand
        .notices
        .snapshot()
        .into_iter()
        .filter(|notice| notice.key.as_str() == "audio.silence")
        .collect();
    assert_eq!(silence.len(), 1);
    assert_eq!(silence[0].kind, NoticeKind::Unavailable);
}

fn leg_end(legs: &[replay_camera::timeline::Leg]) -> i64 {
    legs.last().map_or(0, |leg| leg.pc_start_ns + LAP_NS)
}

#[test]
fn another_sample_rate_is_an_honest_refusal_and_other_channels_are_marked() {
    let stand = stand("audio_spec", |_| {});
    let service = stand.services().audio.expect("звук сцены");
    let refused = service.open_stream(&AudioCaptureSpec::default());
    assert!(
        matches!(refused, Err(AudioCaptureError::OpenFailed { .. })),
        "48 кГц у сцены нет"
    );
    let mono = AudioCaptureSpec {
        channel_count: 1,
        ..spec()
    };
    let stream = service.open_stream(&mono).expect("поток");
    assert_eq!(stream.channel_count(), 2, "объявлен записанный формат");
    assert!(
        stand
            .notices
            .snapshot()
            .iter()
            .any(|notice| notice.key.as_str() == "audio.channels")
    );
}

#[test]
fn a_scene_without_sound_gives_no_microphone() {
    let stand = stand("audio_none", |plan| plan.with_audio = false);
    let services = stand.services();
    assert!(services.audio.is_none());
    assert!(services.motion.is_some());
}
