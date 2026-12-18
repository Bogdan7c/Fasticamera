//! Общие помощники тестов порчи, оборванной записи, версий и памяти сцены.
//!
//! Здесь только то, что нужно нескольким файлам: запись сцены «вручную» (с дырами, которых не делает
//! синтетический генератор), порча байтов файла и сверка прочитанных кадров с тем, что записано.
//! Ожидания в сверках строятся из `tests/common` (независимо от кода формата), а не из самого читателя.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::Write;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::FrameSequence;
use raw_series::scene::synthetic::{SyntheticScenePlan, SyntheticTruth, write_synthetic_scene};
use raw_series::scene::{
    CameraLossBefore, FramesNotRecorded, JournalAtClosing, SceneClosing, SceneEnding, SceneFrameHeader,
    SceneFrameOutcome, SceneItem, SceneLimits, SceneProblem, SceneReader, SceneStart, SceneStream, SceneSummary,
    SceneVerifyReport, SceneWriter, SensorKind, StreamReport, verify_scene,
};
use raw_series::{FrameHeader, FrameIndex, InterruptionCause};
use shell_contract::motion::GyroSample;

pub use crate::scene_support::{camera_source, scene_id};

use crate::common::{
    FIRST_TIMESTAMP_NANOS, FRAME_INTERVAL_NANOS, TestDir, buffer_for, facts, gyro_sample, header_for, layout,
    timestamp_of,
};
use crate::scene_support::sensors::{TestSensor, gravity_as_sample, gyro_as_samples};
use crate::scene_support::start_with_limits;

/// Длина кадра тестового буфера в файле (16×8 RAW10 с хвостом строки), без выравнивания записи.
pub fn frame_record_bytes() -> u64 {
    layout().buffer_bytes
}

// --- Файлы и порча ---------------------------------------------------------------------------------

pub fn read_bytes(path: &Path) -> Vec<u8> {
    fs::read(path).expect("прочитать файл")
}

/// Меняет один байт: `XOR` с маской. Повторный вызов с той же маской возвращает файл как был.
pub fn flip_byte(path: &Path, position: u64, mask: u8) {
    let mut bytes = read_bytes(path);
    let position = usize::try_from(position).expect("позиция");
    assert!(
        position < bytes.len(),
        "{}: позиция {position} за концом файла",
        path.display()
    );
    bytes[position] ^= mask;
    fs::write(path, bytes).expect("записать файл");
}

pub fn truncate_to(path: &Path, length: u64) {
    let file = fs::OpenOptions::new().write(true).open(path).expect("открыть файл");
    file.set_len(length).expect("укоротить файл");
}

/// Отрезает последние `bytes` байт файла.
pub fn cut_tail(path: &Path, bytes: u64) {
    let length = fs::metadata(path).expect("метаданные").len();
    truncate_to(path, length - bytes);
}

pub fn file_len(path: &Path) -> u64 {
    fs::metadata(path).expect("метаданные").len()
}

/// Смещение первого вхождения текста в файле.
pub fn position_of(path: &Path, needle: &str) -> u64 {
    let bytes = read_bytes(path);
    let needle = needle.as_bytes();
    let position = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .unwrap_or_else(|| panic!("в {} нет «{}»", path.display(), String::from_utf8_lossy(needle)));
    position as u64
}

/// Номер строки (с 1), в которой лежит байт.
pub fn line_number_at(path: &Path, position: u64) -> u64 {
    let bytes = read_bytes(path);
    let end = usize::try_from(position).expect("позиция");
    bytes[..end].iter().filter(|byte| **byte == b'\n').count() as u64 + 1
}

/// Начало и конец (без `\n`) строки с данным номером (с 1).
pub fn line_span(path: &Path, line_number: u64) -> (u64, u64) {
    let bytes = read_bytes(path);
    let mut start = 0usize;
    for _ in 1..line_number {
        start += bytes[start..].iter().position(|byte| *byte == b'\n').expect("строка") + 1;
    }
    let end = start
        + bytes[start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap_or(bytes.len() - start);
    (start as u64, end as u64)
}

pub fn file_names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .expect("каталог")
        .map(|entry| entry.expect("запись каталога").file_name().into_string().expect("имя"))
        .collect();
    names.sort();
    names
}

pub fn copy_directory(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("создать каталог");
    for name in file_names(from) {
        fs::copy(from.join(&name), to.join(&name)).expect("скопировать файл");
    }
}

// --- Синтетическая сцена «всё сразу» -----------------------------------------------------------------

/// Синтетическая сцена со всеми возможностями формата и то, что в неё записано.
pub struct EverythingScene {
    pub dir: TestDir,
    pub path: PathBuf,
    pub truth: SyntheticTruth,
}

pub fn everything_scene(label: &str) -> EverythingScene {
    scene_from_plan(label, &SyntheticScenePlan::everything(scene_id(label)))
}

pub fn scene_from_plan(label: &str, plan: &SyntheticScenePlan) -> EverythingScene {
    let dir = TestDir::new(label);
    let path = dir.path().join("scene");
    let truth = write_synthetic_scene(&path, plan).expect("записать синтетическую сцену");
    EverythingScene { dir, path, truth }
}

// --- Сцена, собранная вручную ---------------------------------------------------------------------

pub fn scene_start(id: &str, limits: SceneLimits) -> SceneStart {
    SceneStart {
        scene_id: scene_id(id),
        ..start_with_limits(limits.scene_bytes, limits.segment_bytes)
    }
}

pub fn unlimited() -> SceneLimits {
    SceneLimits {
        scene_bytes: u64::MAX,
        segment_bytes: u64::MAX,
    }
}

/// Файл журнала-заглушки в каталоге сцены; закрытие сцены привязывает его по имени и сумме.
pub fn write_journal_stub(directory: &Path, name: &str) {
    let mut file = fs::File::create(directory.join(name)).expect("создать журнал");
    file.write_all(b"{\"k\":\"header\"}\n{\"k\":\"footer\"}\n")
        .expect("записать журнал");
}

pub fn closing_with_stub_journal(ending: SceneEnding, journal_name: &str) -> SceneClosing {
    SceneClosing {
        ending,
        end_facts: facts(),
        journal: JournalAtClosing::InSceneDirectory {
            file_name: journal_name.to_owned(),
        },
        reader_pool_exhaustions: 0,
    }
}

/// Кадр основной камеры с заданными номером и меткой времени; ответ камеры — из общих заготовок.
pub fn scene_frame_header(sequence: u64, timestamp_nanos: i64, loss: CameraLossBefore) -> SceneFrameHeader {
    SceneFrameHeader {
        frame: FrameHeader {
            sequence: FrameSequence(sequence),
            sensor_timestamp: SensorTimestamp::from_nanos(timestamp_nanos),
            capture: header_for(sequence).capture,
        },
        camera_loss_before: loss,
    }
}

/// Кадр сценария: что записать и что обязан вернуть читатель.
#[derive(Debug, Clone, Copy)]
pub struct ScriptedFrame {
    pub sequence: u64,
    pub timestamp_nanos: i64,
    pub loss: CameraLossBefore,
}

impl ScriptedFrame {
    /// Кадр на `slot`-м шаге обычной частоты; номер кадра камеры задан отдельно.
    pub fn at_slot(sequence: u64, slot: i64, loss: CameraLossBefore) -> Self {
        Self {
            sequence,
            timestamp_nanos: FIRST_TIMESTAMP_NANOS + FRAME_INTERVAL_NANOS * slot,
            loss,
        }
    }
}

/// Закрытая сцена из одной камеры: кадры в заданном порядке, байты кадра — `buffer_for(sequence)`.
pub fn write_scripted_main_scene(directory: &Path, id: &str, frames: &[ScriptedFrame]) -> SceneSummary {
    let mut writer = SceneWriter::create(directory, scene_start(id, unlimited())).expect("создать сцену");
    writer
        .open_stream(SceneStream::Main, camera_source("2"))
        .expect("открыть поток");
    for frame in frames {
        let header = scene_frame_header(frame.sequence, frame.timestamp_nanos, frame.loss);
        let outcome = writer
            .write_frame(SceneStream::Main, header, &buffer_for(frame.sequence))
            .expect("кадр");
        assert!(matches!(outcome, SceneFrameOutcome::Written(_)));
    }
    let journal_name = format!("{id}.journal.jsonl");
    write_journal_stub(directory, &journal_name);
    writer
        .finish(closing_with_stub_journal(SceneEnding::Stopped, &journal_name))
        .expect("закрыть сцену")
}

// --- Оборванная сцена ------------------------------------------------------------------------------

/// Кадр оборванной сцены, как он записан.
#[derive(Debug, Clone, Copy)]
pub struct ExpectedFrame {
    pub stream: SceneStream,
    /// Номер кадра в потоке сцены.
    pub index: u64,
    pub sequence: u64,
    pub timestamp_nanos: i64,
    pub camera: &'static str,
    pub loss: CameraLossBefore,
    /// Из чего сделан буфер кадра (`buffer_for`).
    pub buffer_seed: u64,
}

/// Чем кончается брошенная запись.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbandonedTail {
    /// Писатель брошен сразу после последнего кадра.
    AfterLastFrame,
    /// Последним делом перед броском сменили поток основной камеры: новый сегмент создан и пуст.
    EmptyLastSegment,
}

pub struct AbandonedScene {
    pub dir: TestDir,
    pub path: PathBuf,
    pub frames: Vec<ExpectedFrame>,
    pub gyro: Vec<GyroSample>,
    /// Гравитация: один отсчёт на шаг, чтобы файл гравитации существовал в брошенной сцене.
    pub gravity: Vec<shell_contract::gravity::GravitySample>,
}

impl AbandonedScene {
    pub fn frames_of(&self, stream: SceneStream) -> Vec<ExpectedFrame> {
        self.frames
            .iter()
            .copied()
            .filter(|frame| frame.stream == stream)
            .collect()
    }
}

/// Кадров в сегменте брошенной сцены: файл кадров режется на каждом четвёртом.
pub const ABANDONED_FRAMES_PER_SEGMENT: u64 = 4;
/// Кадров основной камеры до смены объектива и после.
pub const ABANDONED_MAIN_BEFORE_SWITCH: u64 = 10;
pub const ABANDONED_MAIN_AFTER_SWITCH: u64 = 6;
/// Показаний гироскопа на шаг.
const GYRO_PER_STEP: i64 = 4;

/// Записывает сцену и бросает писатель без `finish`: две камеры, разрез по размеру (по четыре кадра на
/// файл), потеря камеры на 6-м кадре основной (кадр 5), смена объектива основной после 10 кадров.
///
/// Основная: кадры 0..10 камеры «2» (сегменты по 4, 4, 2), затем 6 кадров камеры «3» (сегменты 4, 2).
/// Вторая: открыта на 6-м шаге, 7 кадров камеры «2» (сегменты 4, 3). Сегмент `main-0004` — последний у основной.
pub fn write_abandoned_scene(label: &str, tail: AbandonedTail) -> AbandonedScene {
    let dir = TestDir::new(label);
    let path = dir.path().join("scene");
    let limits = SceneLimits {
        scene_bytes: u64::MAX,
        segment_bytes: frame_record_bytes() * ABANDONED_FRAMES_PER_SEGMENT,
    };
    let mut writer = SceneWriter::create(&path, scene_start(label, limits)).expect("создать сцену");
    writer
        .open_stream(SceneStream::Main, camera_source("2"))
        .expect("основной поток");
    let mut frames = Vec::new();
    let mut gyro = Vec::new();
    let mut gravity = Vec::new();
    let mut gyro_sensor = TestSensor::open(&mut writer, SensorKind::Gyroscope);
    let mut gravity_sensor = TestSensor::open(&mut writer, SensorKind::Gravity);
    let total_steps = ABANDONED_MAIN_BEFORE_SWITCH + ABANDONED_MAIN_AFTER_SWITCH;
    let mut gyro_time = FIRST_TIMESTAMP_NANOS - 100_000_000;
    for step in 0..total_steps {
        if step == ABANDONED_MAIN_BEFORE_SWITCH {
            // Два кадра старой камеры лежали в очереди рекордера и выброшены: они названы в заголовке сегмента.
            let first_unrecorded = FrameSequence(step);
            let unrecorded = FramesNotRecorded::new(
                NonZeroU64::new(2).expect("два кадра"),
                first_unrecorded,
                FrameSequence(step + 1),
            )
            .expect("пропуск при смене");
            writer
                .change_stream_after_unrecorded_frames(
                    SceneStream::Main,
                    camera_source("3"),
                    InterruptionCause::CameraSwitched,
                    unrecorded,
                )
                .expect("смена объектива");
        }
        if step == 5 {
            writer
                .open_stream(SceneStream::Secondary, camera_source("2"))
                .expect("вторая камера");
        }
        // Метки основной идут со сдвигом: после потери на кадре 5 пропущен один шаг частоты.
        let slot = step as i64 + i64::from(step >= 5);
        let main_index = step;
        let (camera, sequence) = if step < ABANDONED_MAIN_BEFORE_SWITCH {
            ("2", step)
        } else {
            // При смене объектива кадры, снятые во время неё, до записи не дошли: номера камеры уходят вперёд.
            ("3", step + 2)
        };
        let loss = match step {
            0 => CameraLossBefore::NotJudged,
            5 => CameraLossBefore::Lost {
                frames: 1.try_into().expect("1"),
            },
            _ => CameraLossBefore::OnPace,
        };
        let main = ExpectedFrame {
            stream: SceneStream::Main,
            index: main_index,
            sequence,
            timestamp_nanos: FIRST_TIMESTAMP_NANOS + FRAME_INTERVAL_NANOS * slot,
            camera,
            loss,
            buffer_seed: sequence,
        };
        write_expected(&mut writer, &main);
        frames.push(main);
        if (5..12).contains(&step) {
            let secondary_index = step - 5;
            let secondary = ExpectedFrame {
                stream: SceneStream::Secondary,
                index: secondary_index,
                sequence: secondary_index,
                timestamp_nanos: main.timestamp_nanos + 3_000_000,
                camera: "2",
                loss: if secondary_index == 0 {
                    CameraLossBefore::NotJudged
                } else {
                    CameraLossBefore::OnPace
                },
                buffer_seed: 1000 + secondary_index,
            };
            write_expected(&mut writer, &secondary);
            frames.push(secondary);
        }
        let samples: Vec<GyroSample> = (0..GYRO_PER_STEP)
            .map(|_| {
                gyro_time += 2_500_000;
                gyro_sample(gyro_time)
            })
            .collect();
        gyro_sensor.append(&mut writer, &gyro_as_samples(&samples));
        gyro.extend(samples);
        let gravity_sample = crate::scene_support::gravity_sample(gyro_time);
        gravity_sensor.append(&mut writer, &[gravity_as_sample(&gravity_sample)]);
        gravity.push(gravity_sample);
    }
    if tail == AbandonedTail::EmptyLastSegment {
        writer
            .change_stream(SceneStream::Main, camera_source("2"), InterruptionCause::CameraSwitched)
            .expect("пустой сегмент");
    }
    // Писатель брошен без закрытия: ровно то, что остаётся от убитого приложения.
    drop(writer);
    AbandonedScene {
        dir,
        path,
        frames,
        gyro,
        gravity,
    }
}

fn write_expected(writer: &mut SceneWriter, frame: &ExpectedFrame) {
    let header = scene_frame_header(frame.sequence, frame.timestamp_nanos, frame.loss);
    let outcome = writer
        .write_frame(frame.stream, header, &buffer_for(frame.buffer_seed))
        .expect("кадр");
    assert_eq!(outcome, SceneFrameOutcome::Written(FrameIndex(frame.index)));
}

/// Читает кадры потока по номеру и сверяет с записанным: номер, метка, ответ камеры, камера паспорта, пометка
/// потери, байты. Возвращает, сколько кадров прочитано.
pub fn assert_stream_matches(reader: &mut SceneReader, stream: SceneStream, expected: &[ExpectedFrame]) -> usize {
    assert_eq!(
        reader.frame_count(stream).expect("кадров в потоке"),
        expected.len() as u64,
        "кадров в потоке {stream}"
    );
    let mut buffer = vec![0u8; frame_record_bytes() as usize];
    for frame in expected {
        let read = reader.frame(stream, FrameIndex(frame.index)).expect("кадр");
        assert_eq!(read.index, FrameIndex(frame.index));
        assert_eq!(
            read.passport.sequence,
            FrameSequence(frame.sequence),
            "номер кадра {}",
            frame.index
        );
        assert_eq!(
            read.passport.sensor_timestamp,
            SensorTimestamp::from_nanos(frame.timestamp_nanos)
        );
        assert_eq!(
            read.passport.capture,
            header_for(frame.sequence).capture,
            "ответ камеры {}",
            frame.index
        );
        assert_eq!(
            read.passport.stream.camera,
            camera_id(frame.camera),
            "камера кадра {}",
            frame.index
        );
        assert_eq!(
            read.camera_loss_before, frame.loss,
            "пометка потери перед кадром {}",
            frame.index
        );
        read.bytes.read_into(&mut buffer).expect("байты кадра");
        assert_eq!(
            buffer,
            buffer_for(frame.buffer_seed),
            "байты кадра {} потока {stream}",
            frame.index
        );
    }
    expected.len()
}

/// Лента одного потока целиком.
pub fn stream_timeline_items(reader: &SceneReader, stream: SceneStream) -> Vec<SceneItem> {
    reader
        .stream_timeline(stream)
        .expect("лента")
        .map(|item| item.expect("лента читается"))
        .collect()
}

/// Номера кадров, которые отдала лента, по порядку.
pub fn frame_indexes(items: &[SceneItem]) -> Vec<u64> {
    items
        .iter()
        .filter_map(|item| match item {
            SceneItem::Frame(frame) => Some(frame.index.0),
            SceneItem::StreamBegan(_) | SceneItem::Gap(_) => None,
        })
        .collect()
}

/// Метка кадра `slot` обычной частоты, как её пишут общие заготовки.
pub fn slot_timestamp(slot: u64) -> SensorTimestamp {
    timestamp_of(slot)
}

// --- Подмена манифеста ---------------------------------------------------------------------------------

const SEAL_PREFIX: &str = "{\"text_crc32c\":\"";
/// Восемь цифр суммы и разделитель после них.
const SEAL_DIGITS_AND_SEPARATOR: usize = 10;

/// Правит текст запечатанного манифеста (всё после печати) и печатает заново: манифест цел, но «чужой».
/// Печать считается без завершающего перевода строки, как у писателя.
pub fn reseal_manifest(sealed: &[u8], edit: impl FnOnce(String) -> String) -> Vec<u8> {
    let (edited, ending) = edit_sealed_part(sealed, edit);
    let crc = raw_series::crc32c::crc32c(edited.as_bytes());
    format!("{SEAL_PREFIX}{crc:08x}\",{edited}{ending}").into_bytes()
}

/// То же, но без печати: открывающая скобка и остальной текст, как у манифеста серии версии 1.
pub fn bare_manifest(sealed: &[u8], edit: impl FnOnce(String) -> String) -> Vec<u8> {
    let (edited, ending) = edit_sealed_part(sealed, edit);
    format!("{{{edited}{ending}").into_bytes()
}

/// Запечатанная часть манифеста после правки и завершающий перевод строки (если он был).
fn edit_sealed_part(sealed: &[u8], edit: impl FnOnce(String) -> String) -> (String, &'static str) {
    let text = String::from_utf8(sealed.to_vec()).expect("манифест — UTF-8");
    let ending = if text.ends_with('\n') { "\n" } else { "" };
    let text = text.strip_suffix('\n').unwrap_or(&text);
    let after_prefix = text.strip_prefix(SEAL_PREFIX).expect("манифест запечатан");
    (edit(after_prefix[SEAL_DIGITS_AND_SEPARATOR..].to_owned()), ending)
}

// --- Где лежит кадр ------------------------------------------------------------------------------------

/// Где лежит кадр потока: файлы его сегмента и положение внутри.
pub struct FrameSite {
    pub frames_file: String,
    pub index_file: String,
    pub header_file: String,
    pub results_file: String,
    pub within: u64,
}

pub fn site_of(scene: &Path, stream: SceneStream, frame: u64) -> FrameSite {
    let reader = SceneReader::open(scene).expect("открыть сцену");
    let segments = reader.segments(stream).expect("сегменты");
    let facts = segments
        .iter()
        .find(|facts| facts.first_frame.0 <= frame && frame < facts.first_frame.0 + facts.frames)
        .expect("сегмент кадра");
    FrameSite {
        frames_file: format!("{}.frames.bin", facts.segment),
        index_file: format!("{}.frames.jsonl", facts.segment),
        header_file: format!("{}.segment.json", facts.segment),
        results_file: format!("{}.results.bin", facts.segment),
        within: frame - facts.first_frame.0,
    }
}

// --- Разбор отчёта проверки ----------------------------------------------------------------------------

pub fn verify(path: &Path) -> SceneVerifyReport {
    verify_scene(path).expect("сцена читается, проверка идёт")
}

pub fn stream_report(report: &SceneVerifyReport, stream: SceneStream) -> &StreamReport {
    report
        .streams
        .iter()
        .find(|candidate| candidate.stream == stream)
        .expect("поток в отчёте")
}

/// Файл, который называет находка; `None` — находка не про файл.
pub fn problem_file(problem: &SceneProblem) -> Option<&str> {
    match problem {
        SceneProblem::FrameDamaged { place, .. }
        | SceneProblem::FrameIndexDamaged { place, .. }
        | SceneProblem::FileDamaged { place, .. }
        | SceneProblem::RawResultDamaged { place, .. }
        | SceneProblem::Disagreement { place, .. } => Some(&place.file),
        _ => None,
    }
}

pub fn damaged_frames(report: &SceneVerifyReport) -> Vec<(SceneStream, u64)> {
    let mut frames = Vec::new();
    for problem in &report.problems {
        if let SceneProblem::FrameDamaged { stream, frame, .. } = problem {
            frames.push((*stream, frame.0));
        }
    }
    frames
}

pub fn index_damaged_frames(report: &SceneVerifyReport) -> Vec<(SceneStream, u64)> {
    let mut frames = Vec::new();
    for problem in &report.problems {
        if let SceneProblem::FrameIndexDamaged { stream, frame, .. } = problem {
            frames.push((*stream, frame.0));
        }
    }
    frames
}
