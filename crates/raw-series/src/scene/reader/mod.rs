//! Чтение сцены: [`SceneReader`] открывает каталог любой известной версии и отдаёт кадры, датчики и звук.
//!
//! * Серия версии 1 читается как сцена из одного сегмента.
//! * Сцена без итога читается до последнего целого кадра, отброшенное — в [`SceneReader::warnings`].
//! * Версия, которой эта сборка не знает, отвергается с понятным сообщением.
//! * Испорченный манифест не читается вовсе: он описывает всю сцену, и гадать по нему нельзя.
//!
//! Читатель только читает: сцена после записи не меняется (E66).
//!
//! Датчики (общий механизм, гироскоп и гравитация в прежнем виде) — в `sensors`.

mod cameras;
mod config;
mod journal;
mod seal;
mod sensors;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use self::cameras::cameras_by_file_name;
use self::config::{config_files_by_name, read_unsealed};
use self::journal::find_unsealed_journal;
pub use self::seal::{CameraDescriptionText, CheckedBytes, ConfigText, JournalFile, SealCheck};
use self::sensors::open_sensors;
use super::audio_reader::SceneAudio;
use super::camera_description::CameraDescriptionFile;
use super::config_part::ConfigPart;
use super::error::SceneReadError;
use super::files::{
    AUDIO_BYTES_FILE_NAME, AUDIO_INDEX_FILE_NAME, GYRO_FILE_NAME, ScenePlace, config_file_name, is_plain_file_name,
};
use super::frame::SceneFrame;
use super::frame_line::SceneFrameLine;
use super::from_series::open_series;
use super::line_file::{LineFile, OptionalFile};
use super::manifest::{
    ClosingCounters, ConfigFile, FileSeal, JournalLink, SCENE_FORMAT_VERSION, SceneEnding, SceneLimits, SceneManifest,
    SceneOutcome,
};
use super::manifest_file::{read_manifest_text, seal_file};
use super::memory::SceneMemory;
use super::recovery::recover_streams;
use super::segment::{FrameSpan, SceneStream, SegmentFacts};
use super::sensor::SensorKind;
use super::sensor_reader::{SceneSensor, SensorEntry, SensorFile, SensorLineFormat, SensorSource};
use super::tables::{LoadedSegment, SceneTables, SegmentEntry, StreamTable};
use super::timeline::{SceneTimeline, StreamTimeline};
use super::warm_up::{SceneWarmUp, WarmUpRecord};
use crate::events::FrameIndex;
use crate::manifest::{
    CameraLostFrames, EnvironmentFacts, FORMAT_VERSION, RecordingEnvironment, SeriesOrigin, SeriesOutcome, SeriesStamp,
};
use crate::place::MANIFEST_FILE_NAME;
use crate::sealed_json::unseal;
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use serde::Serialize;

/// Чем кончилась запись.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum SceneCompletion {
    /// Сцену закрыли; причина названа.
    Ended { ending: SceneEnding },
    /// Итога нет: запись оборвана (приложение убито, питание).
    AbandonedWithoutOutcome,
    /// Это серия версии 1, у неё свои исходы.
    #[serde(untagged)]
    SeriesEnded(SeriesOutcome),
}

/// Что читатель отбросил или заметил, не отказываясь открыть сцену.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "warning")]
pub enum SceneWarning {
    /// Кадры потока после этого места не читаются: запись оборвана.
    TailDropped { place: ScenePlace, reason: String },
    /// Последняя строка файла оборвана и отброшена.
    UnfinishedLineDropped { file: String, bytes: u64 },
    /// Файл датчика или звука закрытой сцены пропал. Кадры читаются, а запрос к этому файлу вернёт ошибку.
    FileMissing { file: String },
}

/// Всё, что известно о сцене в целом.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneFacts {
    /// 1 — серия, 2 — сцена.
    pub format_version: u32,
    pub scene_id: String,
    pub origin: SeriesOrigin,
    pub environment: RecordingEnvironment,
    pub build_revision: Option<String>,
    pub started: SeriesStamp,
    pub start_facts: EnvironmentFacts,
    pub end_facts: Option<EnvironmentFacts>,
    /// `None` — серия версии 1: пределов у неё не было.
    pub limits: Option<SceneLimits>,
    /// Опись памяти алгоритмов на старте. «Не записана» у серии версии 1 и у сцены без итога.
    pub memory: SceneMemory,
    /// Разгон в начале сцены (FR85).
    pub warm_up: SceneWarmUp,
    pub completion: SceneCompletion,
    /// Сколько кадров потеряла камера; у старой серии — «не считалось».
    pub camera_lost_frames: CameraLostFrames,
    /// `None` — связи с журналом нет и быть не могло (серия, сцена без итога).
    pub journal: Option<JournalLink>,
    pub config: Vec<ConfigFile>,
    /// Описания камер целиком, по одному на камеру. Пусто у серии и у сцены без итога.
    pub cameras: Vec<CameraDescriptionFile>,
}

/// Какой кадр нужен.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameQuery {
    /// По номеру в потоке сцены.
    Index(FrameIndex),
    /// По номеру кадра камеры — им кадр назван в журнале (`seq`).
    Sequence(FrameSequence),
    /// Снятый ровно в этот момент.
    At(SensorTimestamp),
    /// Последний, снятый не позже этого момента. На смене объектива метки камер могут чуть перекрыться: тогда
    /// это кадр новой камеры, даже если у старой есть кадр с чуть более поздней меткой.
    LatestAtOrBefore(SensorTimestamp),
}

/// Читатель сцены.
#[derive(Debug)]
pub struct SceneReader {
    directory: PathBuf,
    facts: SceneFacts,
    tables: Arc<SceneTables>,
    /// Итоговый манифест; `None` — итога нет (серия версии 1, оборванная сцена).
    closed_manifest: Option<SceneManifest>,
    warnings: Vec<SceneWarning>,
    /// По одному загруженному сегменту на поток: соседние кадры читаются без повторного разбора индекса.
    loaded: BTreeMap<SceneStream, (usize, Arc<LoadedSegment>)>,
    /// Датчики сцены: номер в списке — [`super::SensorStreamId`] читателя.
    sensors: Vec<SensorEntry>,
    /// `None` — дорожки звука у такой записи не бывает или её не успели завести.
    audio: Option<SceneAudio>,
}

impl SceneReader {
    /// Открывает каталог сцены или серии.
    pub fn open(directory: &Path) -> Result<Self, SceneReadError> {
        let manifest = read_manifest_text(directory)?;
        match manifest.version {
            FORMAT_VERSION => Self::from_series(directory),
            SCENE_FORMAT_VERSION => {
                let manifest = unseal(&manifest.text)
                    .map_err(|error| SceneReadError::unseal(ScenePlace::whole(MANIFEST_FILE_NAME), &error))?;
                Self::from_manifest(directory, manifest)
            }
            found => Err(SceneReadError::UnsupportedVersion { found }),
        }
    }

    fn from_series(directory: &Path) -> Result<Self, SceneReadError> {
        let series = open_series(directory)?;
        let gyro = LineFile::open(directory, GYRO_FILE_NAME)?;
        let mut warnings = series.warnings;
        let is_abandoned = series.facts.completion == SceneCompletion::AbandonedWithoutOutcome;
        let gyro = drop_unfinished_line(gyro, is_abandoned, &mut warnings)?;
        Ok(Self {
            directory: directory.to_owned(),
            facts: series.facts,
            tables: Arc::new(SceneTables {
                directory: directory.to_owned(),
                streams: vec![series.stream],
                is_recovered: false,
            }),
            closed_manifest: None,
            warnings,
            loaded: BTreeMap::new(),
            sensors: vec![SensorEntry {
                info: SceneSensor {
                    file: GYRO_FILE_NAME.to_owned(),
                    kind: SensorKind::Gyroscope,
                    description: None,
                    summary: None,
                },
                source: SensorSource::Present(SensorFile::new(gyro, SensorLineFormat::BareSample)),
            }],
            audio: None,
        })
    }

    fn from_manifest(directory: &Path, manifest: SceneManifest) -> Result<Self, SceneReadError> {
        let is_abandoned = manifest.outcome == SceneOutcome::InProgress;
        let mut warnings = Vec::new();
        let streams = if is_abandoned {
            let recovered = recover_streams(directory)?;
            warnings.extend(recovered.warnings);
            recovered.streams
        } else {
            stream_tables(&manifest.segments)?
        };
        let sensors = open_sensors(directory, &manifest, is_abandoned, &mut warnings)?;
        let audio = SceneAudio::open(
            directory,
            open_line_file(directory, AUDIO_INDEX_FILE_NAME, is_abandoned, &mut warnings)?,
        )?;
        if audio.as_ref().is_some_and(SceneAudio::has_lost_its_bytes) {
            warnings.push(SceneWarning::FileMissing {
                file: AUDIO_BYTES_FILE_NAME.to_owned(),
            });
        }
        let camera_lost_frames = streams
            .iter()
            .flat_map(|table| &table.segments)
            .map(|entry| entry.facts.camera_lost_frames)
            .sum();
        let mut facts = facts_of(&manifest, camera_lost_frames);
        if is_abandoned {
            facts.cameras = cameras_by_file_name(directory)?;
            facts.config = config_files_by_name(directory)?;
        }
        Ok(Self {
            directory: directory.to_owned(),
            facts,
            tables: Arc::new(SceneTables {
                directory: directory.to_owned(),
                streams,
                is_recovered: is_abandoned,
            }),
            closed_manifest: (!is_abandoned).then_some(manifest),
            warnings,
            loaded: BTreeMap::new(),
            sensors,
            audio,
        })
    }

    pub fn facts(&self) -> &SceneFacts {
        &self.facts
    }

    /// Закрыта ли сцена и почему кончилась.
    pub fn completion(&self) -> &SceneCompletion {
        &self.facts.completion
    }

    /// Разгон в начале сцены (FR85): сколько он длился и на каком кадре кончился.
    pub fn warm_up(&self) -> &SceneWarmUp {
        &self.facts.warm_up
    }

    /// Есть ли в сцене часть после разгона. Нет только у закрытой сцены, которая кончилась раньше конца разгона;
    /// у серии версии 1, сцены без итога и сцены, чей конец разгона неизвестен, разгон не отбрасывает ничего.
    pub fn has_useful_part(&self) -> bool {
        self.facts.warm_up.has_useful_part()
    }

    /// Счётчики сцены из итогового манифеста (записано, потери камеры, объём файлов кадров, упоры пула приёмника
    /// кадров — `reader_pool_exhaustions`). У оборванной сцены и серии версии 1 итога нет: [`ClosingCounters::NotRecorded`].
    pub fn counters(&self) -> ClosingCounters {
        self.closed_manifest
            .as_ref()
            .map_or(ClosingCounters::NotRecorded, |manifest| {
                ClosingCounters::Recorded(manifest.counters)
            })
    }

    /// Опись памяти алгоритмов перед первым кадром.
    pub fn memory(&self) -> &SceneMemory {
        &self.facts.memory
    }

    pub fn warnings(&self) -> &[SceneWarning] {
        &self.warnings
    }

    // --- Кадры ---------------------------------------------------------------------------------------

    /// Потоки сцены: сначала основной.
    pub fn streams(&self) -> Vec<SceneStream> {
        self.tables.streams.iter().map(|table| table.stream).collect()
    }

    /// Сколько кадров в потоке.
    pub fn frame_count(&self, stream: SceneStream) -> Result<u64, SceneReadError> {
        Ok(self.tables.stream(stream)?.frames())
    }

    /// Сегменты потока по порядку.
    pub fn segments(&self, stream: SceneStream) -> Result<Vec<&SegmentFacts>, SceneReadError> {
        let table = self.tables.stream(stream)?;
        Ok(table.segments.iter().map(|entry| &entry.facts).collect())
    }

    /// Кадр по номеру: паспорт сразу, байты — через [`SceneFrame::bytes`].
    pub fn frame(&mut self, stream: SceneStream, index: FrameIndex) -> Result<SceneFrame, SceneReadError> {
        let table = self.tables.stream(stream)?;
        let out_of_range = SceneReadError::FrameOutOfRange {
            stream,
            requested: index,
            written: table.frames(),
        };
        // Пустые сегменты (остановка сразу после границы) стоят на том же номере, что и следующий за ними.
        let position = table
            .segments
            .partition_point(|entry| entry.facts.end_frame() <= index.0);
        if position == table.segments.len() {
            return Err(out_of_range);
        }
        let segment = self.segment(stream, position)?;
        let within = index.0 - segment.facts.first_frame.0;
        usize::try_from(within)
            .ok()
            .and_then(|within| segment.frame(within))
            .ok_or(out_of_range)
    }

    /// Номер кадра, отвечающего запросу; `None` — такого кадра в потоке нет.
    pub fn find_frame(&mut self, stream: SceneStream, query: FrameQuery) -> Result<Option<FrameIndex>, SceneReadError> {
        let table = self.tables.stream(stream)?;
        if let FrameQuery::Index(index) = query {
            return Ok((index.0 < table.frames()).then_some(index));
        }
        // С конца: на смене объектива метки двух камер могут чуть перекрыться, и тогда верна поздняя камера.
        let candidates: Vec<usize> = table
            .segments
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, entry)| entry.facts.span.is_some_and(|span| span_may_hold(&span, query)))
            .map(|(position, _)| position)
            .collect();
        for position in candidates {
            let segment = self.segment(stream, position)?;
            if let Some(within) = find_line(&segment.lines, query) {
                return Ok(Some(segment.lines[within].index));
            }
        }
        Ok(None)
    }

    /// Лента одного потока: кадры, смены потока и дыры по порядку.
    pub fn stream_timeline(&self, stream: SceneStream) -> Result<StreamTimeline, SceneReadError> {
        let position = self
            .tables
            .streams
            .iter()
            .position(|table| table.stream == stream)
            .ok_or(SceneReadError::StreamAbsent { stream })?;
        Ok(StreamTimeline::new(Arc::clone(&self.tables), position))
    }

    /// Лента всей сцены: потоки слиты по метке сенсора.
    pub fn timeline(&self) -> SceneTimeline {
        SceneTimeline::new(&self.tables)
    }

    /// Загруженный сегмент потока; прошлый загруженный сегмент этого потока отпускается.
    fn segment(&mut self, stream: SceneStream, position: usize) -> Result<Arc<LoadedSegment>, SceneReadError> {
        if let Some((loaded_position, segment)) = self.loaded.get(&stream)
            && *loaded_position == position
        {
            return Ok(Arc::clone(segment));
        }
        let segment = self.tables.load_segment(self.tables.stream(stream)?, position)?;
        self.loaded.insert(stream, (position, Arc::clone(&segment)));
        Ok(segment)
    }

    // --- Датчики и звук: см. `sensors`; звук ниже -------------------------------------------------

    /// Звуковая дорожка; `None` — у сцены её нет (серия версии 1).
    pub fn audio(&self) -> Option<&SceneAudio> {
        self.audio.as_ref()
    }

    // --- Прочие файлы --------------------------------------------------------------------------------

    /// Сохранённая часть конфигурации, сверенная с печатью манифеста; `None` — её в сцене нет.
    ///
    /// Только для закрытой сцены. У сцены, оборванной сбоем, печатей нет, и если часть на диске лежит, это
    /// [`SceneReadError::NotSealed`], а не молча принятые байты: такие части читает [`Self::config_text`], который
    /// говорит, проверена ли сумма.
    pub fn config(&self, part: &ConfigPart) -> Result<Option<Vec<u8>>, SceneReadError> {
        let Some(text) = self.config_text(part)? else {
            return Ok(None);
        };
        match text.check {
            SealCheck::Verified => Ok(Some(text.bytes)),
            SealCheck::NotSealedSceneUnclosed => Err(SceneReadError::NotSealed {
                place: ScenePlace::whole(config_file_name(part)),
            }),
        }
    }

    /// Сохранённая часть конфигурации и ответ, проверена ли её сумма; `None` — части в сцене нет.
    ///
    /// Закрытая сцена: сумма сверяется с печатью, испорченный файл — ошибка, ответ всегда
    /// [`SealCheck::Verified`]. Оборванная сцена: части находятся по именам файлов, байты читаются как лежат
    /// и помечены [`SealCheck::NotSealedSceneUnclosed`] — вызывающий обязан это учесть (E81).
    pub fn config_text(&self, part: &ConfigPart) -> Result<Option<ConfigText>, SceneReadError> {
        let Some(stored) = self.facts.config.iter().find(|stored| &stored.part == part) else {
            return Ok(None);
        };
        if self.closed_manifest.is_some() {
            let path = self.checked_file(&stored.file_name)?;
            let bytes = std::fs::read(path)
                .map_err(|source| SceneReadError::io(ScenePlace::whole(&stored.file_name), source))?;
            Ok(Some(ConfigText {
                bytes,
                check: SealCheck::Verified,
            }))
        } else {
            let bytes = read_unsealed(&self.directory, &stored.file_name)?;
            Ok(Some(ConfigText {
                bytes,
                check: SealCheck::NotSealedSceneUnclosed,
            }))
        }
    }

    /// Описание камеры целиком (E97), как его отдала платформа; `None` — для этой камеры описания нет. Сумма
    /// проверяется при чтении у закрытой сцены; у оборванной файл читается как лежит, и об этом молчит только эта
    /// сигнатура: кому важно знать, проверено ли, берёт [`Self::camera_description_text`].
    pub fn camera_description(&self, camera: &str) -> Result<Option<Vec<u8>>, SceneReadError> {
        Ok(self.camera_description_text(camera)?.map(|text| text.bytes))
    }

    /// Описание камеры и ответ, проверена ли его сумма; `None` — для этой камеры описания нет.
    ///
    /// Закрытая сцена: сумма сверяется с печатью, испорченный файл — ошибка, ответ [`SealCheck::Verified`].
    /// Оборванная сцена: файл найден по имени и прочитан как лежит, ответ [`SealCheck::NotSealedSceneUnclosed`].
    pub fn camera_description_text(&self, camera: &str) -> Result<Option<CameraDescriptionText>, SceneReadError> {
        let Some(stored) = self
            .facts
            .cameras
            .iter()
            .find(|stored| stored.camera.as_str() == camera)
        else {
            return Ok(None);
        };
        let (path, check) = if self.closed_manifest.is_some() {
            (self.checked_file(&stored.file)?, SealCheck::Verified)
        } else {
            (self.directory.join(&stored.file), SealCheck::NotSealedSceneUnclosed)
        };
        let bytes =
            std::fs::read(path).map_err(|source| SceneReadError::io(ScenePlace::whole(&stored.file), source))?;
        Ok(Some(CameraDescriptionText { bytes, check }))
    }

    /// Путь к журналу сцены; сумма проверяется здесь же. `None` — журнала при сцене нет.
    pub fn journal_path(&self) -> Result<Option<PathBuf>, SceneReadError> {
        match &self.facts.journal {
            Some(JournalLink::Linked { file }) => self.checked_file(&file.name).map(Some),
            Some(JournalLink::Missing { .. }) | None => Ok(None),
        }
    }

    /// Журнал сцены и ответ, проверена ли его сумма; `None` — журнала при сцене нет.
    ///
    /// Закрытая сцена: путь и печать из манифеста, сумма сверяется ([`SealCheck::Verified`]), испорченный журнал —
    /// ошибка, как у [`Self::journal_path`]. Оборванная сцена: связи с журналом в манифесте нет, журнал ищется в
    /// каталоге сцены по правилу формата (см. `FORMAT.md`), ответ [`SealCheck::NotSealedSceneUnclosed`]. Серия
    /// версии 1 журнала не имеет.
    pub fn journal_file(&self) -> Result<Option<JournalFile>, SceneReadError> {
        if self.closed_manifest.is_some() {
            return Ok(self.journal_path()?.map(|path| JournalFile {
                path,
                check: SealCheck::Verified,
            }));
        }
        if self.facts.format_version != SCENE_FORMAT_VERSION {
            return Ok(None);
        }
        Ok(
            find_unsealed_journal(&self.directory, &self.facts.scene_id)?.map(|path| JournalFile {
                path,
                check: SealCheck::NotSealedSceneUnclosed,
            }),
        )
    }

    /// Итоговый манифест закрытой сцены.
    pub(super) fn closed_manifest(&self) -> Option<&SceneManifest> {
        self.closed_manifest.as_ref()
    }

    pub(super) fn tables(&self) -> &SceneTables {
        &self.tables
    }

    /// Проверяет печать файла и отдаёт путь к нему.
    fn checked_file(&self, name: &str) -> Result<PathBuf, SceneReadError> {
        let seal = self
            .closed_manifest
            .iter()
            .flat_map(|manifest| &manifest.files)
            .find(|seal| seal.name == name)
            .ok_or_else(|| SceneReadError::FileAbsent { name: name.to_owned() })?;
        check_file_seal(&self.directory, seal)?;
        Ok(self.directory.join(name))
    }
}

/// Может ли кадр, отвечающий запросу, лежать в сегменте с такими краями.
fn span_may_hold(span: &FrameSpan, query: FrameQuery) -> bool {
    match query {
        FrameQuery::Index(_) => false,
        FrameQuery::Sequence(sequence) => span.first_sequence <= sequence && sequence <= span.last_sequence,
        FrameQuery::At(time) => span.first_timestamp <= time && time <= span.last_timestamp,
        FrameQuery::LatestAtOrBefore(time) => span.first_timestamp <= time,
    }
}

/// Место кадра среди строк одного сегмента: номера и метки внутри сегмента растут.
fn find_line(lines: &[SceneFrameLine], query: FrameQuery) -> Option<usize> {
    match query {
        FrameQuery::Index(_) => None,
        FrameQuery::Sequence(sequence) => lines.binary_search_by_key(&sequence, |line| line.sequence).ok(),
        FrameQuery::At(time) => lines.binary_search_by_key(&time, |line| line.sensor_timestamp).ok(),
        FrameQuery::LatestAtOrBefore(time) => lines
            .partition_point(|line| line.sensor_timestamp <= time)
            .checked_sub(1),
    }
}

/// Сверяет длину и сумму файла с печатью из манифеста.
pub(super) fn check_file_seal(directory: &Path, seal: &FileSeal) -> Result<(), SceneReadError> {
    let place = ScenePlace::whole(&seal.name);
    if !is_plain_file_name(&seal.name) {
        return Err(SceneReadError::Inconsistent {
            place,
            message: "имя файла ведёт за пределы каталога сцены".to_owned(),
        });
    }
    let actual = seal_file(directory, &seal.name).map_err(|source| match source.kind() {
        std::io::ErrorKind::NotFound => SceneReadError::FileAbsent {
            name: seal.name.clone(),
        },
        _ => SceneReadError::io(place.clone(), source),
    })?;
    if &actual == seal {
        Ok(())
    } else {
        Err(SceneReadError::Damaged {
            place,
            message: format!(
                "{} Б с суммой {}, а записано {} Б с суммой {}",
                actual.bytes, actual.crc32c, seal.bytes, seal.crc32c
            ),
        })
    }
}

fn facts_of(manifest: &SceneManifest, camera_lost_frames: u64) -> SceneFacts {
    let completion = match &manifest.outcome {
        SceneOutcome::InProgress => SceneCompletion::AbandonedWithoutOutcome,
        SceneOutcome::Ended { ending } => SceneCompletion::Ended { ending: ending.clone() },
    };
    SceneFacts {
        format_version: manifest.version,
        scene_id: manifest.scene_id.to_string(),
        origin: manifest.origin.clone(),
        environment: manifest.environment.clone(),
        build_revision: manifest.build_revision.clone(),
        started: manifest.started,
        start_facts: manifest.start_facts.clone(),
        end_facts: manifest.end_facts.clone(),
        limits: Some(manifest.limits),
        memory: if manifest_has_no_outcome(manifest) {
            SceneMemory::NotRecorded
        } else {
            manifest.memory.clone()
        },
        warm_up: warm_up_of(manifest),
        cameras: manifest.cameras.clone(),
        journal: (completion != SceneCompletion::AbandonedWithoutOutcome).then(|| manifest.journal.clone()),
        completion,
        camera_lost_frames: CameraLostFrames::Counted(camera_lost_frames),
        config: manifest.config.clone(),
    }
}

fn manifest_has_no_outcome(manifest: &SceneManifest) -> bool {
    manifest.outcome == SceneOutcome::InProgress
}

/// Разгон по манифесту. В начальном манифесте оборванной сцены конец разгона — заглушка «не кончился»: правды о
/// нём в нём нет, поэтому читатель говорит «неизвестно», а не «не достигнут».
fn warm_up_of(manifest: &SceneManifest) -> SceneWarmUp {
    if manifest_has_no_outcome(manifest) {
        SceneWarmUp::EndUnknown {
            duration_nanos: manifest.warm_up.duration_nanos,
        }
    } else {
        SceneWarmUp::Recorded(WarmUpRecord { ..manifest.warm_up })
    }
}

/// Раскладывает сегменты манифеста по потокам и сверяет, что они идут подряд.
fn stream_tables(segments: &[SegmentFacts]) -> Result<Vec<StreamTable>, SceneReadError> {
    let mut by_stream: BTreeMap<SceneStream, Vec<SegmentEntry>> = BTreeMap::new();
    for facts in segments {
        let entries = by_stream.entry(facts.segment.stream).or_default();
        let expected_first = entries.last().map_or(0, |entry| entry.facts.end_frame());
        let is_next = facts.segment.number as usize == entries.len() && facts.first_frame.0 == expected_first;
        if !is_next {
            return Err(SceneReadError::Inconsistent {
                place: ScenePlace::whole(MANIFEST_FILE_NAME),
                message: format!("сегмент {} стоит не по порядку", facts.segment),
            });
        }
        entries.push(SegmentEntry {
            facts: facts.clone(),
            preloaded: None,
        });
    }
    Ok(by_stream
        .into_iter()
        .map(|(stream, entries)| StreamTable::new(stream, entries))
        .collect())
}

/// Открывает построчный файл сцены. Без файла сцена всё равно открывается: её кадры целы. У сцены без итога
/// его могли не успеть завести, у закрытой он был — и пропажа становится предупреждением.
fn open_line_file(
    directory: &Path,
    name: &str,
    is_abandoned: bool,
    warnings: &mut Vec<SceneWarning>,
) -> Result<OptionalFile, SceneReadError> {
    match LineFile::open(directory, name) {
        Ok(file) => drop_unfinished_line(file, is_abandoned, warnings).map(OptionalFile::Present),
        Err(error) if !error.is_file_not_found() => Err(error),
        Err(_) if is_abandoned => Ok(OptionalFile::NotCreated),
        Err(_) => {
            warnings.push(SceneWarning::FileMissing { file: name.to_owned() });
            Ok(OptionalFile::Missing)
        }
    }
}

/// У оборванной записи процесс могли убить посреди строки: такая строка отбрасывается с предупреждением.
fn drop_unfinished_line(
    mut file: LineFile,
    is_abandoned: bool,
    warnings: &mut Vec<SceneWarning>,
) -> Result<LineFile, SceneReadError> {
    if is_abandoned {
        let dropped = file.drop_unfinished_line()?;
        if dropped > 0 {
            warnings.push(SceneWarning::UnfinishedLineDropped {
                file: file.name().to_owned(),
                bytes: dropped,
            });
        }
    }
    Ok(file)
}
