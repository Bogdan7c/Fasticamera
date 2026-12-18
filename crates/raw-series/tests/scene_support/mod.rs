//! Общие заготовки тестов сцены: старт, потоки камер, кадры, закрытие с журналом, снимок каталога, лента.
//!
//! Подключается из тестов как `mod scene_support;` вместе с `mod common;` (берёт из него паспорт и раскладку).

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

pub mod sensors;
pub mod sinks;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{
    CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, MissingCaptureMeta,
};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use raw_series::scene::{
    CameraLossBefore, GapKind, JournalAtClosing, SceneClosing, SceneEnding, SceneFrameHeader, SceneFrameOutcome,
    SceneGap, SceneId, SceneItem, SceneLimits, SceneReader, SceneStart, SceneStream, SceneSummary, SceneWriteError,
    SceneWriter, StreamSource, WarmUpPlan,
};
use raw_series::{
    DurableWrite, FrameHeader, FrameIndex, RecordingEnvironment, RegionRequest, SeriesOrigin, SeriesStamp,
};
use shell_contract::clock::BoottimeNanos;

use crate::common::{FIRST_TIMESTAMP_NANOS, FRAME_INTERVAL_NANOS, facts, layout, not_calibrated, stream_passport};

pub const MAIN: SceneStream = SceneStream::Main;
pub const SECONDARY: SceneStream = SceneStream::Secondary;

/// Имя файла журнала-заглушки в каталоге сцены.
pub const JOURNAL_NAME: &str = "scene.journal.jsonl";

/// Длина кадра в тестах: буфер 16×8 RAW10 со строкой 24 Б, одна область «весь буфер».
pub fn frame_len() -> u64 {
    layout().buffer_bytes
}

pub fn scene_id(text: &str) -> SceneId {
    SceneId::new(text).expect("номер сцены годится")
}

/// Начало сцены с заданными пределами.
pub fn start_with_limits(scene_bytes: u64, segment_bytes: u64) -> SceneStart {
    SceneStart {
        scene_id: scene_id("20261217-test"),
        origin: SeriesOrigin::Scenario {
            name: "test".to_owned(),
        },
        environment: RecordingEnvironment {
            app_build: "test-build 0.1.0".to_owned(),
            device: "test-device".to_owned(),
        },
        build_revision: Some("abc123".to_owned()),
        started: SeriesStamp {
            boottime: BoottimeNanos::from_nanos(FIRST_TIMESTAMP_NANOS - 1_000_000),
            wall_clock_millis: 1_800_000_000_000,
        },
        start_facts: facts(),
        limits: SceneLimits {
            scene_bytes,
            segment_bytes,
        },
        warm_up: WarmUpPlan {
            duration_nanos: 3_000_000_000,
        },
    }
}

/// Сцена без пределов.
pub fn unlimited_start() -> SceneStart {
    start_with_limits(u64::MAX, u64::MAX)
}

/// Поток камеры `camera`: общий паспорт тестов с другим именем камеры. Разные камеры — разные паспорта.
pub fn camera_source(camera: &str) -> StreamSource {
    let mut passport = (*stream_passport(not_calibrated())).clone();
    passport.camera = camera_id(camera);
    StreamSource {
        passport: std::sync::Arc::new(passport),
        buffer: layout(),
        regions: vec![RegionRequest::whole_buffer("full")],
    }
}

/// Метка сенсора кадра с номером `sequence` (общая шкала, 60 к/с).
pub fn time_of(sequence: u64) -> i64 {
    FIRST_TIMESTAMP_NANOS + FRAME_INTERVAL_NANOS * i64::try_from(sequence).expect("номер умещается")
}

/// Заголовок кадра с ответом камеры (`origin = Some`) или без него (`None`). Экспозиция зависит от номера:
/// подмена ответа другого кадра будет видна.
pub fn header_at(
    sequence: u64,
    time_nanos: i64,
    origin: Option<RequestOrigin>,
    camera_loss_before: CameraLossBefore,
) -> SceneFrameHeader {
    let timestamp = SensorTimestamp::from_nanos(time_nanos);
    let capture = match origin {
        Some(origin) => FrameCaptureMeta::Paired(FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(7_000 + i64::try_from(sequence).expect("номер умещается")),
                sensor_timestamp: Some(timestamp),
                exposure_time: Some(Duration::from_nanos(8_000_000 + sequence * 1_000)),
                sensitivity_iso: Some(400),
                reported_frame_duration: None,
                rolling_shutter_skew: Some(Duration::from_micros(13_660)),
                three_a: ThreeAResultState::unreported(origin),
            },
            color: CaptureColorHints::default(),
        }),
        None => FrameCaptureMeta::Missing {
            reason: MissingCaptureMeta::PairingTimedOut,
        },
    };
    SceneFrameHeader {
        frame: FrameHeader {
            sequence: FrameSequence(sequence),
            sensor_timestamp: timestamp,
            capture,
        },
        camera_loss_before,
    }
}

/// Обычный кадр потока: метка по номеру, камера в темпе.
pub fn plain_header(sequence: u64) -> SceneFrameHeader {
    header_at(
        sequence,
        time_of(sequence),
        Some(RequestOrigin::Repeating),
        CameraLossBefore::OnPace,
    )
}

/// Байты буфера кадра: зависят от потока, номера кадра и позиции (в том числе хвост строки).
pub fn pixels(stream: SceneStream, sequence: u64) -> Vec<u8> {
    let salt = match stream {
        SceneStream::Main => 0,
        SceneStream::Secondary => 101,
    };
    (0..frame_len())
        .map(|position| ((position * 31 + sequence * 17 + salt) % 251) as u8 + 1)
        .collect()
}

/// Записывает кадр и требует, чтобы он был записан; отдаёт его номер в потоке.
pub fn write_ok<Sink: DurableWrite>(
    writer: &mut SceneWriter<Sink>,
    stream: SceneStream,
    header: SceneFrameHeader,
) -> FrameIndex {
    let bytes = pixels(stream, header.frame.sequence.0);
    match writer.write_frame(stream, header, &bytes).expect("кадр принят") {
        SceneFrameOutcome::Written(index) => index,
        SceneFrameOutcome::SceneFull => panic!("кадр {} не записан: предел объёма", header.frame.sequence.0),
    }
}

/// Пишет обычные кадры потока с номерами `sequences` (метка по номеру).
pub fn write_plain<Sink: DurableWrite>(
    writer: &mut SceneWriter<Sink>,
    stream: SceneStream,
    sequences: std::ops::Range<u64>,
) {
    for sequence in sequences {
        write_ok(writer, stream, plain_header(sequence));
    }
}

/// Писатель без пределов с открытым основным потоком камеры «2».
pub fn open_main(directory: &Path) -> SceneWriter {
    let mut writer = SceneWriter::create(directory, unlimited_start()).expect("создать сцену");
    writer
        .open_stream(SceneStream::Main, camera_source("2"))
        .expect("открыть поток");
    writer
}

/// Закрывающие факты: журнал-заглушка кладётся в каталог сцены (без настоящего журнала сцена негодна).
pub fn closing_with_journal(directory: &Path, ending: SceneEnding) -> SceneClosing {
    std::fs::write(directory.join(JOURNAL_NAME), "{\"k\":\"header\"}\n{\"k\":\"footer\"}\n").expect("журнал");
    SceneClosing {
        ending,
        end_facts: facts(),
        journal: JournalAtClosing::InSceneDirectory {
            file_name: JOURNAL_NAME.to_owned(),
        },
        reader_pool_exhaustions: 0,
    }
}

/// Закрывает сцену остановкой с журналом; итог тест смотрит через читателя.
pub fn finish_stopped<Sink: DurableWrite>(writer: SceneWriter<Sink>, directory: &Path) {
    let _summary = finish_with(writer, directory, SceneEnding::Stopped);
}

pub fn finish_with<Sink: DurableWrite>(
    writer: SceneWriter<Sink>,
    directory: &Path,
    ending: SceneEnding,
) -> SceneSummary {
    writer
        .finish(closing_with_journal(directory, ending))
        .expect("закрыть сцену")
}

pub fn open_reader(directory: &Path) -> SceneReader {
    SceneReader::open(directory).expect("открыть сцену")
}

/// Байты кадра, прочитанные читателем.
pub fn read_frame_bytes(reader: &mut SceneReader, stream: SceneStream, index: u64) -> Vec<u8> {
    let frame = reader.frame(stream, FrameIndex(index)).expect("кадр есть");
    let mut bytes = vec![0u8; usize::try_from(frame.bytes.length()).expect("длина умещается")];
    frame.bytes.read_into(&mut bytes).expect("байты кадра целы");
    bytes
}

/// Все файлы каталога: имя → байты. Для «ничего не изменилось» и «байт в байт».
pub fn snapshot(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(directory)
        .expect("каталог")
        .map(|entry| {
            let entry = entry.expect("запись каталога");
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(entry.path()).expect("файл"))
        })
        .collect()
}

/// Событие ленты в сжатом виде для сравнения целиком.
#[derive(Debug, Clone, PartialEq)]
pub enum Brief {
    /// Поток начался (`changed = false`) или сменился (`true`).
    Began {
        stream: SceneStream,
        first_frame: u64,
        changed: bool,
    },
    Gap(SceneGap),
    Frame {
        stream: SceneStream,
        index: u64,
        sequence: u64,
    },
}

pub fn brief(item: &SceneItem) -> Brief {
    match item {
        SceneItem::StreamBegan(beginning) => Brief::Began {
            stream: beginning.stream,
            first_frame: beginning.first_frame.0,
            changed: beginning.change.is_some(),
        },
        SceneItem::Gap(gap) => Brief::Gap(gap.clone()),
        SceneItem::Frame(frame) => Brief::Frame {
            stream: frame.stream,
            index: frame.index.0,
            sequence: frame.passport.sequence.0,
        },
    }
}

/// Вся лента сцены; ошибка чтения — провал теста.
pub fn timeline_items(reader: &SceneReader) -> Vec<SceneItem> {
    reader.timeline().map(|item| item.expect("лента читается")).collect()
}

pub fn timeline_brief(reader: &SceneReader) -> Vec<Brief> {
    timeline_items(reader).iter().map(brief).collect()
}

/// Дыра ленты потеряна камерой.
pub fn camera_gap(stream: SceneStream, before: u64, frames: u64) -> Brief {
    Brief::Gap(SceneGap {
        stream,
        before: FrameIndex(before),
        kind: GapKind::CameraLost { frames },
    })
}

/// Дыра-пауза без времён: точные времена пауз тесты не сравнивают.
pub fn paused_gap(stream: SceneStream, before: u64) -> Brief {
    Brief::Gap(SceneGap {
        stream,
        before: FrameIndex(before),
        kind: GapKind::Paused {
            paused_at: BoottimeNanos::from_nanos(0),
            resumed_at: BoottimeNanos::from_nanos(0),
        },
    })
}

/// Обнуляет времена у дыр-пауз, чтобы список можно было сравнить с `paused_gap`.
pub fn without_pause_times(items: Vec<Brief>) -> Vec<Brief> {
    items
        .into_iter()
        .map(|item| match item {
            Brief::Gap(SceneGap {
                stream,
                before,
                kind: GapKind::Paused { .. },
            }) => paused_gap(stream, before.0),
            other => other,
        })
        .collect()
}

/// Короткое имя причины начала сегмента (времена паузы не нужны).
pub fn opening_name(opening: &raw_series::scene::SegmentOpening) -> &'static str {
    use raw_series::scene::SegmentOpening;
    match opening {
        SegmentOpening::StreamOpened => "opened",
        SegmentOpening::StreamChanged { .. } => "changed",
        SegmentOpening::Resumed { .. } => "resumed",
        SegmentOpening::FileSizeLimit => "size-limit",
    }
}

/// Сегменты потока: (причина, первый кадр, кадров).
pub fn segments_shape(reader: &SceneReader, stream: SceneStream) -> Vec<(&'static str, u64, u64)> {
    reader
        .segments(stream)
        .expect("сегменты")
        .iter()
        .map(|facts| (opening_name(&facts.opening), facts.first_frame.0, facts.frames))
        .collect()
}

pub fn began(stream: SceneStream, first_frame: u64, changed: bool) -> Brief {
    Brief::Began {
        stream,
        first_frame,
        changed,
    }
}

pub fn framed(stream: SceneStream, index: u64, sequence: u64) -> Brief {
    Brief::Frame {
        stream,
        index,
        sequence,
    }
}

/// Всё, кроме кадров: начала потоков, смены и дыры.
pub fn events_only(items: Vec<Brief>) -> Vec<Brief> {
    items
        .into_iter()
        .filter(|item| !matches!(item, Brief::Frame { .. }))
        .collect()
}

pub fn lost(frames: u64) -> CameraLossBefore {
    CameraLossBefore::Lost {
        frames: frames.try_into().expect("потеряно больше нуля"),
    }
}

/// Шесть кадров с разными ответами камеры и потерей, записанные выбранным способом.
pub fn write_six_frames(directory: &std::path::Path, staged: bool) {
    let mut writer = open_main(directory);
    let stager = writer.frame_stager(MAIN).unwrap();
    let mut cell = stager.new_cell();
    for sequence in 0..6u64 {
        let loss = if sequence == 3 {
            CameraLossBefore::Lost {
                frames: 2.try_into().unwrap(),
            }
        } else {
            CameraLossBefore::OnPace
        };
        let origin = (sequence != 4).then_some(RequestOrigin::Repeating);
        let header = header_at(sequence, time_of(sequence), origin, loss);
        let bytes = pixels(MAIN, sequence);
        if staged {
            stager.stage_frame(&bytes, &mut cell).unwrap();
            let outcome = writer.write_staged_frame(MAIN, header, &cell).unwrap();
            assert_eq!(outcome, SceneFrameOutcome::Written(FrameIndex(sequence)));
        } else {
            let outcome = writer.write_frame(MAIN, header, &bytes).unwrap();
            assert_eq!(outcome, SceneFrameOutcome::Written(FrameIndex(sequence)));
        }
    }
    finish_stopped(writer, directory);
}

/// Основная камера: кадры `sequences`, перед кадром с номером из `lost_before` камера потеряла `lost` кадров.
pub fn write_with_losses(directory: &std::path::Path, lost_before: &[(u64, u64)]) {
    let mut writer = open_main(directory);
    let mut skipped = 0;
    for sequence in 0..6u64 {
        let lost = lost_before
            .iter()
            .find(|(at, _)| *at == sequence)
            .map_or(0, |(_, lost)| *lost);
        skipped += lost;
        let loss = std::num::NonZeroU64::new(lost)
            .map_or(CameraLossBefore::OnPace, |frames| CameraLossBefore::Lost { frames });
        // В метках дыра настоящая: потерянные кадры не снимались.
        let header = header_at(
            sequence,
            time_of(sequence + skipped),
            Some(RequestOrigin::Repeating),
            loss,
        );
        write_ok(&mut writer, MAIN, header);
    }
    finish_stopped(writer, directory);
}

/// Основная камера, номера 10..15, по два кадра на файл: поиск идёт и через границы сегментов.
pub fn five_frame_scene(directory: &std::path::Path) -> SceneReader {
    let mut writer = SceneWriter::create(directory, start_with_limits(u64::MAX, frame_len() * 2)).unwrap();
    writer.open_stream(MAIN, camera_source("2")).unwrap();
    write_plain(&mut writer, MAIN, 10..15);
    finish_stopped(writer, directory);
    open_reader(directory)
}

/// Кадр в мс от условного нуля.
pub fn ms(milliseconds: i64) -> i64 {
    1_000_000_000 + milliseconds * 1_000_000
}

/// Кадр основной камеры с потерей камерой перед ним.
pub fn write_lossy<Sink: DurableWrite>(
    writer: &mut SceneWriter<Sink>,
    sequence: u64,
    time_nanos: i64,
    loss: CameraLossBefore,
) {
    write_ok(
        writer,
        MAIN,
        header_at(sequence, time_nanos, Some(RequestOrigin::Repeating), loss),
    );
}

/// Пауза и сразу продолжение в заданные моменты.
pub fn pause_resume<Sink: DurableWrite>(writer: &mut SceneWriter<Sink>, paused_at: i64, resumed_at: i64) {
    writer.pause(BoottimeNanos::from_nanos(paused_at)).expect("пауза");
    writer
        .resume(BoottimeNanos::from_nanos(resumed_at))
        .expect("продолжение");
}

/// Лента одного потока в сжатом виде.
pub fn stream_brief(reader: &SceneReader, stream: SceneStream) -> Vec<Brief> {
    reader
        .stream_timeline(stream)
        .expect("лента потока")
        .map(|item| brief(&item.expect("лента читается")))
        .collect()
}

pub fn gravity_sample(time_nanos: i64) -> shell_contract::gravity::GravitySample {
    shell_contract::gravity::GravitySample {
        time: BoottimeNanos::from_nanos(time_nanos),
        vector: shell_contract::gravity::GravityVector {
            x: 0.1,
            y: 9.8,
            z: -0.2,
        },
    }
}

/// Формат звука тестов: 16 бит, два канала, 48 кГц.
pub fn audio_format() -> raw_series::scene::AudioFormat {
    use shell_contract::audio_capture::{AudioActualBackend, AudioInputSource, AudioSampleEncoding};
    raw_series::scene::AudioFormat {
        encoding: AudioSampleEncoding::Pcm16Le,
        sample_rate_hz: 48_000,
        channel_count: 2,
        backend: AudioActualBackend::AAudioUnprocessed,
        source: AudioInputSource::BuiltIn,
    }
}

/// Писатель на подставном приёмнике; `plan_for` решает по имени файла кадров, как приёмник себя ведёт.
pub fn sink_writer(
    scene: &Path,
    limits: (u64, u64),
    plan_for: impl Fn(&str) -> sinks::SinkPlan + Send + 'static,
) -> SceneWriter<sinks::TestSink> {
    let open_sink = move |path: &Path| {
        let name = path.file_name().expect("имя файла").to_string_lossy().into_owned();
        sinks::TestSink::open(path, plan_for(&name))
    };
    let mut writer =
        SceneWriter::create_with_frames_sink(scene, start_with_limits(limits.0, limits.1), open_sink).unwrap();
    writer.open_stream(MAIN, camera_source("2")).unwrap();
    writer
}

/// Манифест сцены как JSON: печать — обычное поле, разбираться можно любым разборщиком.
pub fn manifest_json(scene: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(scene.join("series.json")).unwrap()).expect("манифест — JSON")
}

/// Отказ принять вызов: ошибка нужного вида, файлы не изменились ни на байт.
pub fn assert_refused<T: std::fmt::Debug>(
    scene: &Path,
    expected_error: &str,
    call: impl FnOnce() -> Result<T, SceneWriteError>,
) {
    let before = snapshot(scene);
    let error = call().expect_err("вызов должен быть отвергнут");
    assert!(
        format!("{error:?}").starts_with(expected_error),
        "ждали отказ «{expected_error}», получено {error:?}"
    );
    assert_eq!(snapshot(scene), before, "отказ оставил след: {error:?}");
}

/// Обычный кадр с меткой в миллисекундах от условного нуля.
pub fn header_ms(sequence: u64, milliseconds: i64) -> SceneFrameHeader {
    header_at(
        sequence,
        ms(milliseconds),
        Some(RequestOrigin::Repeating),
        CameraLossBefore::OnPace,
    )
}

pub fn ended(ending: SceneEnding) -> raw_series::scene::SceneCompletion {
    raw_series::scene::SceneCompletion::Ended { ending }
}

pub fn written(index: u64) -> SceneFrameOutcome {
    SceneFrameOutcome::Written(FrameIndex(index))
}

/// Закрытие серии версии 1 (нужно, чтобы занять каталог «старой» записью).
pub fn series_closing() -> raw_series::ClosingFacts {
    raw_series::ClosingFacts {
        termination: raw_series::SeriesTermination::ReachedRequestedLength,
        end_facts: facts(),
        reader_pool_exhaustions: 0,
        camera_lost_frames: raw_series::CameraLostFrames::Counted(0),
    }
}
