//! Читатель записей-входов журнала (E133, E140): достаёт из файла журнала только входы и только их.
//!
//! Что делает читатель:
//! - принимает схемы журнала 3 (у каждой записи есть сквозной номер `n`); журнал схем 1–2 честно отвечает «входов в
//!   журнале нет» ([`JournalInputs::PredatesInputs`]), а схему новее известной (и файл без заголовка) отвергает с
//!   понятным текстом;
//! - строки не-входных видов определяет лёгким разбором по `k` (и подвиду `action`/`event`), их тела НЕ разбирает:
//!   решения нынешних алгоритмов читателю недоступны даже случайно (E141), а испорченные записи решений (неизвестное слово
//!   словаря, мусорные поля) не могут его уронить;
//! - строка, которая вообще не JSON, считается и не роняет чтение: её отсутствие видно дырой в номерах `n`;
//! - входная строка, которая не разбирается, — ошибка с номером строки: терять вход молча нельзя;
//! - входы возвращаются по возрастанию номера `n`, а не в порядке строк файла (файл — слияние полос по времени);
//! - заголовок говорит, писала ли сборка набор «время железа» ([`PaceRecords`], sim-11): без него отсутствие потерь и
//!   опозданий в журнале ничего не значит.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;

use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Deserializer};
use thiserror::Error;

mod start_state;

pub use start_state::read_white_transition_at_file_start;

use crate::record::{
    AnswersTakenRecord, BatteryCurrentRecord, CameraFrameInput, ExposureBiasInput, ExposureTrackingPauseInput,
    InputAction, InputContext, InputKind, LensIntentInput, LookRecipeInput, LossPlaceField, ManualExposureInput,
    MeteringPointInput, NoFields, PowerSampleRecord, QueueOverflowInput, RecordBoundary, ScreenColorInput,
    SensorDeliveryRecord, SettingsChangeInput, SettingsStateInput, ThermalChangedInput, TorchInput, WhiteAdjustInput,
    WhiteExchangeRecord, WhiteFollowInput, WhiteFollowPauseInput, WhiteHeldInput, WhiteManualInput, WhiteTakeInput,
};

/// Самая новая схема журнала, которую читатель знает.
pub const NEWEST_SUPPORTED_SCHEMA: u32 = 3;
/// Первая схема, в которой есть сквозной номер `n` и записи-входы с привязкой к кадру.
pub const FIRST_SCHEMA_WITH_INPUTS: u32 = 3;

/// Запись-вход, прочитанная из журнала. Один вариант на каждый вид [`InputKind`].
#[derive(Debug, Clone, PartialEq)]
pub enum JournalInput {
    CameraFrame(CameraFrameInput),
    PowerSample(PowerSampleRecord),
    BatteryCurrent(BatteryCurrentRecord),
    ThermalChanged(ThermalChangedInput),
    SensorDelivery(SensorDeliveryRecord),
    AnswersTaken(AnswersTakenRecord),
    WhiteExchange(WhiteExchangeRecord),
    QueueOverflow(QueueOverflowInput),
    ScreenColor(ScreenColorInput),
    RecordStart(InputAction<RecordBoundary>),
    RecordPause(InputAction<RecordBoundary>),
    RecordResume(InputAction<RecordBoundary>),
    RecordStop(InputAction<RecordBoundary>),
    PhotoInRecording(InputAction<NoFields>),
    MeteringPoint(InputAction<MeteringPointInput>),
    MeteringPointReset(InputAction<NoFields>),
    ExposureBias(InputAction<ExposureBiasInput>),
    ManualExposure(InputAction<ManualExposureInput>),
    WhiteTake(InputAction<WhiteTakeInput>),
    WhiteFollow(InputAction<WhiteFollowInput>),
    WhiteFollowPause(InputAction<WhiteFollowPauseInput>),
    WhiteManual(InputAction<WhiteManualInput>),
    WhiteHeld(InputAction<WhiteHeldInput>),
    WhiteAdjust(InputAction<WhiteAdjustInput>),
    Torch(InputAction<TorchInput>),
    LensIntent(InputAction<LensIntentInput>),
    ExposureTrackingPause(InputAction<ExposureTrackingPauseInput>),
    SettingsChange(SettingsChangeInput),
    SettingsState(SettingsStateInput),
    LookRecipe(LookRecipeInput),
}

impl JournalInput {
    /// Вид входа. Исчерпывающий `match`: новый вариант без вида не соберётся.
    pub fn kind(&self) -> InputKind {
        match self {
            Self::CameraFrame(_) => InputKind::CameraFrame,
            Self::PowerSample(_) => InputKind::PowerSample,
            Self::BatteryCurrent(_) => InputKind::BatteryCurrent,
            Self::ThermalChanged(_) => InputKind::ThermalChanged,
            Self::SensorDelivery(_) => InputKind::SensorDelivery,
            Self::AnswersTaken(_) => InputKind::AnswersTaken,
            Self::WhiteExchange(_) => InputKind::WhiteExchange,
            Self::QueueOverflow(_) => InputKind::QueueOverflow,
            Self::ScreenColor(_) => InputKind::ScreenColor,
            Self::RecordStart(_) => InputKind::RecordStart,
            Self::RecordPause(_) => InputKind::RecordPause,
            Self::RecordResume(_) => InputKind::RecordResume,
            Self::RecordStop(_) => InputKind::RecordStop,
            Self::PhotoInRecording(_) => InputKind::PhotoInRecording,
            Self::MeteringPoint(_) => InputKind::MeteringPoint,
            Self::MeteringPointReset(_) => InputKind::MeteringPointReset,
            Self::ExposureBias(_) => InputKind::ExposureBias,
            Self::ManualExposure(_) => InputKind::ManualExposure,
            Self::WhiteTake(_) => InputKind::WhiteTake,
            Self::WhiteFollow(_) => InputKind::WhiteFollow,
            Self::WhiteFollowPause(_) => InputKind::WhiteFollowPause,
            Self::WhiteManual(_) => InputKind::WhiteManual,
            Self::WhiteHeld(_) => InputKind::WhiteHeld,
            Self::WhiteAdjust(_) => InputKind::WhiteAdjust,
            Self::Torch(_) => InputKind::Torch,
            Self::LensIntent(_) => InputKind::LensIntent,
            Self::ExposureTrackingPause(_) => InputKind::ExposureTrackingPause,
            Self::SettingsChange(_) => InputKind::SettingsChange,
            Self::SettingsState(_) => InputKind::SettingsState,
            Self::LookRecipe(_) => InputKind::LookRecipe,
        }
    }
}

/// Строка-вход: сквозной номер, метка времени отдачи и сама запись.
#[derive(Debug, Clone, PartialEq)]
pub struct InputLine {
    /// Сквозной номер записи `n` (E134).
    pub n: u64,
    /// Метка момента отдачи записи, нс BOOTTIME (поле `t`).
    pub t_ns: u64,
    pub input: JournalInput,
}

/// Дыра в сквозных номерах внутри файла: записи с этими номерами в файл не попали (потеряны или не сериализовались).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrdinalGap {
    pub first_missing: u64,
    pub last_missing: u64,
}

impl OrdinalGap {
    /// Сколько номеров пропущено.
    pub fn missing_count(&self) -> u64 {
        self.last_missing - self.first_missing + 1
    }
}

/// Есть ли в журнале набор «время железа» (`header.pace_records`): `answers_taken`, `white_exchange`, `answer_fate`,
/// `frame_skipped` и потери с полными ключами.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaceRecords {
    /// Сборка набор писала; `version` — его версия ([`crate::record::PACE_RECORDS_VERSION`]).
    Written { version: u32 },
    /// Сборка набора ещё не писала: пустота в журнале не значит, что потерь и опозданий не было.
    NotWritten,
}

/// Что журнал сказал о входах.
#[derive(Debug, Clone, PartialEq)]
pub enum JournalInputs {
    /// Журнал схемы 3: входы прочитаны.
    Available {
        schema: u32,
        /// Входы по возрастанию номера `n`.
        lines: Vec<InputLine>,
        /// Дыры в номерах всех строк файла (входов и прочих): потерянная запись названа дырой, но не видом.
        ordinal_gaps: Vec<OrdinalGap>,
        /// Сколько строк не-входных видов пропущено, по виду: ключ — `k`, а у `action` и `event` — `k/подвид`.
        skipped_by_kind: BTreeMap<String, u64>,
        /// Строки, которые не прочитались как JSON-объект с видом `k` (кроме оборванного хвоста).
        unreadable_lines: u64,
        /// Последняя строка файла оборвана (процесс убит до закрытия журнала).
        truncated_tail: bool,
        /// Писала ли сборка набор «время железа».
        pace_records: PaceRecords,
    },
    /// Журнал схем 1–2: записей-входов в нём нет (E140). Кадры, датчики и снимки сцены при этом читаются в их файлах.
    PredatesInputs { schema: u32 },
}

/// Журнал нельзя прочитать как журнал входов.
#[derive(Debug, Error)]
pub enum InputReadError {
    #[error("не удалось прочитать журнал {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    /// Первая строка не заголовок журнала или в заголовке нет версии схемы.
    #[error("это не журнал камеры: {reason}")]
    NotAJournal { reason: &'static str },
    /// Схема новее той, что читатель знает: читать её значит угадывать.
    #[error("журнал схемы {found} новее известной читателю схемы {NEWEST_SUPPORTED_SCHEMA}: обновите читатель")]
    UnsupportedSchema { found: u32 },
    /// Входная строка не разбирается: вход терять молча нельзя.
    #[error("строка {line_number} журнала (вид `{kind}`) не читается как запись-вход: {message}")]
    BadInputLine {
        line_number: usize,
        kind: String,
        message: String,
    },
}

/// Читает журнал с диска.
pub fn read_journal_inputs(path: &Path) -> Result<JournalInputs, InputReadError> {
    let io_error = |source| InputReadError::Io {
        path: path.display().to_string(),
        source,
    };
    let bytes = std::fs::read(path).map_err(io_error)?;
    let text = journal_text(&bytes).map_err(io_error)?;
    parse_journal_inputs(&text)
}

/// Текст журнала из байтов файла.
///
/// Целые строки (всё до последнего перевода строки) обязаны быть UTF-8: иначе файл испорчен, и это ошибка чтения, а
/// не молчаливая замена символов. Хвост после последнего перевода строки — строка, которую писатель не дописал (E140):
/// обрыв мог прийтись на середину многобайтного символа (русские имена в снимке настроек, имена пресетов вида),
/// поэтому хвост читается терпимо. Такой хвост — неполный JSON, разбор отметит его как `truncated_tail`.
fn journal_text(bytes: &[u8]) -> Result<String, std::io::Error> {
    let whole_lines_end = bytes
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |newline| newline + 1);
    let (whole_lines, cut_tail) = bytes.split_at(whole_lines_end);
    let whole_lines = std::str::from_utf8(whole_lines)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let mut text = String::with_capacity(bytes.len());
    text.push_str(whole_lines);
    text.push_str(&String::from_utf8_lossy(cut_tail));
    Ok(text)
}

/// Разбирает текст журнала (то же, что [`read_journal_inputs`], но без файла).
pub fn parse_journal_inputs(text: &str) -> Result<JournalInputs, InputReadError> {
    let ends_with_newline = text.ends_with('\n');
    let numbered_lines: Vec<(usize, &str)> = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line))
        .filter(|(_, line)| !line.trim().is_empty())
        .collect();

    let Some((_, header_line)) = numbered_lines.first() else {
        return Err(InputReadError::NotAJournal {
            reason: "файл пуст"
        });
    };
    let HeaderFacts { schema, pace_records } = read_header(header_line)?;
    if schema < FIRST_SCHEMA_WITH_INPUTS {
        return Ok(JournalInputs::PredatesInputs { schema });
    }

    let mut collected = Collected::default();
    let last_index = numbered_lines.len() - 1;
    for (position, (line_number, line)) in numbered_lines.iter().enumerate().skip(1) {
        let may_be_cut = position == last_index && !ends_with_newline;
        collected.read_line(*line_number, line, may_be_cut)?;
    }
    Ok(collected.finish(schema, pace_records))
}

/// То, что читателю нужно из заголовка.
struct HeaderFacts {
    schema: u32,
    pace_records: PaceRecords,
}

/// Версия схемы и набор «время железа» из заголовка; первая строка обязана быть заголовком.
fn read_header(header_line: &str) -> Result<HeaderFacts, InputReadError> {
    #[derive(Deserialize)]
    struct HeaderLine<'a> {
        #[serde(borrow)]
        k: Cow<'a, str>,
        #[serde(default)]
        schema: Option<u32>,
        #[serde(default)]
        pace_records: Option<u32>,
    }
    let header: HeaderLine<'_> = serde_json::from_str(header_line).map_err(|_| InputReadError::NotAJournal {
        reason: "первая строка не JSON-объект",
    })?;
    if header.k != "header" {
        return Err(InputReadError::NotAJournal {
            reason: "первая строка не заголовок (`k` не `header`)",
        });
    }
    let schema = header.schema.ok_or(InputReadError::NotAJournal {
        reason: "в заголовке нет версии схемы",
    })?;
    if schema == 0 || schema > NEWEST_SUPPORTED_SCHEMA {
        return Err(InputReadError::UnsupportedSchema { found: schema });
    }
    let pace_records = header
        .pace_records
        .map_or(PaceRecords::NotWritten, |version| PaceRecords::Written { version });
    Ok(HeaderFacts { schema, pace_records })
}

/// Лёгкий разбор строки: только то, по чему определяется вид. Тело записи не разбирается.
#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(default)]
    t: Option<u64>,
    #[serde(default)]
    n: Option<u64>,
    #[serde(borrow)]
    k: Cow<'a, str>,
    #[serde(default, borrow)]
    action: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    event: Option<Cow<'a, str>>,
}

impl Envelope<'_> {
    /// Подвид строки: значение поля `action` у действий, `event` у событий.
    fn subkind(&self) -> Option<&str> {
        match &*self.k {
            "action" => self.action.as_deref(),
            "event" => self.event.as_deref(),
            _ => None,
        }
    }

    /// Поля строки, которые входят в имя вида (`frame_lost`). Тело читается только у этих строк: у прочих записей
    /// поля `reason` и `place` значат своё и могут быть не строками. Нечитаемое тело — без причины, то есть не вход.
    fn wire_loss(&self, line: &str) -> LossFields {
        if self.subkind() != Some("frame_lost") {
            return LossFields::default();
        }
        serde_json::from_str::<LossFields>(line).unwrap_or_default()
    }
}

/// Поля потери, по которым читатель отличает вход.
#[derive(Default, Deserialize)]
struct LossFields {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default, deserialize_with = "named_place")]
    place: LossPlaceField,
}

/// Поле есть — место названо; само значение не разбирается (незнакомое и испорченное — тоже названное место).
fn named_place<'de, D: Deserializer<'de>>(deserializer: D) -> Result<LossPlaceField, D::Error> {
    IgnoredAny::deserialize(deserializer).map(|_| LossPlaceField::Present)
}

/// Накопитель чтения: входы, номера всех строк, счётчики пропущенного.
#[derive(Default)]
struct Collected {
    lines: Vec<InputLine>,
    /// Номера `n` всех строк с номером (и входов, и пропущенных): по ним ищутся дыры.
    seen_ordinals: Vec<u64>,
    skipped_by_kind: BTreeMap<String, u64>,
    unreadable_lines: u64,
    truncated_tail: bool,
}

impl Collected {
    fn read_line(&mut self, line_number: usize, line: &str, may_be_cut: bool) -> Result<(), InputReadError> {
        let envelope: Envelope<'_> = match serde_json::from_str(line) {
            Ok(envelope) => envelope,
            Err(_) if may_be_cut => {
                self.truncated_tail = true;
                return Ok(());
            }
            Err(_) => {
                self.unreadable_lines += 1;
                return Ok(());
            }
        };
        if let Some(n) = envelope.n {
            self.seen_ordinals.push(n);
        }
        // Заголовок и итог — не записи журнала: у них нет номера, и входами они не бывают.
        if matches!(&*envelope.k, "header" | "footer") {
            return Ok(());
        }
        let subkind = envelope.subkind();
        let loss = envelope.wire_loss(line);
        let Some(kind) = InputKind::from_wire(&envelope.k, subkind, loss.reason.as_deref(), loss.place) else {
            let key = match subkind {
                Some(subkind) => format!("{}/{subkind}", envelope.k),
                None => envelope.k.to_string(),
            };
            *self.skipped_by_kind.entry(key).or_default() += 1;
            return Ok(());
        };
        let bad_line = |message: String| InputReadError::BadInputLine {
            line_number,
            kind: kind_label(&envelope),
            message,
        };
        let (Some(n), Some(t_ns)) = (envelope.n, envelope.t) else {
            return Err(bad_line("у записи нет `t` или `n`".to_owned()));
        };
        let input = parse_input(kind, line).map_err(|error| bad_line(error.to_string()))?;
        self.lines.push(InputLine { n, t_ns, input });
        Ok(())
    }

    fn finish(mut self, schema: u32, pace_records: PaceRecords) -> JournalInputs {
        self.lines.sort_by_key(|line| line.n);
        self.seen_ordinals.sort_unstable();
        self.seen_ordinals.dedup();
        JournalInputs::Available {
            schema,
            lines: self.lines,
            ordinal_gaps: gaps_between(&self.seen_ordinals),
            skipped_by_kind: self.skipped_by_kind,
            unreadable_lines: self.unreadable_lines,
            truncated_tail: self.truncated_tail,
            pace_records,
        }
    }
}

fn kind_label(envelope: &Envelope<'_>) -> String {
    match envelope.subkind() {
        Some(subkind) => format!("{}/{subkind}", envelope.k),
        None => envelope.k.to_string(),
    }
}

/// Дыры между соседними номерами отсортированного списка без повторов.
fn gaps_between(sorted_ordinals: &[u64]) -> Vec<OrdinalGap> {
    sorted_ordinals
        .windows(2)
        .filter(|pair| pair[1] - pair[0] > 1)
        .map(|pair| OrdinalGap {
            first_missing: pair[0] + 1,
            last_missing: pair[1] - 1,
        })
        .collect()
}

/// Разбирает тело входной строки в тип своего вида. Исчерпывающий `match`: новый вид входа не соберётся без разбора.
fn parse_input(kind: InputKind, line: &str) -> Result<JournalInput, serde_json::Error> {
    Ok(match kind {
        InputKind::CameraFrame => JournalInput::CameraFrame(parse_body(line)?),
        InputKind::PowerSample => JournalInput::PowerSample(parse_body(line)?),
        InputKind::BatteryCurrent => JournalInput::BatteryCurrent(parse_body(line)?),
        InputKind::ThermalChanged => JournalInput::ThermalChanged(parse_body(line)?),
        InputKind::SensorDelivery => JournalInput::SensorDelivery(parse_body(line)?),
        InputKind::AnswersTaken => JournalInput::AnswersTaken(parse_body(line)?),
        InputKind::WhiteExchange => JournalInput::WhiteExchange(parse_body(line)?),
        InputKind::QueueOverflow => JournalInput::QueueOverflow(parse_body(line)?),
        InputKind::ScreenColor => JournalInput::ScreenColor(parse_body(line)?),
        InputKind::RecordStart => JournalInput::RecordStart(parse_action(line)?),
        InputKind::RecordPause => JournalInput::RecordPause(parse_action(line)?),
        InputKind::RecordResume => JournalInput::RecordResume(parse_action(line)?),
        InputKind::RecordStop => JournalInput::RecordStop(parse_action(line)?),
        InputKind::PhotoInRecording => JournalInput::PhotoInRecording(parse_action(line)?),
        InputKind::MeteringPoint => JournalInput::MeteringPoint(parse_action(line)?),
        InputKind::MeteringPointReset => JournalInput::MeteringPointReset(parse_action(line)?),
        InputKind::ExposureBias => JournalInput::ExposureBias(parse_action(line)?),
        InputKind::ManualExposure => JournalInput::ManualExposure(parse_action(line)?),
        InputKind::WhiteTake => JournalInput::WhiteTake(parse_action(line)?),
        InputKind::WhiteFollow => JournalInput::WhiteFollow(parse_action(line)?),
        InputKind::WhiteFollowPause => JournalInput::WhiteFollowPause(parse_action(line)?),
        InputKind::WhiteManual => JournalInput::WhiteManual(parse_action(line)?),
        InputKind::WhiteHeld => JournalInput::WhiteHeld(parse_action(line)?),
        InputKind::WhiteAdjust => JournalInput::WhiteAdjust(parse_action(line)?),
        InputKind::Torch => JournalInput::Torch(parse_action(line)?),
        InputKind::LensIntent => JournalInput::LensIntent(parse_action(line)?),
        InputKind::ExposureTrackingPause => JournalInput::ExposureTrackingPause(parse_action(line)?),
        InputKind::SettingsChange => JournalInput::SettingsChange(parse_body(line)?),
        InputKind::SettingsState => JournalInput::SettingsState(parse_body(line)?),
        InputKind::LookRecipe => JournalInput::LookRecipe(parse_body(line)?),
    })
}

/// Тело строки читается прямо в тип вида: поля `t`, `n`, `k` для него лишние и пропускаются.
fn parse_body<Body: DeserializeOwned>(line: &str) -> Result<Body, serde_json::Error> {
    serde_json::from_str(line)
}

/// Действие: собственные поля читаются в тип вида, привязка к кадру и причина — отдельно из той же строки (без `flatten`,
/// чтобы числа не проходили через промежуточное представление).
fn parse_action<Body: DeserializeOwned>(line: &str) -> Result<InputAction<Body>, serde_json::Error> {
    Ok(InputAction {
        context: parse_body::<InputContext>(line)?,
        body: parse_body::<Body>(line)?,
    })
}
