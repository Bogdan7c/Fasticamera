//! Записи слоя «Stabilization & Gyro» (сессия 03, FR15, FR30, FR31, E27–E33): вход стабилизатора, решение по
//! кадру, сырые отсчёты гироскопа, управление и полная сетка искажения.
//!
//! Схема v1 (дополнение без смены версии). Все горячие записи — значения фиксированного размера без кучи (`Copy`):
//! массивы переменной длины — «ёмкость + длина» ([`BoundedSeq`]), идентификатор камеры — встроенный текст.
//! Единственная запись с кучей — редкая `stab_config`.
//!
//! Каждый тип умеет и `Serialize`, и `Deserialize` (E33): повтор на ПК читает журнал теми же типами.
//! Чтение целой строки делает [`StabilizationRecord::parse_line`] (метка `t` и вид `k` читаются первыми, тело — прямо
//! в свою структуру): так числа `f32` читаются без промежуточного `f64`.
//!
//! Правило «не число → `null`» описано в [`scalar`]; закрытые словари значений — в [`vocab`].
//!
//! Карта файлов: `input` — `stab_input`; `frame` — `stab_frame`; `gyro` — `gyro_samples`; `control` —
//! `stab_control`; `grid` — `stab_grid`; `config` — `stab_config`; `bounded` — встроенные контейнеры;
//! `error` — ошибки сборки.

mod bounded;
mod config;
mod control;
mod error;
mod frame;
mod grid;
mod gyro;
mod input;
pub(crate) mod scalar;
mod vocab;

use serde::{Deserialize, Serialize};

pub use bounded::{BoundedSeq, InlineText};
pub use config::{StabConfigRecord, StabSpecJson};
pub use control::StabControlRecord;
pub use error::{CapacityExceeded, StabRecordError, TextTooLong};
pub use frame::{StabFrameRecord, StabHorizon, StabLookAhead};
pub use grid::{STAB_GRID_NODE_CAPACITY, STAB_GRID_SIDE_CAPACITY, STAB_GRID_VALUE_CAPACITY, StabGridRecord};
pub use gyro::{GYRO_SAMPLES_PER_RECORD, GyroSample, GyroSamplesRecord};
pub use input::{
    CAMERA_ID_CAPACITY, STAB_MEMORY_WORDS, StabCameraState, StabGeometry, StabGravity, StabInputRecord, StabMemory,
    StabPushReport, StabStreamKey, StabTiming,
};
pub use scalar::RecordScalar;
pub use vocab::{
    CameraOisMode, GravityGate, GyroCoverage, OisGeometry, StabConfigReason, StabControlOp, StabDegradedReason,
    StabGeometrySource, StabGridSource, StabHorizonBehavior, StabHorizonReference, StabIngest, StabLensFacing,
    StabMode, StabOrientation, StabOutcome, TimingFallback,
};

/// Горячая запись слоя `stabilization`: едет по широкой полосе приёмника значением фиксированного размера.
///
/// Вид записи — внутренний тег `k`. Размер значения определяет самая крупная запись (`stab_grid`, 17×17 узлов,
/// ≈ 2,4 КБ), поэтому записи нельзя класть в основную очередь: та выросла бы в десятки раз.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "запись горячего пути обязана быть значением без кучи: вынос крупных записей в Box добавил бы аллокацию на каждую отдачу"
)]
pub enum StabilizationRecord {
    StabInput(StabInputRecord),
    StabFrame(StabFrameRecord),
    GyroSamples(GyroSamplesRecord),
    StabControl(StabControlRecord),
    StabGrid(StabGridRecord),
}

impl StabilizationRecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::StabInput(_) => "stab_input",
            Self::StabFrame(_) => "stab_frame",
            Self::GyroSamples(_) => "gyro_samples",
            Self::StabControl(_) => "stab_control",
            Self::StabGrid(_) => "stab_grid",
        }
    }

    /// Ключ кадра записи, если он у неё есть (для учёта потерь, E139): у отсчётов гироскопа и управляющих записей кадра
    /// нет.
    pub fn frame_key(&self) -> Option<crate::record::FrameKey> {
        match self {
            Self::StabInput(input) => Some(crate::record::FrameKey {
                seq: input.seq,
                sensor_ns: input.sensor_ns,
            }),
            Self::StabFrame(frame) => Some(crate::record::FrameKey {
                seq: frame.seq,
                sensor_ns: frame.sensor_ns,
            }),
            Self::StabGrid(grid) => Some(crate::record::FrameKey {
                seq: grid.seq(),
                sensor_ns: grid.sensor_ns(),
            }),
            Self::GyroSamples(_) | Self::StabControl(_) => None,
        }
    }

    /// Это полная сетка (она пишется только при `header.stab_full_grid`).
    pub fn is_full_grid(&self) -> bool {
        matches!(self, Self::StabGrid(_))
    }

    /// Компактная форма для потока записи: каждая запись занимает ровно свой размер (предыстория не раздувается
    /// до размера самой крупной записи). Вызывается на потоке записи, не на горячем пути.
    pub(crate) fn pack_for_writer(self) -> StabilizationLine {
        match self {
            Self::StabInput(record) => StabilizationLine::StabInput(Box::new(record)),
            Self::StabFrame(record) => StabilizationLine::StabFrame(Box::new(record)),
            Self::GyroSamples(record) => StabilizationLine::GyroSamples(Box::new(record)),
            Self::StabControl(record) => StabilizationLine::StabControl(Box::new(record)),
            Self::StabGrid(record) => StabilizationLine::StabGrid(Box::new(record)),
        }
    }

    /// Читает строку журнала `{"t":..,"k":"<вид>",...}` обратно: метка времени (BOOTTIME, нс) и запись.
    ///
    /// `stab_config` — не горячая запись и сюда не входит: она читается через [`StabConfigRecord`]. Другие виды
    /// журнала — [`ParseLineError::NotStabilization`].
    pub fn parse_line(line: &str) -> Result<(u64, Self), ParseLineError> {
        #[derive(Deserialize)]
        struct Envelope<'a> {
            t: u64,
            #[serde(borrow)]
            k: std::borrow::Cow<'a, str>,
        }
        let envelope: Envelope<'_> = serde_json::from_str(line).map_err(ParseLineError::Malformed)?;
        let record = match &*envelope.k {
            "stab_input" => Self::StabInput(parse_body(line)?),
            "stab_frame" => Self::StabFrame(parse_body(line)?),
            "gyro_samples" => Self::GyroSamples(parse_body(line)?),
            "stab_control" => Self::StabControl(parse_body(line)?),
            "stab_grid" => Self::StabGrid(parse_body(line)?),
            other => return Err(ParseLineError::NotStabilization(other.to_owned())),
        };
        Ok((envelope.t, record))
    }
}

/// Тело строки читается прямо в структуру вида: поля `t` и `k` для неё лишние и пропускаются.
fn parse_body<'a, T: Deserialize<'a>>(line: &'a str) -> Result<T, ParseLineError> {
    serde_json::from_str(line).map_err(ParseLineError::Malformed)
}

/// Строка журнала не читается как запись слоя `stabilization`.
#[derive(Debug, thiserror::Error)]
pub enum ParseLineError {
    /// Не JSON, нет `t`/`k` или тело не сходится со схемой вида.
    #[error("malformed journal line: {0}")]
    Malformed(serde_json::Error),
    /// Вид строки не из горячих видов слоя (`stab_config`, основа, другой слой).
    #[error("`{0}` is not a hot stabilization record")]
    NotStabilization(String),
}

/// Запись полосы вместе с меткой момента отдачи (BOOTTIME, нс). Едет по полосе целиком (`Copy`).
#[derive(Clone, Copy)]
pub(crate) struct StampedStabilization {
    pub timestamp_ns: u64,
    pub ordinal: crate::ordinal::JournalOrdinal,
    pub record: StabilizationRecord,
}

impl crate::record::StampedLaneRecord for StampedStabilization {
    fn ordinal(&self) -> crate::ordinal::JournalOrdinal {
        self.ordinal
    }

    fn frame_key(&self) -> Option<crate::record::FrameKey> {
        self.record.frame_key()
    }
}

/// Строка слоя на стороне потока записи: тело в `Box` по размеру вида. Размер записи очереди остаётся прежним
/// (`QueuedRecord` не растёт), а предыстория держит каждую запись ровно её размера.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub(crate) enum StabilizationLine {
    /// Редкая запись: приходит по основной очереди, а не по полосе.
    StabConfig(Box<StabConfigRecord>),
    StabInput(Box<StabInputRecord>),
    StabFrame(Box<StabFrameRecord>),
    GyroSamples(Box<GyroSamplesRecord>),
    StabControl(Box<StabControlRecord>),
    StabGrid(Box<StabGridRecord>),
}

impl StabilizationLine {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::StabConfig(_) => "stab_config",
            Self::StabInput(_) => "stab_input",
            Self::StabFrame(_) => "stab_frame",
            Self::GyroSamples(_) => "gyro_samples",
            Self::StabControl(_) => "stab_control",
            Self::StabGrid(_) => "stab_grid",
        }
    }
}
