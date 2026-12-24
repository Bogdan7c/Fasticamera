//! Конец выгрузки: кандидатам назначаются номера материала по двум журналам прогона, нужные превращаются в файлы,
//! лишние удаляются, про каждый не выгруженный кадр называется причина.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use render_loop::vulkan_backend::SumPixelFormat;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use video_contract::VideoColorProfile;

use super::picture::{FrameColor, to_rgb16_be};
use super::request::{ExportFormat, ExportSelection};
use super::spool::{PENDING_DIR, SpooledPicture};
use super::{ExportError, listed};
use crate::host::REPLAY_JOURNAL_NAME;
use crate::png_io::{Rgb16Image, write_png16};
use crate::stepped::preparation::RUN_JOURNAL_FILE_NAME;

/// Список выгруженных кадров в папке выгрузки.
const INDEX_FILE_NAME: &str = "frames.jsonl";

pub(super) struct FinalizeInput<'run> {
    pub run_dir: &'run Path,
    pub directory: &'run Path,
    pub selection: &'run ExportSelection,
    pub format: ExportFormat,
    pub first_scene_ns: i64,
    pub png_threads: usize,
    pub pictures: Vec<SpooledPicture>,
}

/// Почему кадра нет среди выгруженных.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingReason {
    /// Кадр вне отрезка, который прогон успел сыграть.
    NotPlayed,
    /// Кадр не дошёл до приложения: не прочитался или потерян.
    NotDelivered,
    /// Кадр не отдан кодеру: разгон цепочки, запись не шла или подача его пропустила.
    NotGivenToEncoder,
    /// Кодер был занят и кадр не принял.
    EncoderRefused,
    /// Кодер кадр получил, а картинку выгрузка не поймала (отстала больше окна `picture_lag_frames` или не
    /// скопировалась).
    PictureNotCaught,
}

/// Не выгруженный кадр.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingFrame {
    /// Номер кадра материала.
    pub frame: u64,
    /// Причина.
    pub reason: MissingReason,
}

/// Итог выгрузки в `summary.json`.
#[derive(Debug, Clone, Serialize)]
pub struct ExportReport {
    /// Папка с файлами и `frames.jsonl`.
    pub directory: PathBuf,
    /// Сколько кадров просили поимённо; `null` — просили всё, что ушло в кодер.
    pub requested: Option<u64>,
    /// Сколько кадров выгружено.
    pub exported: u64,
    /// Кого нет и почему. При «всё» — сыгранные кадры, не попавшие в кодер.
    pub missing: Vec<MissingFrame>,
    /// Сколько настоящих секунд заняла сборка файлов после прогона.
    pub finalize_s: f64,
}

impl ExportReport {
    /// Выполнена ли просьба: названные кадры выгружены все, а при «всё» — хоть один.
    pub fn is_complete(&self) -> bool {
        match self.requested {
            Some(_) => self.missing.is_empty(),
            None => self.exported > 0,
        }
    }
}

/// Кадр материала по `replay.jsonl`.
#[derive(Debug, Clone, Copy)]
struct Delivered {
    index: u64,
    scene_ns: i64,
}

#[derive(Deserialize)]
struct ReplayLine {
    kind: String,
}

#[derive(Deserialize)]
struct ReplayFrame {
    role: String,
    index: u64,
    scene_ns: i64,
    pc_ns: Option<i64>,
    outcome: String,
    repeat: Option<u64>,
}

#[derive(Deserialize)]
struct JournalHead {
    k: String,
}

#[derive(Deserialize)]
struct SettingsStateLine {
    t: i64,
    settings: SettingsTree,
}

#[derive(Deserialize)]
struct SettingsTree {
    video: SettingsVideo,
}

#[derive(Deserialize)]
struct SettingsVideo {
    color: VideoColorProfile,
}

#[derive(Deserialize)]
struct SettingsChangeLine {
    t: i64,
    changes: Vec<SettingChange>,
}

#[derive(Deserialize)]
struct SettingChange {
    path: String,
    value: serde_json::Value,
}

#[derive(Deserialize)]
struct HeaderLine {
    video: Option<HeaderVideo>,
}

#[derive(Deserialize)]
struct HeaderVideo {
    dynamic_range: VideoColorProfile,
}

#[derive(Deserialize)]
struct ScreenColorLine {
    seq: u64,
    color_space: String,
}

#[derive(Deserialize)]
struct SubmitLine {
    seq: Option<u64>,
    sensor_ns: Option<i64>,
    pts_ns: i64,
    kind: String,
    outcome: String,
}

/// Что взято из журнала приложения.
#[derive(Default)]
struct RunJournalFacts {
    /// Профиль из заголовка файла: есть, когда журнал начат вместе с записью.
    header_profile: Option<VideoColorProfile>,
    /// Настройка `video.color` с момента по часам прогона: когда заголовок записи профиля не несёт.
    setting_profiles: BTreeMap<i64, VideoColorProfile>,
    /// Пространство экрана с номера кадра камеры.
    screen: BTreeMap<u64, String>,
    /// Живой кадр, принятый кодером: (seq, pts) → метка сенсора.
    queued: HashMap<(u64, i64), i64>,
    /// Метки сенсора кадров, которые кодер не принял.
    refused: BTreeSet<i64>,
}

/// Читает файл построчно; нет файла — нет строк (журнал, в который ни разу не писали, не создаётся).
fn each_line(path: &Path, mut read: impl FnMut(&str) -> Result<(), serde_json::Error>) -> Result<(), ExportError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(ExportError::File {
                path: path.to_owned(),
                source,
            });
        }
    };
    for (number, line) in BufReader::new(file).lines().enumerate() {
        let line = line.map_err(|source| ExportError::File {
            path: path.to_owned(),
            source,
        })?;
        read(&line).map_err(|error| ExportError::Journal {
            path: path.to_owned(),
            line: number + 1,
            reason: error.to_string(),
        })?;
    }
    Ok(())
}

fn parse<T: DeserializeOwned>(line: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(line)
}

/// Кадры материала, дошедшие и не дошедшие до приложения: метка сенсора → кадр; номера не дошедших.
fn read_replay(path: &Path) -> Result<(HashMap<i64, Delivered>, BTreeSet<u64>), ExportError> {
    let mut delivered = HashMap::new();
    let mut failed = BTreeSet::new();
    each_line(path, |line| {
        if parse::<ReplayLine>(line)?.kind != "frame" {
            return Ok(());
        }
        let frame: ReplayFrame = parse(line)?;
        // Повторы — стоп-кадр подготовки и паузы, а не новые кадры материала.
        if frame.role != "primary" || frame.repeat.is_some() {
            return Ok(());
        }
        match frame.pc_ns {
            Some(pc_ns) if frame.outcome == "delivered" => {
                delivered.insert(
                    pc_ns,
                    Delivered {
                        index: frame.index,
                        scene_ns: frame.scene_ns,
                    },
                );
            }
            _ => {
                failed.insert(frame.index);
            }
        }
        Ok(())
    })?;
    Ok((delivered, failed))
}

fn read_run_journal(path: &Path) -> Result<RunJournalFacts, ExportError> {
    let mut facts = RunJournalFacts::default();
    each_line(path, |line| {
        match parse::<JournalHead>(line)?.k.as_str() {
            "header" => {
                facts.header_profile = parse::<HeaderLine>(line)?.video.map(|video| video.dynamic_range);
            }
            "settings_state" => {
                let state: SettingsStateLine = parse(line)?;
                facts.setting_profiles.insert(state.t, state.settings.video.color);
            }
            "settings_change" => {
                let change: SettingsChangeLine = parse(line)?;
                for leaf in change.changes {
                    if leaf.path == "video.color" {
                        facts
                            .setting_profiles
                            .insert(change.t, serde_json::from_value(leaf.value)?);
                    }
                }
            }
            "screen_color" => {
                let color: ScreenColorLine = parse(line)?;
                facts.screen.insert(color.seq, color.color_space);
            }
            "encoder_submit" => {
                let submit: SubmitLine = parse(line)?;
                let Some(sensor_ns) = submit.sensor_ns else {
                    return Ok(());
                };
                match (submit.seq, submit.kind.as_str(), submit.outcome.as_str()) {
                    (Some(seq), "live", "queued") => {
                        facts.queued.insert((seq, submit.pts_ns), sensor_ns);
                    }
                    (_, "live", _) => {
                        facts.refused.insert(sensor_ns);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(facts)
}

/// Картинка, которой назначен номер материала.
struct Export {
    frame: Delivered,
    picture: SpooledPicture,
    color: FrameColor,
}

/// Строка `frames.jsonl`.
#[derive(Serialize)]
struct IndexLine<'export> {
    frame: u64,
    seq: u64,
    pts_ns: i64,
    scene_ns: i64,
    time_s: f64,
    width: u32,
    height: u32,
    format: String,
    color: &'export FrameColor,
    crc32c: u32,
    png: Option<String>,
    raw: Option<String>,
}

pub(super) fn finalize(input: FinalizeInput<'_>) -> Result<ExportReport, ExportError> {
    let started = Instant::now();
    let (delivered, failed) = read_replay(&input.run_dir.join(REPLAY_JOURNAL_NAME))?;
    let journal = read_run_journal(&input.run_dir.join(RUN_JOURNAL_FILE_NAME))?;

    let mut exports: BTreeMap<u64, Export> = BTreeMap::new();
    for picture in input.pictures {
        // Дубли и придержанные кадры перехода в `queued` не попадают и отсеиваются здесь.
        let Some(&sensor_ns) = journal.queued.get(&(picture.seq, picture.pts_ns)) else {
            continue;
        };
        let Some(&frame) = delivered.get(&sensor_ns) else {
            continue;
        };
        if !input.selection.wants(frame.index) {
            continue;
        }
        let color = color_of(&journal, &picture, sensor_ns)?;
        exports.entry(frame.index).or_insert(Export { frame, picture, color });
    }

    let missing = missing_frames(input.selection, &exports, &delivered, &failed, &journal);
    write_files(input.directory, input.format, input.png_threads, &exports)?;
    write_index(input.directory, input.format, input.first_scene_ns, &exports)?;
    let pending = input.directory.join(PENDING_DIR);
    std::fs::remove_dir_all(&pending).map_err(|source| ExportError::File { path: pending, source })?;
    Ok(ExportReport {
        directory: input.directory.to_owned(),
        requested: listed(input.selection).map(|frames| frames.len() as u64),
        exported: exports.len() as u64,
        missing,
        finalize_s: started.elapsed().as_secs_f64(),
    })
}

/// Цвет картинки. 8 бит кодеру отдаёт только SDR Rec.709 — это видно по самому формату, и откат HDR на SDR
/// (камера не умеет) не обманет. Для 10 бит профиль берётся из заголовка записи, а без него — из настроек.
fn color_of(journal: &RunJournalFacts, picture: &SpooledPicture, sensor_ns: i64) -> Result<FrameColor, ExportError> {
    let seq = picture.seq;
    let profile = match picture.format {
        SumPixelFormat::Rgba8 | SumPixelFormat::Bgra8 => VideoColorProfile::Sdr8Rec709,
        _ => journal
            .header_profile
            .or_else(|| {
                let settings = &journal.setting_profiles;
                settings
                    .range(..=sensor_ns)
                    .next_back()
                    .or_else(|| settings.first_key_value())
                    .map(|(_, &profile)| profile)
            })
            .filter(|profile| profile.requires_10_bit())
            .ok_or(ExportError::NoColor {
                seq,
                what: "10-битная картинка, а 10-битного профиля записи журнал не называет",
            })?,
    };
    let screen = journal
        .screen
        .range(..=seq)
        .next_back()
        .map(|(_, space)| space.as_str());
    FrameColor::of(profile, screen).ok_or(ExportError::NoColor {
        seq,
        what: "нет знакомого пространства экрана",
    })
}

fn missing_frames(
    selection: &ExportSelection,
    exports: &BTreeMap<u64, Export>,
    delivered: &HashMap<i64, Delivered>,
    failed: &BTreeSet<u64>,
    journal: &RunJournalFacts,
) -> Vec<MissingFrame> {
    let sensors: BTreeMap<u64, i64> = delivered.iter().map(|(sensor, frame)| (frame.index, *sensor)).collect();
    let queued: BTreeSet<i64> = journal.queued.values().copied().collect();
    let played = sensors.keys().chain(failed.iter()).copied().collect::<BTreeSet<_>>();
    let wanted = listed(selection).unwrap_or(&played);
    wanted
        .iter()
        .filter(|frame| !exports.contains_key(frame))
        .map(|&frame| {
            let reason = match sensors.get(&frame) {
                None if failed.contains(&frame) => MissingReason::NotDelivered,
                None => MissingReason::NotPlayed,
                Some(sensor) if queued.contains(sensor) => MissingReason::PictureNotCaught,
                Some(sensor) if journal.refused.contains(sensor) => MissingReason::EncoderRefused,
                Some(_) => MissingReason::NotGivenToEncoder,
            };
            MissingFrame { frame, reason }
        })
        .collect()
}

fn file_name(frame: u64, extension: &str) -> String {
    format!("{frame:06}.{extension}")
}

/// Раскладывает файлы кадров в несколько потоков: сжатие PNG кадра 4K — заметная работа, а картинки независимы.
/// В памяти одновременно не больше одной картинки на поток.
fn write_files(
    directory: &Path,
    format: ExportFormat,
    threads: usize,
    exports: &BTreeMap<u64, Export>,
) -> Result<(), ExportError> {
    let jobs: Vec<&Export> = exports.values().collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|worker| {
                let jobs = &jobs;
                scope.spawn(move || {
                    jobs.iter()
                        .skip(worker)
                        .step_by(threads)
                        .try_for_each(|export| write_one(directory, format, export))
                })
            })
            .collect();
        workers.into_iter().try_for_each(|worker| {
            worker
                .join()
                .map_err(|_| ExportError::Spool("поток сжатия упал".to_owned()))?
        })
    })
}

fn write_one(directory: &Path, format: ExportFormat, export: &Export) -> Result<(), ExportError> {
    let picture = &export.picture;
    let failed = |source| ExportError::File {
        path: picture.path.clone(),
        source,
    };
    if format.writes_png() {
        let bytes = std::fs::read(&picture.path).map_err(failed)?;
        let rgb = to_rgb16_be(picture.format, &bytes)
            .ok_or_else(|| ExportError::Spool(format!("формат {:?} в PNG не переводится", picture.format)))?;
        write_png16(
            &directory.join(file_name(export.frame.index, "png")),
            &Rgb16Image {
                width: picture.width,
                height: picture.height,
                rgb16_be: &rgb,
                cicp: export.color.cicp(),
            },
        )?;
    }
    if format.writes_raw() {
        let raw = directory.join(file_name(export.frame.index, "raw"));
        std::fs::rename(&picture.path, raw).map_err(failed)?;
    }
    Ok(())
}

fn write_index(
    directory: &Path,
    format: ExportFormat,
    first_scene_ns: i64,
    exports: &BTreeMap<u64, Export>,
) -> Result<(), ExportError> {
    let path = directory.join(INDEX_FILE_NAME);
    let write = || -> std::io::Result<()> {
        let mut file = BufWriter::new(File::create_new(&path)?);
        for (&frame, export) in exports {
            let picture = &export.picture;
            #[expect(clippy::cast_precision_loss, reason = "секунды сцены: точность f64 с запасом")]
            let time_s = (export.frame.scene_ns - first_scene_ns) as f64 / 1e9;
            let line = IndexLine {
                frame,
                seq: picture.seq,
                pts_ns: picture.pts_ns,
                scene_ns: export.frame.scene_ns,
                time_s,
                width: picture.width,
                height: picture.height,
                format: format!("{:?}", picture.format),
                color: &export.color,
                crc32c: picture.crc32c,
                png: format.writes_png().then(|| file_name(frame, "png")),
                raw: format.writes_raw().then(|| file_name(frame, "raw")),
            };
            serde_json::to_writer(&mut file, &line)?;
            file.write_all(b"\n")?;
        }
        file.flush()
    };
    write().map_err(|source| ExportError::File {
        path: path.clone(),
        source,
    })
}
