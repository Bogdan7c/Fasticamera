//! Своя таблица шума устройства: камеры → точки ISO → четыре канала `(S, O)`.
//!
//! Профиль телефона (`SENSOR_NOISE_PROFILE`) занижает шум чтения и даёт все каналы равными, поэтому для
//! устройства замеряется собственная таблица. Этот модуль владеет СМЫСЛОМ таблицы и ответом на ISO;
//! формат файла (чтение и запись) — в [`crate::table_format`].
//!
//! # Ответ между точками (ISO камеры лежит строго между соседними точками `lo` и `hi`)
//! * `shot` — линейно по ISO: дробовой член пропорционален усилению;
//! * `read` — линейно в лог–лог (`ln read` от `ln ISO`): шум чтения растёт примерно как квадрат усиления,
//!   но с аналоговой/цифровой ступенькой, линейная интерполяция по ISO её бы завысила;
//! * если `read` одной из точек равен нулю, логарифм не определён — берётся линейная интерполяция по ISO;
//! * ISO, совпавший с точкой, возвращает её коэффициенты ровно (без вычислений);
//! * ISO вне диапазона точек камеры — различимый исход [`TableLookup::IsoOutsideTable`], не зажатие.

use camera_contract::ids::CameraId;

use crate::model::{ChannelNoise, InvalidChannelNoise, NoiseModel};
use crate::units::QuadPosition;

/// Устройство, для которого снята таблица.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    /// Производитель (`Build.MANUFACTURER`).
    pub manufacturer: String,
    /// Модель (`Build.MODEL`).
    pub model: String,
}

/// Как таблица получена (для отчётов и воспроизводимости; на ответы не влияет).
#[derive(Debug, Clone, PartialEq)]
pub struct TableProvenance {
    /// Инструмент, записавший таблицу.
    pub tool: String,
    /// Сессия плана, в которой снято.
    pub session: String,
    /// Дата замера (`ГГГГ-ММ-ДД`).
    pub measured_on: String,
    /// Идентификаторы серий RAW, из которых вычислена таблица.
    pub series: Vec<String>,
    /// Допуск ворот сверки с замером (доля).
    pub gate_tolerance: f64,
}

/// Точка таблицы: ISO и четыре канала в порядке [`QuadPosition::index`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IsoPoint {
    /// Чувствительность точки.
    pub iso: u32,
    /// Шум по позициям квадрата 2×2.
    pub channels: [ChannelNoise; QuadPosition::COUNT],
}

/// Кривая шума одной камеры: точки со строго возрастающим ISO (не пусто).
#[derive(Debug, Clone, PartialEq)]
pub struct CameraNoiseCurve {
    camera: CameraId,
    points: Vec<IsoPoint>,
}

/// Таблица нарушает инвариант.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum TableInvariantError {
    /// У камеры нет точек.
    #[error("у камеры {camera} нет точек ISO")]
    NoPoints { camera: CameraId },
    /// ISO точек не возрастает строго.
    #[error("камера {camera}: ISO {next} следует за {previous} — порядок должен быть строго возрастающим")]
    IsoNotIncreasing { camera: CameraId, previous: u32, next: u32 },
    /// Коэффициент не конечный или отрицательный.
    #[error("камера {camera}, ISO {iso}: {source}")]
    BadCoefficient {
        camera: CameraId,
        iso: u32,
        #[source]
        source: InvalidChannelNoise,
    },
    /// Дробовой член равен нулю: «фотонного шума нет» не бывает.
    #[error("камера {camera}, ISO {iso}: дробовой коэффициент канала {position:?} равен нулю")]
    ZeroShotNoise {
        camera: CameraId,
        iso: u32,
        position: QuadPosition,
    },
    /// Одна камера описана дважды.
    #[error("камера {camera} встречается в таблице больше одного раза")]
    DuplicateCamera { camera: CameraId },
}

impl CameraNoiseCurve {
    /// Кривая из точек; проверяет порядок ISO и коэффициенты каждой точки.
    pub fn new(camera: CameraId, points: Vec<IsoPoint>) -> Result<Self, TableInvariantError> {
        if points.is_empty() {
            return Err(TableInvariantError::NoPoints { camera });
        }
        for pair in points.windows(2) {
            if pair[1].iso <= pair[0].iso {
                return Err(TableInvariantError::IsoNotIncreasing {
                    camera,
                    previous: pair[0].iso,
                    next: pair[1].iso,
                });
            }
        }
        for point in &points {
            // from_channels проверяет конечность и неотрицательность и называет канал и поле.
            NoiseModel::from_channels(point.channels).map_err(|source| TableInvariantError::BadCoefficient {
                camera: camera.clone(),
                iso: point.iso,
                source,
            })?;
            if let Some(position) = QuadPosition::all()
                .into_iter()
                .find(|position| point.channels[position.index()].shot == 0.0)
            {
                return Err(TableInvariantError::ZeroShotNoise {
                    camera,
                    iso: point.iso,
                    position,
                });
            }
        }
        Ok(Self { camera, points })
    }

    /// Камера кривой.
    pub fn camera(&self) -> &CameraId {
        &self.camera
    }

    /// Точки по возрастанию ISO.
    pub fn points(&self) -> &[IsoPoint] {
        &self.points
    }

    /// Диапазон ISO точек `(минимум, максимум)`.
    pub fn iso_range(&self) -> (u32, u32) {
        (self.points[0].iso, self.points[self.points.len() - 1].iso)
    }

    /// Модель на ISO по правилам модуля.
    fn model_at(&self, iso: u32) -> TableLookup {
        let (min, max) = self.iso_range();
        if iso < min || iso > max {
            return TableLookup::IsoOutsideTable { min, max };
        }
        // Первая точка с ISO не меньше запрошенного: либо точное совпадение, либо верхняя граница отрезка.
        let upper_index = self.points.partition_point(|point| point.iso < iso);
        let upper = self.points[upper_index];
        if upper.iso == iso {
            return TableLookup::Found {
                model: model_of(upper.channels),
                fit: TableFit::ExactPoint { iso },
            };
        }
        let lower = self.points[upper_index - 1];
        let channels = std::array::from_fn(|index| interpolate_channel(lower, upper, index, iso));
        TableLookup::Found {
            model: model_of(channels),
            fit: TableFit::Interpolated {
                lower_iso: lower.iso,
                upper_iso: upper.iso,
            },
        }
    }
}

/// Модель из каналов, уже проверенных при построении кривой.
fn model_of(channels: [ChannelNoise; QuadPosition::COUNT]) -> NoiseModel {
    NoiseModel::from_validated_channels(channels)
}

/// Канал между точками: `shot` линейно по ISO, `read` линейно в лог–лог (см. модуль).
fn interpolate_channel(lower: IsoPoint, upper: IsoPoint, channel: usize, iso: u32) -> ChannelNoise {
    let (low, high) = (lower.channels[channel], upper.channels[channel]);
    let (iso, low_iso, high_iso) = (f64::from(iso), f64::from(lower.iso), f64::from(upper.iso));
    let linear_fraction = (iso - low_iso) / (high_iso - low_iso);
    let shot = low.shot + (high.shot - low.shot) * linear_fraction;
    let read = if low.read > 0.0 && high.read > 0.0 {
        let log_fraction = (iso / low_iso).ln() / (high_iso / low_iso).ln();
        (low.read.ln() + (high.read.ln() - low.read.ln()) * log_fraction).exp()
    } else {
        low.read + (high.read - low.read) * linear_fraction
    };
    ChannelNoise { shot, read }
}

/// Как модель получена из точек таблицы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableFit {
    /// ISO совпал с точкой: её коэффициенты без изменений.
    ExactPoint {
        /// ISO точки.
        iso: u32,
    },
    /// ISO между соседними точками.
    Interpolated {
        /// ISO нижней точки.
        lower_iso: u32,
        /// ISO верхней точки.
        upper_iso: u32,
    },
}

/// Ответ таблицы на (камера, ISO).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TableLookup {
    /// Модель найдена.
    Found {
        /// Модель на этом ISO.
        model: NoiseModel,
        /// Точка или интерполяция.
        fit: TableFit,
    },
    /// Такой камеры в таблице нет.
    CameraNotInTable,
    /// ISO вне диапазона точек камеры.
    IsoOutsideTable {
        /// Наименьший ISO таблицы камеры.
        min: u32,
        /// Наибольший ISO таблицы камеры.
        max: u32,
    },
}

/// Таблица шума устройства: кривые камер без повторов.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceNoiseTable {
    device: DeviceIdentity,
    provenance: TableProvenance,
    cameras: Vec<CameraNoiseCurve>,
}

impl DeviceNoiseTable {
    /// Таблица из кривых; повтор камеры — ошибка.
    pub fn new(
        device: DeviceIdentity,
        provenance: TableProvenance,
        cameras: Vec<CameraNoiseCurve>,
    ) -> Result<Self, TableInvariantError> {
        for (index, curve) in cameras.iter().enumerate() {
            if cameras[..index].iter().any(|earlier| earlier.camera == curve.camera) {
                return Err(TableInvariantError::DuplicateCamera {
                    camera: curve.camera.clone(),
                });
            }
        }
        Ok(Self {
            device,
            provenance,
            cameras,
        })
    }

    /// Устройство таблицы.
    pub fn device(&self) -> &DeviceIdentity {
        &self.device
    }

    /// Как таблица получена.
    pub fn provenance(&self) -> &TableProvenance {
        &self.provenance
    }

    /// Кривые камер в порядке файла.
    pub fn cameras(&self) -> &[CameraNoiseCurve] {
        &self.cameras
    }

    /// Ответ таблицы для камеры на ISO.
    pub fn noise_at(&self, camera: &CameraId, iso: u32) -> TableLookup {
        match self.cameras.iter().find(|curve| &curve.camera == camera) {
            Some(curve) => curve.model_at(iso),
            None => TableLookup::CameraNotInTable,
        }
    }
}

#[cfg(test)]
#[path = "table_tests.rs"]
pub(crate) mod tests;
