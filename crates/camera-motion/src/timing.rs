//! Время кадра: когда экспонировалась каждая строка (перекос затвора) и из какого потока кадр.
//!
//! Метки — только от сенсора (`SENSOR_TIMESTAMP` = начало экспозиции первой строки, шкала
//! `CLOCK_BOOTTIME`), а не время прихода кадра в приложение (инвариант сессии 04).
//!
//! Модель строки по документации Camera2 (`SENSOR_ROLLING_SHUTTER_SKEW` — время между началом
//! экспозиции первой строки и строки «за последней»):
//! ```text
//! середина экспозиции строки y = начало + перекос · y / строк + выдержка / 2
//! ```

use std::time::Duration;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::ids::CameraId;
use serde::{Deserialize, Serialize};

use crate::units::ClockOffset;

/// Номер «поколения» потока камеры: меняется при каждом перезапуске потока (смена камеры,
/// режима, пересоздание сессии). Кадры разных поколений между собой не совмещаются.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StreamEpoch(pub u64);

/// Из какого потока кадр: камера и поколение её потока.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StreamKey {
    pub camera: CameraId,
    pub epoch: StreamEpoch,
}

/// Время экспозиции кадра по строкам. Поля закрыты: собрать можно только через проверяющие
/// конструкторы ([`FrameTiming::new`], [`FrameTiming::from_passport`]) или из файла (тот же путь
/// проверки), поэтому «ноль строк» и NaN во времени строки невозможны.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "FrameTimingParts", into = "FrameTimingParts")]
pub struct FrameTiming {
    exposure_start: SensorTimestamp,
    exposure: Duration,
    readout_skew: Duration,
    rows: u32,
}

/// Части времени кадра, все известны (именованные поля: выдержку и перекос не перепутать местами).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameTimingParts {
    /// Начало экспозиции первой строки (`SENSOR_TIMESTAMP`).
    pub exposure_start: SensorTimestamp,
    /// Выдержка кадра.
    pub exposure: Duration,
    /// Перекос затвора: от начала первой строки до начала строки «за последней».
    pub readout_skew: Duration,
    /// Сколько строк буфера покрывает перекос (высота полезной области кадра).
    ///
    /// Договорённость для вызывающего: `exposure_start` и `readout_skew` относятся к строкам ЭТОГО
    /// буфера. Так у режимов сенсора этого телефона: 16:9@60 — свой режим чтения 4096×2304, его
    /// перекос 15,97 мс против 13,66 мс у 4:3 (00, 13), то есть HAL отдаёт перекос именно прочитанных
    /// строк. Если буфер — вырезка из прочитанного кадра (цифровая обрезка по высоте), вызывающий
    /// обязан пересчитать начало и перекос на строки вырезки сам; модуль этого знать не может.
    pub rows: u32,
}

/// Поля паспорта кадра как они есть: выдержки и перекоса в паспорте может не быть.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassportTimingFields {
    pub exposure_start: SensorTimestamp,
    pub exposure: Option<Duration>,
    pub readout_skew: Option<Duration>,
    pub rows: u32,
}

/// Время кадра неполно: без него движение не считается (исход, а не догадка).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TimingError {
    #[error("в паспорте кадра нет выдержки")]
    ExposureMissing,
    #[error("в паспорте кадра нет перекоса затвора")]
    ReadoutSkewMissing,
    #[error("у кадра ноль строк")]
    NoRows,
}

impl TryFrom<FrameTimingParts> for FrameTiming {
    type Error = TimingError;

    fn try_from(parts: FrameTimingParts) -> Result<Self, Self::Error> {
        Self::new(parts)
    }
}

impl From<FrameTiming> for FrameTimingParts {
    fn from(timing: FrameTiming) -> Self {
        Self {
            exposure_start: timing.exposure_start,
            exposure: timing.exposure,
            readout_skew: timing.readout_skew,
            rows: timing.rows,
        }
    }
}

impl FrameTiming {
    /// Собирает время кадра из известных частей; ноль строк — ошибка.
    pub fn new(parts: FrameTimingParts) -> Result<Self, TimingError> {
        if parts.rows == 0 {
            return Err(TimingError::NoRows);
        }
        Ok(Self {
            exposure_start: parts.exposure_start,
            exposure: parts.exposure,
            readout_skew: parts.readout_skew,
            rows: parts.rows,
        })
    }

    /// Собирает время кадра из полей паспорта; любое отсутствующее поле — различимая ошибка.
    pub fn from_passport(fields: PassportTimingFields) -> Result<Self, TimingError> {
        Self::new(FrameTimingParts {
            exposure_start: fields.exposure_start,
            exposure: fields.exposure.ok_or(TimingError::ExposureMissing)?,
            readout_skew: fields.readout_skew.ok_or(TimingError::ReadoutSkewMissing)?,
            rows: fields.rows,
        })
    }

    /// Начало экспозиции первой строки (`SENSOR_TIMESTAMP`).
    pub fn exposure_start(&self) -> SensorTimestamp {
        self.exposure_start
    }

    /// Выдержка кадра.
    pub fn exposure(&self) -> Duration {
        self.exposure
    }

    /// Перекос затвора.
    pub fn readout_skew(&self) -> Duration {
        self.readout_skew
    }

    /// Сколько строк покрывает перекос (больше нуля).
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Середина экспозиции строки `row` (дробная строка допустима) в шкале гироскопа
    /// (с поправкой часов `clock`), в наносекундах `CLOCK_BOOTTIME`.
    pub fn row_mid_exposure_nanos(&self, row: f64, clock: ClockOffset) -> f64 {
        let start = self.exposure_start.as_nanos() as f64;
        let readout = self.readout_skew.as_nanos() as f64 * row / f64::from(self.rows);
        let half_exposure = self.exposure.as_nanos() as f64 / 2.0;
        start + readout + half_exposure + clock.as_nanos() as f64
    }

    /// Середина экспозиции средней строки кадра — «момент кадра» для одного сдвига на кадр.
    pub fn center_mid_exposure_nanos(&self, clock: ClockOffset) -> f64 {
        self.row_mid_exposure_nanos(f64::from(self.rows) / 2.0, clock)
    }
}

/// Кадр для запроса движения: поток и время. Пиксели передаются отдельно (только если нужно
/// уточнение по картинке), поэтому запрос по одному гироскопу не держит кадры.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameStamp {
    pub stream: StreamKey,
    pub timing: FrameTiming,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(rows: u32) -> FrameTimingParts {
        FrameTimingParts {
            exposure_start: SensorTimestamp::from_nanos(1_000),
            exposure: Duration::from_millis(10),
            readout_skew: Duration::from_millis(20),
            rows,
        }
    }

    #[test]
    fn zero_rows_is_rejected_by_constructor_and_by_deserialization() {
        assert_eq!(FrameTiming::new(parts(0)), Err(TimingError::NoRows));
        let text = serde_json::to_string(&parts(0)).expect("части сериализуются");
        let parsed: Result<FrameTiming, _> = serde_json::from_str(&text);
        assert!(parsed.is_err(), "ноль строк не должен пройти через файл: {parsed:?}");
    }

    #[test]
    fn timing_round_trips_through_its_parts() {
        let timing = FrameTiming::new(parts(3000)).expect("годное время");
        let text = serde_json::to_string(&timing).expect("сериализуется");
        let parsed: FrameTiming = serde_json::from_str(&text).expect("читается");
        assert_eq!(parsed, timing);
        // Середина экспозиции средней строки: начало + перекос/2 + выдержка/2.
        assert_eq!(
            timing.center_mid_exposure_nanos(ClockOffset::ZERO),
            1_000.0 + 10e6 + 5e6
        );
    }

    #[test]
    fn missing_passport_fields_are_named() {
        let fields = |exposure, readout_skew| PassportTimingFields {
            exposure_start: SensorTimestamp::from_nanos(0),
            exposure,
            readout_skew,
            rows: 10,
        };
        let some = Some(Duration::from_millis(1));
        assert_eq!(
            FrameTiming::from_passport(fields(None, some)),
            Err(TimingError::ExposureMissing)
        );
        assert_eq!(
            FrameTiming::from_passport(fields(some, None)),
            Err(TimingError::ReadoutSkewMissing)
        );
        assert!(FrameTiming::from_passport(fields(some, some)).is_ok());
    }
}
