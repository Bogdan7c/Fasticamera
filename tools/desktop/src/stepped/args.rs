//! Разбор команд `play`, `verify` и `compare`. Чистые функции: ни файлов, ни приложения.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use camera_source::stepping::MaterialSegment;
use desktop_platform::stepping::StepPace;
use fasticamera::scene_replay::{LayerSet, RunMode};
use serde_json::Value;

use super::export::request::{ExportFormat, ExportRequest, parse_frame_list, parse_time_list};
use super::interference::{Interference, parse_interference};
use crate::cli::{CliError, RepoDefaults, SceneSelection, take_value};

/// Кто ведёт запись видео в прогоне.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoRecord {
    /// Прогон: от первого кадра отрезка до последнего. Записанные «старт» и «стоп» не повторяются.
    WholeRun,
    /// Человек сцены: запись включают и выключают его записанные действия (или агент).
    AsInScene,
}

/// Что разыгрывать из темпа телефона (E51). Не путать с темпом самого прогона ([`PlayArgs::pace`]): тот на
/// результат не влияет, этот — меняет его.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneTempo {
    /// Ничего («ровно»): очередь ничего не теряет, ответ видеокарты учитывается, как только готов.
    Even,
    /// «Как на телефоне»: из очереди теряются те же кадры, ответы видеокарты опаздывают на те же кадры. Нужна
    /// сцена с записями «время железа».
    Phone,
}

impl PhoneTempo {
    /// Имя значения в командной строке и в отпечатке прогона.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Even => "even",
            Self::Phone => "phone",
        }
    }
}

/// Снимать ли готовые кадры прогона на метках эталонов телефона (FR124).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceFrames {
    /// Не снимать.
    Off,
    /// Те же кадры сцены, что сохранил телефон; в сцене эталонов нет — не снимается ничего.
    LikeScene,
}

/// Какие записанные действия человека повторять.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedActions {
    /// Все.
    All,
    /// Никаких: за человека действует агент.
    Nobody,
    /// Только названные виды.
    Only(BTreeSet<String>),
    /// Все, кроме названных видов.
    Except(BTreeSet<String>),
}

impl RecordedActions {
    /// Повторять ли действие вида `kind`.
    pub fn keeps(&self, kind: &str) -> bool {
        match self {
            Self::All => true,
            Self::Nobody => false,
            Self::Only(kinds) => kinds.contains(kind),
            Self::Except(kinds) => !kinds.contains(kind),
        }
    }
}

/// Настройка, заданная агентом поверх записанной.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingOverride {
    /// Путь настройки через точку, как в журнале (`video.stabilization`).
    pub path: String,
    /// Новое значение.
    pub value: Value,
}

/// Что и как сыграть.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayArgs {
    /// Сцена или виртуальное устройство.
    pub selection: SceneSelection,
    /// Папка сцен; `None` — из конфига инструмента.
    pub scenes_root: Option<PathBuf>,
    /// Папка прогона; `None` — новая в папке данных настольной сборки.
    pub run_dir: Option<PathBuf>,
    /// Основа конфига запуска.
    pub config_path: PathBuf,
    /// Профиль экрана телефона.
    pub screen_profile_path: PathBuf,
    /// Конфиг инструмента.
    pub tool_config_path: PathBuf,
    /// Настройки кодера записи.
    pub recorder_config_path: PathBuf,
    /// Фото или видео.
    pub mode: RunMode,
    /// Кто ведёт запись видео (в фото-режиме записи нет).
    pub record: VideoRecord,
    /// Отрезок.
    pub segment: MaterialSegment,
    /// Темп прогона: на результат не влияет.
    pub pace: StepPace,
    /// Темп телефона: потери очереди и опоздание ответов.
    pub tempo: PhoneTempo,
    /// Настройки поверх записанных.
    pub overrides: Vec<SettingOverride>,
    /// Действия человека.
    pub actions: RecordedActions,
    /// Слои журнала прогона.
    pub layers: LayerSet,
    /// Задержка чтения кадров: помеха, на результат влиять не должна.
    pub read_delay: Duration,
    /// Готовые кадры на метках эталонов телефона.
    pub reference_frames: ReferenceFrames,
    /// Выгрузка кадров без потерь: на результат прогона не влияет и в отпечаток не входит.
    pub export: ExportRequest,
}

impl PlayArgs {
    /// Есть ли в таком прогоне картинка, из которой снимают эталоны: видео без записи всего прогона.
    pub fn can_take_reference_frames(&self) -> bool {
        self.mode == RunMode::Video && self.record == VideoRecord::AsInScene
    }
}

/// Проверка повторяемости.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifyArgs {
    /// Аргументы `play`, которые получат оба прогона (без `--run-dir`).
    pub play: Vec<String>,
    /// Помехи второго прогона.
    pub interference: BTreeSet<Interference>,
    /// Куда сложить оба прогона.
    pub out_dir: Option<PathBuf>,
    /// Конфиг инструмента.
    pub tool_config_path: PathBuf,
}

/// Сравнение готовых прогонов.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareArgs {
    /// Первый прогон.
    pub left: PathBuf,
    /// Второй прогон.
    pub right: PathBuf,
    /// Конфиг инструмента.
    pub tool_config_path: PathBuf,
}

/// Разбирает аргументы `play`.
pub fn parse_play(args: &[String], defaults: &RepoDefaults) -> Result<PlayArgs, CliError> {
    let mut selection = None;
    let mut play = PlayArgs {
        selection: SceneSelection::Scene(PathBuf::new()),
        scenes_root: None,
        run_dir: None,
        config_path: defaults.config_path.clone(),
        screen_profile_path: defaults.screen_profile_path.clone(),
        tool_config_path: defaults.tool_config_path.clone(),
        recorder_config_path: defaults.recorder_config_path.clone(),
        mode: RunMode::Video,
        record: VideoRecord::WholeRun,
        segment: MaterialSegment::Whole,
        pace: StepPace::Unlimited,
        tempo: PhoneTempo::Even,
        overrides: Vec::new(),
        actions: RecordedActions::All,
        // Прогон снимают, чтобы разбирать решения: по умолчанию пишется всё.
        layers: LayerSet::all(),
        read_delay: Duration::ZERO,
        reference_frames: ReferenceFrames::Off,
        export: ExportRequest::Off,
    };
    let mut picks = Vec::new();
    let mut export_format = None;
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        if !flag.starts_with('-') {
            return Err(CliError::UnexpectedPositional(flag.clone()));
        }
        // Флаг без значения бывает только неизвестным: у каждого флага `play` есть значение.
        if !PLAY_FLAGS.contains(&flag.as_str()) {
            return Err(CliError::UnknownArgument(flag.clone()));
        }
        let value = take_value(flag, &mut rest)?;
        let bad = |expected: &'static str| CliError::BadValue {
            flag: flag.clone(),
            value: value.clone(),
            expected,
        };
        match flag.as_str() {
            "--scene" | "--device" => {
                let path = PathBuf::from(value);
                let chosen = if flag == "--scene" {
                    SceneSelection::Scene(path)
                } else {
                    SceneSelection::DeviceFile(path)
                };
                if selection.replace(chosen).is_some() {
                    return Err(CliError::SceneAndDevice);
                }
            }
            "--scenes-root" => play.scenes_root = Some(PathBuf::from(value)),
            "--run-dir" => play.run_dir = Some(PathBuf::from(value)),
            "--config" => play.config_path = PathBuf::from(value),
            "--screen-profile" => play.screen_profile_path = PathBuf::from(value),
            "--recorder-config" => play.recorder_config_path = PathBuf::from(value),
            "--mode" => {
                play.mode = match value.as_str() {
                    "photo" => RunMode::Photo,
                    "video" => RunMode::Video,
                    _ => return Err(bad("photo или video")),
                }
            }
            "--record" => {
                play.record = match value.as_str() {
                    "whole" => VideoRecord::WholeRun,
                    "scene" => VideoRecord::AsInScene,
                    _ => return Err(bad("whole или scene")),
                }
            }
            "--frames" => {
                play.segment = parse_frames(value).ok_or_else(|| bad("номера кадров ПЕРВЫЙ..ПОСЛЕДНИЙ"))?;
            }
            "--time" => {
                play.segment = parse_times(value).ok_or_else(|| bad("секунды от начала сцены ОТ..ДО"))?;
            }
            "--pace" => play.pace = parse_step_pace(value).ok_or_else(|| bad("max, life или число больше нуля"))?,
            "--tempo" => {
                play.tempo = match value.as_str() {
                    "even" => PhoneTempo::Even,
                    "phone" => PhoneTempo::Phone,
                    _ => return Err(bad("even или phone")),
                }
            }
            "--set" => play
                .overrides
                .push(parse_override(value).ok_or_else(|| bad("ПУТЬ=ЗНАЧЕНИЕ_JSON"))?),
            "--actions" => {
                play.actions =
                    parse_actions(value).ok_or_else(|| bad("recorded, none, only=ВИД,ВИД или without=ВИД,ВИД"))?;
            }
            "--layers" => {
                play.layers =
                    parse_layers(value).ok_or_else(|| bad("all, none или известные слои журнала через запятую"))?;
            }
            "--reference-frames" => {
                play.reference_frames = match value.as_str() {
                    "off" => ReferenceFrames::Off,
                    "like-scene" => ReferenceFrames::LikeScene,
                    _ => return Err(bad("off или like-scene")),
                }
            }
            "--export-frames" => {
                picks.extend(parse_frame_list(value).ok_or_else(|| bad("номера кадров: N, ПЕРВЫЙ..ПОСЛЕДНИЙ или all"))?)
            }
            "--export-time" => {
                picks.extend(parse_time_list(value).ok_or_else(|| bad("секунды материала: T или ОТ..ДО"))?)
            }
            "--export-format" => {
                export_format = Some(ExportFormat::parse(value).ok_or_else(|| bad("png, raw или both"))?);
            }
            "--read-delay" => {
                play.read_delay = value
                    .parse()
                    .map(Duration::from_millis)
                    .map_err(|_| bad("целое число миллисекунд"))?;
            }
            other => return Err(CliError::UnknownArgument(other.to_owned())),
        }
    }
    play.selection = selection.ok_or(CliError::NoScene)?;
    // Эталон берётся из картинки видеоцепочки без записи, как во время сцены на телефоне: пишущий прогон ведёт
    // кадр прямо в кодер, и снимать было бы нечего.
    if play.reference_frames == ReferenceFrames::LikeScene && !play.can_take_reference_frames() {
        return Err(CliError::FlagNotApplicable {
            flag: "--reference-frames".to_owned(),
            context: "такому прогону: эталоны снимаются в видео без записи всего прогона (--mode video --record scene)",
        });
    }
    if !picks.is_empty() {
        // Выгружается картинка, отданная кодеру видео: в фото-режиме её нет.
        if play.mode == RunMode::Photo {
            return Err(CliError::FlagNotApplicable {
                flag: "--export-frames/--export-time".to_owned(),
                context: "--mode photo: выгружаются кадры видео, а в фото-режиме кодеру не отдаётся ничего",
            });
        }
        play.export = ExportRequest::Frames {
            picks,
            format: export_format.unwrap_or_default(),
        };
    } else if export_format.is_some() {
        return Err(CliError::FlagNotApplicable {
            flag: "--export-format".to_owned(),
            context: "прогону без выгрузки: назовите кадры (--export-frames или --export-time)",
        });
    }
    Ok(play)
}

/// Флаги `play`; у каждого есть значение.
const PLAY_FLAGS: [&str; 21] = [
    "--export-frames",
    "--export-time",
    "--export-format",
    "--tempo",
    "--reference-frames",
    "--scene",
    "--device",
    "--scenes-root",
    "--run-dir",
    "--config",
    "--screen-profile",
    "--recorder-config",
    "--mode",
    "--record",
    "--frames",
    "--time",
    "--pace",
    "--set",
    "--actions",
    "--layers",
    "--read-delay",
];

/// Разбирает аргументы `verify`: свои флаги забирает, остальные проверяет и отдаёт обоим прогонам.
pub fn parse_verify(args: &[String], defaults: &RepoDefaults) -> Result<VerifyArgs, CliError> {
    let mut verify = VerifyArgs {
        play: Vec::new(),
        interference: BTreeSet::new(),
        out_dir: None,
        tool_config_path: defaults.tool_config_path.clone(),
    };
    let mut rest = args.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--interference" => {
                let value = take_value(argument, &mut rest)?;
                verify.interference = parse_interference(value).ok_or_else(|| CliError::BadValue {
                    flag: argument.clone(),
                    value: value.clone(),
                    expected: "cpu, shaders, disk через запятую или all",
                })?;
            }
            "--out" => verify.out_dir = Some(PathBuf::from(take_value(argument, &mut rest)?)),
            "--run-dir" | "--read-delay" => {
                return Err(CliError::FlagNotApplicable {
                    flag: argument.clone(),
                    context: "verify: папки прогонов и помехи он задаёт сам (--out, --interference)",
                });
            }
            _ => verify.play.push(argument.clone()),
        }
    }
    // Ошибка в аргументах прогона видна сразу, а не из упавшего процесса.
    parse_play(&verify.play, defaults)?;
    Ok(verify)
}

/// Разбирает аргументы `compare`.
pub fn parse_compare(args: &[String], defaults: &RepoDefaults) -> Result<CompareArgs, CliError> {
    match args {
        [left, right] if !left.starts_with("--") && !right.starts_with("--") => Ok(CompareArgs {
            left: PathBuf::from(left),
            right: PathBuf::from(right),
            tool_config_path: defaults.tool_config_path.clone(),
        }),
        _ => Err(CliError::CompareNeedsTwoRuns),
    }
}

fn parse_frames(text: &str) -> Option<MaterialSegment> {
    let (first, last) = text.split_once("..")?;
    let (first, last) = (first.parse().ok()?, last.parse().ok()?);
    (first <= last).then_some(MaterialSegment::Frames { first, last })
}

fn parse_times(text: &str) -> Option<MaterialSegment> {
    let (from, to) = text.split_once("..")?;
    let seconds = |text: &str| Duration::try_from_secs_f64(text.parse().ok()?).ok();
    let (from, to) = (seconds(from)?, seconds(to)?);
    (from < to).then_some(MaterialSegment::Span { from, to })
}

fn parse_step_pace(text: &str) -> Option<StepPace> {
    match text {
        "max" => Some(StepPace::Unlimited),
        "life" => Some(StepPace::Paced(1.0)),
        number => number
            .parse()
            .ok()
            .filter(|speed: &f64| speed.is_finite() && *speed > 0.0)
            .map(StepPace::Paced),
    }
}

pub(super) fn parse_override(text: &str) -> Option<SettingOverride> {
    let (path, value) = text.split_once('=')?;
    if path.is_empty() {
        return None;
    }
    Some(SettingOverride {
        path: path.to_owned(),
        value: serde_json::from_str(value).ok()?,
    })
}

fn parse_actions(text: &str) -> Option<RecordedActions> {
    let kinds = |text: &str| words(text).map(BTreeSet::from_iter);
    match text {
        "recorded" => Some(RecordedActions::All),
        "none" => Some(RecordedActions::Nobody),
        _ => match text.split_once('=')? {
            ("only", list) => kinds(list).map(RecordedActions::Only),
            ("without", list) => kinds(list).map(RecordedActions::Except),
            _ => None,
        },
    }
}

fn parse_layers(text: &str) -> Option<LayerSet> {
    match text {
        "all" => Some(LayerSet::all()),
        "none" => Some(LayerSet::empty()),
        list => LayerSet::from_names(words(list)?.iter().map(String::as_str)).ok(),
    }
}

/// Непустые слова через запятую; пустое слово — опечатка.
fn words(text: &str) -> Option<Vec<String>> {
    text.split(',')
        .map(|word| (!word.trim().is_empty()).then(|| word.trim().to_owned()))
        .collect()
}

#[cfg(test)]
#[path = "args_tests.rs"]
mod tests;
