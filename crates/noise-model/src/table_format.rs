//! Формат файла таблицы шума (`fasticamera.noise-table/1`): строгое чтение и запись одним владельцем.
//!
//! Формат описан в `device-profiles/<устройство>/noise-profile.json`. Каналы — позиции квадрата 2×2 в порядке
//! растра ([`QuadPosition::index`]). `normalization` и `includes_quantization` — проверяемые значения:
//! файл нельзя молча прочитать в других единицах. Лишние поля в файле — ошибка разбора.

use camera_contract::ids::CameraId;
use serde::{Deserialize, Serialize};

use crate::model::ChannelNoise;
use crate::table::{
    CameraNoiseCurve, DeviceIdentity, DeviceNoiseTable, IsoPoint, TableInvariantError, TableProvenance,
};
use crate::units::QuadPosition;

/// Идентификатор версии формата.
pub const TABLE_SCHEMA: &str = "fasticamera.noise-table/1";
/// Единственная поддерживаемая нормировка: после вычитания чёрного, деление на «белый − чёрный».
pub const TABLE_NORMALIZATION: &str = "black_to_white";

/// Ошибка чтения таблицы; каждая причина — свой вариант.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum TableParseError {
    /// Не JSON, лишнее/пропущенное поле или значение не того типа.
    #[error("файл таблицы не соответствует формату: {0}")]
    Malformed(String),
    /// Другая версия схемы.
    #[error("схема таблицы «{found}», поддерживается «{expected}»", expected = TABLE_SCHEMA)]
    SchemaMismatch { found: String },
    /// Таблица снята для другого устройства.
    #[error(
        "таблица для устройства {found_manufacturer} {found_model}, ожидалось {expected_manufacturer} {expected_model}"
    )]
    DeviceMismatch {
        found_manufacturer: String,
        found_model: String,
        expected_manufacturer: String,
        expected_model: String,
    },
    /// Нормировка не та, в которой работает модель.
    #[error("нормировка «{found}», поддерживается «{expected}»", expected = TABLE_NORMALIZATION)]
    UnsupportedNormalization { found: String },
    /// Коэффициенты снимались без учёта квантования: модель шума их не примет.
    #[error("таблица без квантования (`includes_quantization = false`) не поддерживается")]
    QuantizationNotIncluded,
    /// Нарушен инвариант таблицы (порядок ISO, повтор камеры, плохие коэффициенты…).
    #[error(transparent)]
    Invalid(#[from] TableInvariantError),
}

/// Ошибка записи таблицы.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("таблицу нельзя записать: {0}")]
pub struct TableWriteError(String);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileTable {
    schema: String,
    device: FileDevice,
    normalization: String,
    includes_quantization: bool,
    provenance: FileProvenance,
    cameras: Vec<FileCamera>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileDevice {
    manufacturer: String,
    model: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileProvenance {
    tool: String,
    session: String,
    measured_on: String,
    series: Vec<String>,
    gate_tolerance: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCamera {
    camera_id: CameraId,
    points: Vec<FilePoint>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePoint {
    iso: u32,
    channels: [FileChannel; QuadPosition::COUNT],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileChannel {
    shot: f64,
    read: f64,
}

impl DeviceNoiseTable {
    /// Читает таблицу, проверяя схему, устройство `expected_device`, нормировку, квантование и инварианты.
    pub fn parse(json: &str, expected_device: &DeviceIdentity) -> Result<Self, TableParseError> {
        let file: FileTable =
            serde_json::from_str(json).map_err(|error| TableParseError::Malformed(error.to_string()))?;
        if file.schema != TABLE_SCHEMA {
            return Err(TableParseError::SchemaMismatch { found: file.schema });
        }
        if file.device.manufacturer != expected_device.manufacturer || file.device.model != expected_device.model {
            return Err(TableParseError::DeviceMismatch {
                found_manufacturer: file.device.manufacturer,
                found_model: file.device.model,
                expected_manufacturer: expected_device.manufacturer.clone(),
                expected_model: expected_device.model.clone(),
            });
        }
        if file.normalization != TABLE_NORMALIZATION {
            return Err(TableParseError::UnsupportedNormalization {
                found: file.normalization,
            });
        }
        if !file.includes_quantization {
            return Err(TableParseError::QuantizationNotIncluded);
        }
        let cameras = file
            .cameras
            .into_iter()
            .map(|camera| {
                CameraNoiseCurve::new(
                    camera.camera_id,
                    camera.points.into_iter().map(point_from_file).collect(),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let provenance = TableProvenance {
            tool: file.provenance.tool,
            session: file.provenance.session,
            measured_on: file.provenance.measured_on,
            series: file.provenance.series,
            gate_tolerance: file.provenance.gate_tolerance,
        };
        let device = DeviceIdentity {
            manufacturer: file.device.manufacturer,
            model: file.device.model,
        };
        Ok(Self::new(device, provenance, cameras)?)
    }

    /// Записывает таблицу в тот же формат (красиво, с переводом строки в конце); `parse` читает её обратно равной.
    pub fn to_json(&self) -> Result<String, TableWriteError> {
        let file = FileTable {
            schema: TABLE_SCHEMA.to_owned(),
            device: FileDevice {
                manufacturer: self.device().manufacturer.clone(),
                model: self.device().model.clone(),
            },
            normalization: TABLE_NORMALIZATION.to_owned(),
            includes_quantization: true,
            provenance: FileProvenance {
                tool: self.provenance().tool.clone(),
                session: self.provenance().session.clone(),
                measured_on: self.provenance().measured_on.clone(),
                series: self.provenance().series.clone(),
                gate_tolerance: self.provenance().gate_tolerance,
            },
            cameras: self
                .cameras()
                .iter()
                .map(|curve| FileCamera {
                    camera_id: curve.camera().clone(),
                    points: curve.points().iter().map(point_to_file).collect(),
                })
                .collect(),
        };
        let mut json = serde_json::to_string_pretty(&file).map_err(|error| TableWriteError(error.to_string()))?;
        json.push('\n');
        Ok(json)
    }
}

fn point_from_file(point: FilePoint) -> IsoPoint {
    IsoPoint {
        iso: point.iso,
        channels: point.channels.map(|channel| ChannelNoise {
            shot: channel.shot,
            read: channel.read,
        }),
    }
}

fn point_to_file(point: &IsoPoint) -> FilePoint {
    FilePoint {
        iso: point.iso,
        channels: point.channels.map(|channel| FileChannel {
            shot: channel.shot,
            read: channel.read,
        }),
    }
}

#[cfg(test)]
#[path = "table_format_tests.rs"]
mod tests;
