//! Сырой звук сцены на настоящем рекордере (sim-04, P7b): блоки микрофона попадают в сцену байт в байт, формат
//! объявлен по тому, что открылось на деле, сбой чтения назван пробелом, а закрытие сцены отпускает микрофон.
//! Подставлен только платформенный сервис захвата.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]
#![allow(
    dead_code,
    unused_imports,
    reason = "стенд рекордера общий: каждый файл берёт свою часть"
)]

#[path = "../../raw-series-recorder/tests/common/mod.rs"]
mod common;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{SceneRig, wait_for};
use fasticamera::scene_platform::{SceneAudio, SceneAudioSettings};
use fasticamera::scene_recording::{AudioStartOutcome, SceneAudioSource};
use raw_series::scene::{AudioGap, AudioGapCause, AudioLine, AudioTimeSource};
use raw_series_recorder::StopReason;
use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureBackendKind, AudioCaptureError, AudioCaptureService, AudioCaptureSpec,
    AudioCaptureStream, AudioInputSource, AudioPlaybackCoexistenceState, AudioReadStatus, AudioRouteInfo,
    AudioSampleEncoding,
};

const FRAMES_PER_CHUNK: u32 = 100;
const CHANNELS: u8 = 2;
const BYTES_PER_FRAME: usize = 4;

/// Что делает подставной микрофон после выданных блоков.
#[derive(Clone, Copy)]
enum AfterChunks {
    /// Тишина: платформа ждёт данные и отдаёт «ноль кадров» (так читает блокирующий `read` по таймауту).
    Idle,
    /// Чтение ломается.
    Fail,
}

/// Что видно снаружи потока чтения.
#[derive(Default)]
struct Observed {
    /// Сколько блоков отдано рекордеру-читателю.
    chunks_served: AtomicU64,
    /// Чтение вернуло ошибку.
    failed: AtomicBool,
    /// Поток микрофона уничтожен (микрофон отпущен).
    released: AtomicBool,
}

struct ScriptedStream {
    route: AudioRouteInfo,
    chunks_left: u32,
    next_index: u8,
    after: AfterChunks,
    observed: Arc<Observed>,
}

impl Drop for ScriptedStream {
    fn drop(&mut self) {
        self.observed.released.store(true, Ordering::SeqCst);
    }
}

impl AudioCaptureStream for ScriptedStream {
    fn route_info(&self) -> &AudioRouteInfo {
        &self.route
    }

    fn encoding(&self) -> AudioSampleEncoding {
        AudioSampleEncoding::Pcm16Le
    }

    fn sample_rate_hz(&self) -> u32 {
        // Платформа открыла не то, что просили (48 кГц): сцена обязана записать ФАКТ.
        44_100
    }

    fn channel_count(&self) -> u8 {
        CHANNELS
    }

    fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError> {
        if self.chunks_left == 0 {
            return match self.after {
                AfterChunks::Idle => {
                    std::thread::sleep(Duration::from_millis(2));
                    Ok(AudioReadStatus {
                        frames_read: 0,
                        bytes_read: 0,
                        timestamp_boottime_ns: 0,
                        timestamp_available: false,
                    })
                }
                AfterChunks::Fail => {
                    self.observed.failed.store(true, Ordering::SeqCst);
                    Err(AudioCaptureError::ReadFailed {
                        reason: "AudioRecord.read вернул -3".to_owned(),
                    })
                }
            };
        }
        let index = self.next_index;
        self.next_index += 1;
        self.chunks_left -= 1;
        let bytes = FRAMES_PER_CHUNK as usize * BYTES_PER_FRAME;
        // Буфер платформы больше блока: в сцену идёт только прочитанная часть.
        out_bytes.clear();
        out_bytes.resize(bytes + 64, 0xEE);
        out_bytes[..bytes].fill(index + 1);
        self.observed.chunks_served.fetch_add(1, Ordering::SeqCst);
        Ok(AudioReadStatus {
            frames_read: FRAMES_PER_CHUNK,
            bytes_read: bytes,
            timestamp_boottime_ns: 5_000_000_000 + i64::from(index) * 2_000_000,
            // Отметка платформы есть только у чётных блоков: у нечётных время продолжается по частоте.
            timestamp_available: index.is_multiple_of(2),
        })
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

struct ScriptedService {
    chunks: u32,
    after: AfterChunks,
    open_error: Option<AudioCaptureError>,
    observed: Arc<Observed>,
    opened_specs: Mutex<Vec<AudioCaptureSpec>>,
}

impl ScriptedService {
    fn new(chunks: u32, after: AfterChunks) -> Arc<Self> {
        Arc::new(Self {
            chunks,
            after,
            open_error: None,
            observed: Arc::new(Observed::default()),
            opened_specs: Mutex::new(Vec::new()),
        })
    }

    fn failing_to_open(error: AudioCaptureError) -> Arc<Self> {
        Arc::new(Self {
            chunks: 0,
            after: AfterChunks::Idle,
            open_error: Some(error),
            observed: Arc::new(Observed::default()),
            opened_specs: Mutex::new(Vec::new()),
        })
    }
}

impl AudioCaptureService for ScriptedService {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        self.opened_specs.lock().unwrap().push(*spec);
        if let Some(error) = &self.open_error {
            return Err(error.clone());
        }
        Ok(Box::new(ScriptedStream {
            route: AudioRouteInfo {
                actual_source: AudioInputSource::BuiltIn,
                actual_backend: AudioActualBackend::AudioRecordUnprocessed,
                ..AudioRouteInfo::default()
            },
            chunks_left: self.chunks,
            next_index: 0,
            after: self.after,
            observed: Arc::clone(&self.observed),
        }))
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        AudioPlaybackCoexistenceState::default()
    }
}

fn settings() -> SceneAudioSettings {
    SceneAudioSettings {
        sample_rate_hz: 48_000,
        channel_count: 2,
        prefer_24bit: true,
    }
}

fn audio_lines(finished: &common::FinishedScene) -> Vec<AudioLine> {
    let reader = finished.reader();
    reader
        .audio()
        .expect("дорожка звука есть")
        .lines()
        .map(|line| line.unwrap())
        .collect()
}

#[test]
fn raw_blocks_reach_the_scene_byte_for_byte_with_the_format_that_actually_opened() {
    let rig = SceneRig::new("scene-audio-capture");
    let mut run = rig.prepare_ok("scene-audio-blocks");
    let sender = run.scene.take_audio_sender().expect("вход звука");
    rig.start_recording(&run, 1);
    let service = ScriptedService::new(4, AfterChunks::Idle);
    let source = SceneAudio::new(Some(service.clone()), settings());

    let AudioStartOutcome::Started(capture) = source.start_capture(sender) else {
        panic!("микрофон должен открыться");
    };
    let spec = service.opened_specs.lock().unwrap()[0];
    assert_eq!(
        spec.backend,
        AudioCaptureBackendKind::OwnUnprocessed,
        "сырой звук без вендорской обработки"
    );
    assert_eq!(
        (spec.sample_rate_hz, spec.channel_count, spec.prefer_24bit),
        (48_000, 2, true)
    );
    wait_for("микрофон отдал все блоки", || {
        service.observed.chunks_served.load(Ordering::SeqCst) >= 4
    });
    rig.main.offer_settled(2);
    drop(capture);
    assert!(
        service.observed.released.load(Ordering::SeqCst),
        "страж остановил и дождался чтения: микрофон отпущен"
    );
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    finished.assert_verifies();
    let lines = audio_lines(&finished);
    let AudioLine::Opened { format } = &lines[0] else {
        panic!("первой стоит запись об открытии: {lines:?}");
    };
    assert_eq!(
        format.sample_rate_hz, 44_100,
        "записано то, что открылось, а не то, что просили"
    );
    assert_eq!(format.channel_count, CHANNELS);
    assert_eq!(format.encoding, AudioSampleEncoding::Pcm16Le);
    assert_eq!(format.backend, AudioActualBackend::AudioRecordUnprocessed);
    let reader = finished.reader();
    let audio = reader.audio().expect("дорожка звука");
    let blocks: Vec<_> = lines
        .iter()
        .filter_map(|line| match line {
            AudioLine::Block(block) => Some(*block),
            _ => None,
        })
        .collect();
    assert_eq!(blocks.len(), 4);
    for (index, block) in blocks.iter().enumerate() {
        assert_eq!(
            audio.read_block(block).unwrap(),
            vec![index as u8 + 1; FRAMES_PER_CHUNK as usize * BYTES_PER_FRAME],
            "байты блока — только прочитанная часть буфера платформы"
        );
        assert_eq!(block.frames, FRAMES_PER_CHUNK);
        let expected_source = if index % 2 == 0 {
            AudioTimeSource::Platform
        } else {
            AudioTimeSource::Extrapolated
        };
        assert_eq!(
            block.time_source, expected_source,
            "блок {index}: источник времени назван честно"
        );
        assert_eq!(block.time.as_nanos(), 5_000_000_000 + index as i64 * 2_000_000);
    }
}

#[test]
fn a_read_failure_becomes_a_named_gap_and_the_microphone_is_released() {
    let rig = SceneRig::new("scene-audio-failure");
    let mut run = rig.prepare_ok("scene-audio-fail");
    let sender = run.scene.take_audio_sender().expect("вход звука");
    rig.start_recording(&run, 1);
    let service = ScriptedService::new(2, AfterChunks::Fail);
    let source = SceneAudio::new(Some(service.clone()), settings());

    let AudioStartOutcome::Started(capture) = source.start_capture(sender) else {
        panic!("микрофон должен открыться");
    };
    wait_for("чтение сломалось", || {
        service.observed.failed.load(Ordering::SeqCst)
    });
    drop(capture);
    rig.main.offer_settled(1);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);

    let lines = audio_lines(&finished);
    let last = lines.last().expect("строки звука");
    assert!(
        matches!(last, AudioLine::Gap(AudioGap { cause: AudioGapCause::CaptureFailed { message }, .. }) if message.contains("-3")),
        "{lines:?}"
    );
    assert!(
        service.observed.released.load(Ordering::SeqCst),
        "после сбоя микрофон отпущен"
    );
}

#[test]
fn no_permission_or_no_service_means_a_scene_without_sound_and_the_reason_comes_back_with_the_sender() {
    let denied = ScriptedService::failing_to_open(AudioCaptureError::PermissionDenied);
    let busy = ScriptedService::failing_to_open(AudioCaptureError::OpenFailed {
        reason: "микрофон занят".to_owned(),
    });
    let cases: [(Option<Arc<dyn AudioCaptureService>>, &str); 3] = [
        (Some(denied), "RECORD_AUDIO"),
        (Some(busy), "микрофон занят"),
        (None, "не подключён"),
    ];
    for (service, expected_reason) in cases {
        let rig = SceneRig::new("scene-audio-unavailable");
        let mut run = rig.prepare_ok("scene-audio-none");
        let sender = run.scene.take_audio_sender().expect("вход звука");
        rig.start_recording(&run, 1);

        match SceneAudio::new(service, settings()).start_capture(sender) {
            AudioStartOutcome::Unavailable {
                message,
                sender: returned,
            } => {
                assert!(message.contains(expected_reason), "{message}");
                drop(returned);
            }
            AudioStartOutcome::Started(_) => panic!("звука быть не должно"),
        }
        rig.main.offer_settled(2);
        let finished = rig.stop_and_finish(run, StopReason::ByUser);
        finished.assert_verifies();
        let lines = finished
            .reader()
            .audio()
            .map(|audio| audio.lines().map(|line| line.unwrap()).collect::<Vec<_>>())
            .unwrap_or_default();
        assert!(
            !lines
                .iter()
                .any(|line| matches!(line, AudioLine::Opened { .. } | AudioLine::Block(_))),
            "микрофон не открывали, блоков нет: {lines:?}"
        );
    }
}

#[test]
fn a_scene_closed_before_the_microphone_opens_leaves_the_microphone_free() {
    let rig = SceneRig::new("scene-audio-closed-early");
    let mut run = rig.prepare_ok("scene-audio-early");
    let sender = run.scene.take_audio_sender().expect("вход звука");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1);
    let _finished = rig.stop_and_finish(run, StopReason::ByUser);

    let service = ScriptedService::new(3, AfterChunks::Idle);
    let outcome = SceneAudio::new(Some(service.clone()), settings()).start_capture(sender);

    assert!(
        matches!(outcome, AudioStartOutcome::Started(_)),
        "захват не отказ: звука просто некуда писать"
    );
    assert!(
        service.observed.released.load(Ordering::SeqCst),
        "микрофон отпущен сразу, поток чтения не запущен"
    );
}
