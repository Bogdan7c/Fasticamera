//! `FORMAT.md` описывает ровно то, что пишет код, — в обе стороны.
//!
//! Тест собирает всё, что может оказаться в файлах сцены: настоящую сцену со всеми возможностями формата и
//! образцы каждого варианта каждого перечисления. Из них получается список путей полей. Он обязан совпасть со
//! списком в таблицах `FORMAT.md`:
//! * поле пишется, а в описании его нет — тест падает;
//! * поле описано, а код его не пишет — тоже;
//! * поле-слово (`слово: …`) перечисляет все значения, которые код умеет записать, и ничего лишнего.
//!
//! Новый вариант перечисления ломает сборку этого файла: образцы собраны через `match` без «всего прочего».

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::Path;

use camera_contract::capabilities::{ColorCalibrationSet, FpsRange, FrameDuration};
use camera_contract::control::ExposureBias;
use camera_contract::exposure_stamp::{ExposureStamp, FrameExposureStamp};
use camera_contract::flash::FlashShotId;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence, MissingCaptureMeta};
use camera_contract::geometry::PixelSize;
use camera_contract::lens_shading::NotCalibratedReason;
use camera_contract::stream::FrameRateMechanism;
use camera_contract::three_a::{BurstId, PointRequestId, RequestOrigin};
use common::{TestDir, calibrated_lens_shading, stream_passport};
use raw_series::scene::synthetic::{SyntheticScenePlan, write_synthetic_scene};
use raw_series::scene::{
    AudioGap, AudioGapCause, AudioLine, AudioTimeSource, CameraLossBefore, ConfigFile, ConfigPart, DataSync,
    GpuMemoryAtStart, JournalLink, ProfileName, SceneEnding, SceneFrameLine, SceneId, SceneManifest, SceneOutcome,
    SceneStream, SegmentHeader, SegmentOpening,
};
use raw_series::stream_record::{LensShadingRecord, StreamPassportRecord};
use raw_series::{FramesWriteMode, InterruptionCause, RegionKind, SeriesOrigin, SkipReason};
use serde::de::DeserializeOwned;
use serde_json::Value;
use shell_contract::audio_capture::{AudioActualBackend, AudioInputSource, AudioSampleEncoding};
use shell_contract::clock::BoottimeNanos;

/// Вид файла: заголовок раздела в `FORMAT.md` и хвост имени настоящего файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FileKind {
    Manifest,
    SegmentHeader,
    FrameIndex,
    Gyro,
    Gravity,
    Audio,
}

impl FileKind {
    const ALL: [Self; 6] = [
        Self::Manifest,
        Self::SegmentHeader,
        Self::FrameIndex,
        Self::Gyro,
        Self::Gravity,
        Self::Audio,
    ];

    /// Имя в заголовке раздела.
    fn section(self) -> &'static str {
        match self {
            Self::Manifest => "series.json",
            Self::SegmentHeader => "*.segment.json",
            Self::FrameIndex => "*.frames.jsonl",
            Self::Gyro => "gyro.jsonl",
            Self::Gravity => "gravity.jsonl",
            Self::Audio => "audio.jsonl",
        }
    }

    fn file_suffix(self) -> &'static str {
        self.section().trim_start_matches('*')
    }
}

/// Что встретилось по одному пути: слова (строковые значения).
type PathWords = BTreeMap<String, BTreeSet<String>>;

/// Мелкие формы, которые повторяются десятки раз: в описании они разобраны один раз, в «Общих типах».
/// Форма узнаётся по ТОЧНОМУ набору полей: добавленное поле перестаёт совпадать и всплывает неописанным.
const SHARED_SHAPES: [&[&str]; 4] = [
    &["height", "width"],
    &["left", "size", "top"],
    &["denominator", "numerator"],
    &["nanos", "secs"],
];

fn is_shared_shape(fields: &serde_json::Map<String, Value>) -> bool {
    let names: BTreeSet<&str> = fields.keys().map(String::as_str).collect();
    SHARED_SHAPES
        .iter()
        .any(|shape| names == shape.iter().copied().collect())
}

/// Обходит значение: объект добавляет имя поля, список — `[]`.
fn collect_paths(value: &Value, path: &str, found: &mut PathWords) {
    match value {
        Value::Object(fields) if is_shared_shape(fields) => {}
        Value::Object(fields) => {
            for (name, field) in fields {
                let field_path = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}.{name}")
                };
                found.entry(field_path.clone()).or_default();
                collect_paths(field, &field_path, found);
            }
        }
        Value::Array(items) => items
            .iter()
            .for_each(|item| collect_paths(item, &format!("{path}[]"), found)),
        Value::String(word) => {
            found.entry(path.to_owned()).or_default().insert(word.clone());
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

// --- Что пишет код ---------------------------------------------------------------------------------------

/// Объявляет все варианты перечисления и охраняет их полноту: вариант, забытый в списке, ломает сборку здесь.
macro_rules! every_variant {
    ($type:ty: $($pattern:pat => $sample:expr),+ $(,)?) => {{
        #[allow(dead_code, reason = "нужна только проверка полноты при сборке")]
        fn all_variants_are_listed(value: &$type) {
            match value { $($pattern => {}),+ }
        }
        let samples: Vec<$type> = vec![$($sample),+];
        samples
    }};
}

fn interruption_causes() -> Vec<InterruptionCause> {
    every_variant!(InterruptionCause:
        InterruptionCause::CameraSwitched => InterruptionCause::CameraSwitched,
        InterruptionCause::StreamRestarted => InterruptionCause::StreamRestarted,
        InterruptionCause::CameraDisconnected => InterruptionCause::CameraDisconnected,
        InterruptionCause::Other { .. } => InterruptionCause::Other { message: "иное".to_owned() },
    )
}

fn skip_reasons() -> Vec<SkipReason> {
    every_variant!(SkipReason:
        SkipReason::QueueOverflow => SkipReason::QueueOverflow,
        SkipReason::BufferReadFailed => SkipReason::BufferReadFailed,
        SkipReason::WriteFailed => SkipReason::WriteFailed,
        SkipReason::OutOfSpace => SkipReason::OutOfSpace,
    )
}

fn streams() -> Vec<SceneStream> {
    every_variant!(SceneStream:
        SceneStream::Main => SceneStream::Main,
        SceneStream::Secondary => SceneStream::Secondary,
    )
}

fn endings() -> Vec<SceneEnding> {
    let recorder_lost = |stream, reason| SceneEnding::RecorderLost {
        stream,
        sequence: Some(FrameSequence(1)),
        sensor_timestamp: None,
        reason,
    };
    let mut endings = every_variant!(SceneEnding:
        SceneEnding::Stopped => SceneEnding::Stopped,
        SceneEnding::SizeLimit => SceneEnding::SizeLimit,
        SceneEnding::OutOfSpace => SceneEnding::OutOfSpace,
        SceneEnding::RecorderLost { .. } => recorder_lost(SceneStream::Main, SkipReason::QueueOverflow),
        SceneEnding::WriteFailed { .. } => SceneEnding::WriteFailed { message: "отказ".to_owned() },
        SceneEnding::CameraInterrupted { .. } => SceneEnding::CameraInterrupted {
            cause: InterruptionCause::CameraDisconnected,
        },
    );
    endings.extend(
        skip_reasons()
            .into_iter()
            .map(|reason| recorder_lost(SceneStream::Secondary, reason)),
    );
    endings.extend(
        interruption_causes()
            .into_iter()
            .map(|cause| SceneEnding::CameraInterrupted { cause }),
    );
    endings
}

/// Манифест сцены во всех видах, которые он принимает.
fn manifest_samples(base: &SceneManifest) -> Vec<Value> {
    let mut samples = Vec::new();
    let mut with = |change: &dyn Fn(&mut SceneManifest)| {
        let mut manifest = base.clone();
        change(&mut manifest);
        samples.push(serde_json::to_value(&manifest).expect("манифест"));
    };
    let origins = every_variant!(SeriesOrigin:
        SeriesOrigin::Shutter => SeriesOrigin::Shutter,
        SeriesOrigin::Scenario { .. } => SeriesOrigin::Scenario { name: "сценарий".to_owned() },
    );
    for origin in origins {
        with(&|manifest| manifest.origin = origin.clone());
    }
    let gpu_memory = every_variant!(GpuMemoryAtStart:
        GpuMemoryAtStart::ResetBeforeFirstFrame => GpuMemoryAtStart::ResetBeforeFirstFrame,
        GpuMemoryAtStart::NotReset => GpuMemoryAtStart::NotReset,
        GpuMemoryAtStart::NotRecorded => GpuMemoryAtStart::NotRecorded,
    );
    for state in gpu_memory {
        with(&|manifest| manifest.gpu_memory = state);
    }
    for ending in endings() {
        with(&|manifest| manifest.outcome = SceneOutcome::Ended { ending: ending.clone() });
    }
    let outcomes = every_variant!(SceneOutcome:
        SceneOutcome::InProgress => SceneOutcome::InProgress,
        SceneOutcome::Ended { .. } => SceneOutcome::Ended { ending: SceneEnding::Stopped },
    );
    for outcome in outcomes {
        with(&|manifest| manifest.outcome = outcome.clone());
    }
    let syncs = every_variant!(DataSync:
        DataSync::NotFinished => DataSync::NotFinished,
        DataSync::Synced => DataSync::Synced,
        DataSync::Failed { .. } => DataSync::Failed { message: "отказ".to_owned() },
    );
    for sync in syncs {
        with(&|manifest| manifest.data_sync = sync.clone());
    }
    let linked = base.journal.clone();
    let journals = every_variant!(JournalLink:
        JournalLink::Linked { .. } => linked.clone(),
        JournalLink::Missing { .. } => JournalLink::Missing { reason: "нет".to_owned() },
    );
    for journal in journals {
        with(&|manifest| manifest.journal = journal.clone());
    }
    let parts = every_variant!(ConfigPart:
        ConfigPart::AppSettings => ConfigPart::AppSettings,
        ConfigPart::LaunchConfig => ConfigPart::LaunchConfig,
        ConfigPart::Look => ConfigPart::Look,
        ConfigPart::DeviceProfile { .. } => ConfigPart::DeviceProfile { name: ProfileName::new("noise").expect("имя") },
    );
    with(&|manifest| {
        manifest.config = parts
            .iter()
            .map(|part| ConfigFile {
                part: part.clone(),
                file_name: "config-x.json".to_owned(),
            })
            .collect();
    });
    for opening in openings() {
        with(&|manifest| manifest.segments[0].opening = opening.clone());
    }
    for stream in streams() {
        with(&|manifest| manifest.segments[0].segment.stream = stream);
    }
    samples
}

fn openings() -> Vec<SegmentOpening> {
    let at = BoottimeNanos::from_nanos(1);
    let mut openings = every_variant!(SegmentOpening:
        SegmentOpening::StreamOpened => SegmentOpening::StreamOpened,
        SegmentOpening::StreamChanged { .. } => SegmentOpening::StreamChanged { cause: InterruptionCause::CameraSwitched },
        SegmentOpening::Resumed { .. } => SegmentOpening::Resumed { paused_at: at, resumed_at: at },
        SegmentOpening::FileSizeLimit => SegmentOpening::FileSizeLimit,
    );
    openings.extend(
        interruption_causes()
            .into_iter()
            .map(|cause| SegmentOpening::StreamChanged { cause }),
    );
    openings
}

/// Заголовок сегмента во всех видах: калибровка виньетирования, темп, режим записи, области.
fn header_samples(base: &SegmentHeader) -> Vec<Value> {
    let mut samples = Vec::new();
    let mut with = |change: &dyn Fn(&mut SegmentHeader)| {
        let mut header = base.clone();
        change(&mut header);
        samples.push(serde_json::to_value(&header).expect("заголовок"));
    };
    with(&|header| {
        header.passport.lens_shading =
            StreamPassportRecord::from_passport(&stream_passport(calibrated_lens_shading())).lens_shading;
        header.passport.color_calibration = vec![color_calibration()];
    });
    let size = header_size(base);
    let reasons = every_variant!(NotCalibratedReason:
        NotCalibratedReason::NoCalibrationForCamera => NotCalibratedReason::NoCalibrationForCamera,
        NotCalibratedReason::ActiveArrayMismatch { .. } =>
            NotCalibratedReason::ActiveArrayMismatch { calibration: size, camera: size },
        NotCalibratedReason::DeviceNotInProfile => NotCalibratedReason::DeviceNotInProfile,
    );
    for reason in reasons {
        with(&|header| header.passport.lens_shading = LensShadingRecord::NotCalibrated { reason });
    }
    let mechanisms = every_variant!(FrameRateMechanism:
        FrameRateMechanism::HalDefault => FrameRateMechanism::HalDefault,
        FrameRateMechanism::PublicAeTargetRange { .. } => FrameRateMechanism::PublicAeTargetRange {
            range: FpsRange { min: 30, max: 30 },
        },
        FrameRateMechanism::VendorSensorFrameDurationOverride { .. } =>
            FrameRateMechanism::VendorSensorFrameDurationOverride { frame_duration: FrameDuration::from_nanos(16_666_666) },
    );
    for mechanism in mechanisms {
        with(&|header| header.passport.frame_rate_mechanism = mechanism);
    }
    let write_modes = every_variant!(FramesWriteMode:
        FramesWriteMode::Direct => FramesWriteMode::Direct,
        FramesWriteMode::Buffered { .. } => FramesWriteMode::buffered("через кэш"),
    );
    for mode in write_modes {
        with(&|header| header.write_mode = mode.clone());
    }
    let region_kinds = every_variant!(RegionKind:
        RegionKind::WholeBuffer => RegionKind::WholeBuffer,
        RegionKind::Crop => RegionKind::Crop,
    );
    for kind in region_kinds {
        with(&|header| header.regions[0].kind = kind);
    }
    for opening in openings() {
        with(&|header| header.opening = opening.clone());
    }
    for stream in streams() {
        with(&|header| header.segment.stream = stream);
    }
    samples
}

fn header_size(header: &SegmentHeader) -> PixelSize {
    PixelSize::new(header.buffer.width, header.buffer.height)
}

fn color_calibration() -> ColorCalibrationSet {
    let camera = camera_contract::fixtures::main_wide_camera();
    match camera.capabilities.raw {
        camera_contract::capabilities::RawSupport::Supported(raw) => raw.color_calibration[0],
        other => panic!("у образца камеры нет RAW: {other:?}"),
    }
}

/// Строка индекса кадров во всех видах: пометки потерь, кадр без ответа камеры, происхождение, метка экспозиции.
fn frame_line_samples(base: &SceneFrameLine) -> Vec<Value> {
    let FrameCaptureMeta::Paired(paired) = base.capture else {
        panic!("образец кадра — с ответом камеры");
    };
    let mut lines = Vec::new();
    let losses = every_variant!(CameraLossBefore:
        CameraLossBefore::NotJudged => CameraLossBefore::NotJudged,
        CameraLossBefore::OnPace => CameraLossBefore::OnPace,
        CameraLossBefore::Lost { .. } => CameraLossBefore::Lost { frames: NonZeroU64::MIN },
    );
    lines.extend(losses.into_iter().map(|camera_loss_before| SceneFrameLine {
        camera_loss_before,
        ..*base
    }));
    let missing = every_variant!(MissingCaptureMeta:
        MissingCaptureMeta::PairingTimedOut => MissingCaptureMeta::PairingTimedOut,
        MissingCaptureMeta::StreamStopped => MissingCaptureMeta::StreamStopped,
    );
    lines.extend(missing.into_iter().map(|reason| SceneFrameLine {
        capture: FrameCaptureMeta::Missing { reason },
        ..*base
    }));
    let origins = every_variant!(RequestOrigin:
        RequestOrigin::Repeating => RequestOrigin::Repeating,
        RequestOrigin::FocusTrigger { .. } => RequestOrigin::FocusTrigger { request: PointRequestId(1) },
        RequestOrigin::Burst { .. } => RequestOrigin::Burst { burst: BurstId(1), index: 0 },
        RequestOrigin::FlashStill { .. } => RequestOrigin::FlashStill { shot: FlashShotId(1) },
        RequestOrigin::Unknown => RequestOrigin::Unknown,
    );
    for origin in origins {
        let mut details = paired;
        details.result.three_a.origin = origin;
        lines.push(SceneFrameLine {
            capture: FrameCaptureMeta::Paired(details),
            ..*base
        });
    }
    let stamps = every_variant!(ExposureStamp:
        ExposureStamp::FromTarget { .. } => ExposureStamp::FromTarget { compensation: ExposureBias::NONE },
        ExposureStamp::Explicit => ExposureStamp::Explicit,
    );
    let frame_stamps = every_variant!(FrameExposureStamp:
        FrameExposureStamp::Echoed { .. } => FrameExposureStamp::echoed(ExposureStamp::Explicit),
        FrameExposureStamp::Lost => FrameExposureStamp::Lost,
    );
    for stamp in frame_stamps
        .into_iter()
        .chain(stamps.into_iter().map(FrameExposureStamp::echoed))
    {
        let mut details = paired;
        details.result.three_a.exposure_stamp = stamp;
        lines.push(SceneFrameLine {
            capture: FrameCaptureMeta::Paired(details),
            ..*base
        });
    }
    lines
        .iter()
        .map(|line| serde_json::to_value(line).expect("строка кадра"))
        .collect()
}

/// Строки звука во всех видах: каждое кодирование, источник и причина дыры.
fn audio_line_samples(recorded: &[AudioLine]) -> Vec<Value> {
    let mut lines = Vec::new();
    for line in recorded {
        match line {
            AudioLine::Opened { format } => {
                let encodings = every_variant!(AudioSampleEncoding:
                    AudioSampleEncoding::Pcm16Le => AudioSampleEncoding::Pcm16Le,
                    AudioSampleEncoding::Pcm24PackedLe => AudioSampleEncoding::Pcm24PackedLe,
                    AudioSampleEncoding::PcmFloatLe => AudioSampleEncoding::PcmFloatLe,
                );
                let backends = every_variant!(AudioActualBackend:
                    AudioActualBackend::AAudioUnprocessed => AudioActualBackend::AAudioUnprocessed,
                    AudioActualBackend::AudioRecordUnprocessed => AudioActualBackend::AudioRecordUnprocessed,
                    AudioActualBackend::AudioRecordVoiceRecognition => AudioActualBackend::AudioRecordVoiceRecognition,
                    AudioActualBackend::AudioRecordMic => AudioActualBackend::AudioRecordMic,
                    AudioActualBackend::AudioRecordCamcorder => AudioActualBackend::AudioRecordCamcorder,
                );
                let sources = every_variant!(AudioInputSource:
                    AudioInputSource::Auto => AudioInputSource::Auto,
                    AudioInputSource::BuiltIn => AudioInputSource::BuiltIn,
                    AudioInputSource::UsbC => AudioInputSource::UsbC,
                    AudioInputSource::Bluetooth => AudioInputSource::Bluetooth,
                );
                let mut opened = |change: &dyn Fn(&mut raw_series::scene::AudioFormat)| {
                    let mut format = *format;
                    change(&mut format);
                    lines.push(AudioLine::Opened { format });
                };
                encodings
                    .iter()
                    .for_each(|encoding| opened(&|format| format.encoding = *encoding));
                backends
                    .iter()
                    .for_each(|backend| opened(&|format| format.backend = *backend));
                sources
                    .iter()
                    .for_each(|source| opened(&|format| format.source = *source));
            }
            AudioLine::Block(block) => {
                let time_sources = every_variant!(AudioTimeSource:
                    AudioTimeSource::Platform => AudioTimeSource::Platform,
                    AudioTimeSource::Extrapolated => AudioTimeSource::Extrapolated,
                );
                lines.extend(time_sources.into_iter().map(|time_source| {
                    let mut block = *block;
                    block.time_source = time_source;
                    AudioLine::Block(block)
                }));
            }
            AudioLine::Gap(_) => {
                let causes = every_variant!(AudioGapCause:
                    AudioGapCause::RecorderOverflow => AudioGapCause::RecorderOverflow,
                    AudioGapCause::CaptureFailed { .. } => AudioGapCause::CaptureFailed { message: "отказ".to_owned() },
                );
                lines.extend(causes.into_iter().map(|cause| {
                    AudioLine::Gap(AudioGap {
                        cause,
                        lost_frames: Some(1),
                    })
                }));
            }
        }
    }
    lines
        .iter()
        .map(|line| serde_json::to_value(line).expect("строка звука"))
        .collect()
}

/// Все JSON-объекты файлов одного вида в каталоге настоящей сцены.
fn objects_of_kind(directory: &Path, kind: FileKind) -> Vec<Value> {
    let mut objects = Vec::new();
    for entry in std::fs::read_dir(directory).expect("каталог сцены") {
        let path = entry.expect("файл").path();
        let name = path.file_name().expect("имя").to_string_lossy().into_owned();
        if !name.ends_with(kind.file_suffix()) {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("текст");
        if name.ends_with(".jsonl") {
            objects.extend(
                text.lines()
                    .map(|line| serde_json::from_str::<Value>(line).expect("строка")),
            );
        } else {
            objects.push(serde_json::from_str(&text).expect("документ"));
        }
    }
    assert!(
        !objects.is_empty(),
        "в сцене нет ни одного файла вида «{}»",
        kind.section()
    );
    objects
}

fn parse_all<T: DeserializeOwned>(objects: &[Value]) -> Vec<T> {
    objects
        .iter()
        .map(|object| serde_json::from_value(object.clone()).expect("разбор своего же файла"))
        .collect()
}

/// Всё, что код может записать в файл этого вида.
fn written_by_code(directory: &Path, kind: FileKind) -> PathWords {
    let mut objects = objects_of_kind(directory, kind);
    let variants = match kind {
        FileKind::Manifest => manifest_samples(&parse_all(&objects)[0]),
        FileKind::SegmentHeader => header_samples(&parse_all(&objects)[0]),
        FileKind::FrameIndex => frame_line_samples(&parse_all(&objects)[0]),
        FileKind::Audio => audio_line_samples(&parse_all(&objects)),
        // Настоящая сцена содержит обе строки датчика: показание и потерю (гироскоп) — а гравитация пишется
        // тем же кодом, поэтому её потеря собрана здесь.
        FileKind::Gyro => Vec::new(),
        FileKind::Gravity => vec![serde_json::json!({"event": "lost", "after": null, "before": 1, "samples": 1})],
    };
    objects.extend(variants);
    let mut found = PathWords::new();
    for object in &objects {
        collect_paths(object, "", &mut found);
    }
    found
}

// --- Что сказано в описании --------------------------------------------------------------------------------

/// Строка таблицы: `| \`путь\` | тип | смысл |`.
#[derive(Debug)]
struct DocumentedField {
    /// Все разрешённые слова, если тип поля — «слово: …».
    words: Option<BTreeSet<String>>,
    meaning: String,
}

/// Слова в обратных кавычках.
fn quoted_words(text: &str) -> BTreeSet<String> {
    text.split('`').skip(1).step_by(2).map(str::to_owned).collect()
}

fn documented(text: &str) -> BTreeMap<FileKind, BTreeMap<String, DocumentedField>> {
    let mut sections = BTreeMap::new();
    let mut current: Option<FileKind> = None;
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("### ") {
            current = FileKind::ALL
                .into_iter()
                .find(|kind| title.starts_with(&format!("`{}`", kind.section())));
            continue;
        }
        let (Some(kind), Some(row)) = (current, line.strip_prefix("| `")) else {
            continue;
        };
        let cells: Vec<&str> = row.split(" | ").collect();
        let [path, field_type, meaning] = cells.as_slice() else {
            panic!("строка таблицы не из трёх столбцов: {line}");
        };
        let path = path.trim().trim_end_matches('`').to_owned();
        let words = field_type.strip_prefix("слово: ").map(quoted_words);
        let field = DocumentedField {
            words,
            meaning: meaning.trim().trim_end_matches('|').trim().to_owned(),
        };
        let fields: &mut BTreeMap<String, DocumentedField> = sections.entry(kind).or_default();
        assert!(
            fields.insert(path.clone(), field).is_none(),
            "поле «{path}» описано дважды"
        );
    }
    sections
}

#[test]
fn format_document_matches_what_the_code_writes() {
    let workspace = TestDir::new("format-doc");
    let directory = workspace.path().join("scene");
    let plan = SyntheticScenePlan::everything(SceneId::new("format-doc").expect("номер"));
    let truth = write_synthetic_scene(&directory, &plan).expect("сцена");
    assert!(!truth.frames.is_empty());

    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("FORMAT.md")).expect("FORMAT.md");
    let sections = documented(&text);
    let mut disagreements = Vec::new();
    for kind in FileKind::ALL {
        let written = written_by_code(&directory, kind);
        let empty = BTreeMap::new();
        let described = sections.get(&kind).unwrap_or(&empty);
        let section = kind.section();
        for (path, words) in &written {
            match described.get(path) {
                None => disagreements.push(format!("{section}: поле `{path}` пишется, но не описано")),
                Some(field) => {
                    if field.meaning.is_empty() {
                        disagreements.push(format!("{section}: у поля `{path}` нет смысла"));
                    }
                    if let Some(allowed) = &field.words
                        && allowed != words
                    {
                        disagreements.push(format!(
                            "{section}: `{path}` пишет слова {words:?}, описаны {allowed:?}"
                        ));
                    }
                }
            }
        }
        for path in described.keys().filter(|path| !written.contains_key(*path)) {
            disagreements.push(format!("{section}: поле `{path}` описано, но код его не пишет"));
        }
    }
    assert!(
        disagreements.is_empty(),
        "FORMAT.md расходится с кодом ({}):\n{}",
        disagreements.len(),
        disagreements.join("\n")
    );
}
