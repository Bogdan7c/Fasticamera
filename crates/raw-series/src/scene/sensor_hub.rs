//! Все датчики сцены на стороне записи: открытие, имена файлов, показания, потери, закрытие.
//!
//! Писатель сцены ничего не знает о том, сколько датчиков и какие: он отдаёт им вызовы по номеру
//! ([`SensorStreamId`]), а имена файлов и проверки живут здесь.

use std::io;
use std::path::Path;

use super::error::SceneWriteError;
use super::manifest::{FileSeal, SensorTrackRecord};
use super::sensor::{SensorDescriptor, SensorKind, SensorSample, SensorSlug, SensorStreamId};
use super::sensor_line::SensorLoss;
use super::sensor_writer::SensorWriter;

#[derive(Debug, Default)]
pub(super) struct SensorHub {
    /// Открытые датчики в порядке открытия: номер в списке — [`SensorStreamId`].
    sensors: Vec<SensorWriter>,
}

impl SensorHub {
    /// Открывает датчик: проверяет описание и повтор ДО файловой системы (отказ принять неверный вызов не должен
    /// оставлять следов и отравлять запись), затем создаёт файл.
    pub(super) fn open(
        &mut self,
        directory: &Path,
        descriptor: SensorDescriptor,
    ) -> Result<SensorStreamId, SceneWriteError> {
        descriptor.validate()?;
        let file_name = self.file_name_for(&descriptor)?;
        let id = u16::try_from(self.sensors.len())
            .map(SensorStreamId)
            .map_err(|_| SceneWriteError::TooManySensors)?;
        self.sensors
            .push(SensorWriter::create(directory, file_name, descriptor)?);
        Ok(id)
    }

    /// Имя файла: у известного вида постоянное (и второй такой датчик — ошибка), у датчика производителя — по
    /// типу платформы, со второго такого же типа с номером.
    fn file_name_for(&self, descriptor: &SensorDescriptor) -> Result<String, SceneWriteError> {
        if let Some(fixed) = descriptor.kind.fixed_file_name() {
            let is_taken = self
                .sensors
                .iter()
                .any(|sensor| sensor.descriptor().kind == descriptor.kind);
            return if is_taken {
                Err(SceneWriteError::SensorAlreadyOpened { kind: descriptor.kind })
            } else {
                Ok(fixed.to_owned())
            };
        }
        let slug = SensorSlug::from_platform_type(&descriptor.platform_string_type).ok_or_else(|| {
            super::sensor::InvalidSensorDescriptor::NoSlug {
                name: descriptor.name.clone(),
                string_type: descriptor.platform_string_type.clone(),
            }
        })?;
        let same_type = self
            .sensors
            .iter()
            .filter(|sensor| {
                sensor.descriptor().kind == SensorKind::Vendor
                    && SensorSlug::from_platform_type(&sensor.descriptor().platform_string_type).as_ref() == Some(&slug)
            })
            .count();
        Ok(slug.file_name(same_type + 1))
    }

    fn sensor_mut(&mut self, id: SensorStreamId) -> Result<&mut SensorWriter, SceneWriteError> {
        self.sensors
            .get_mut(id.position())
            .ok_or(SceneWriteError::SensorNotOpened { id })
    }

    pub(super) fn append(&mut self, id: SensorStreamId, samples: &[SensorSample]) -> Result<(), SceneWriteError> {
        self.sensor_mut(id)?.append(samples)
    }

    pub(super) fn record_loss(&mut self, id: SensorStreamId, loss: SensorLoss) -> Result<(), SceneWriteError> {
        self.sensor_mut(id)?.record_loss(loss)
    }

    /// Сбрасывает файлы всех датчиков; пытается каждый, при нескольких ошибках возвращает первую.
    pub(super) fn sync(&mut self) -> io::Result<()> {
        let mut first_error = None;
        for sensor in &mut self.sensors {
            // Каждый датчик сбрасывается, даже если соседний отказал: данные остальных должны дойти до носителя.
            if let Err(error) = sensor.sync() {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub(super) fn records(&self) -> Vec<SensorTrackRecord> {
        self.sensors.iter().map(SensorWriter::record).collect()
    }

    pub(super) fn file_seals(&self) -> Vec<FileSeal> {
        self.sensors.iter().map(SensorWriter::file_seal).collect()
    }
}
