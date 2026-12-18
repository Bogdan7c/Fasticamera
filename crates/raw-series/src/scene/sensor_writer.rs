//! Запись файла одного датчика: показания и явные потери в порядке времени.

use std::io;
use std::path::Path;

use shell_contract::clock::BoottimeNanos;

use super::error::SceneWriteError;
use super::line_file::LineFileWriter;
use super::manifest::{FileSeal, SensorTrackRecord};
use super::sensor::{SensorDescriptor, SensorSample};
use super::sensor_line::{SensorLine, SensorLoss, SensorTrackSummary};

#[derive(Debug)]
pub(super) struct SensorWriter {
    file_name: String,
    descriptor: SensorDescriptor,
    lines: LineFileWriter,
    summary: SensorTrackSummary,
    /// Момент, с которого по последней строке потери показания снова идут: раньше него показаний быть не может.
    resumes_at: Option<BoottimeNanos>,
}

impl SensorWriter {
    pub(super) fn create(
        directory: &Path,
        file_name: String,
        descriptor: SensorDescriptor,
    ) -> Result<Self, SceneWriteError> {
        Ok(Self {
            lines: LineFileWriter::create(directory, &file_name)?,
            file_name,
            descriptor,
            summary: SensorTrackSummary::default(),
            resumes_at: None,
        })
    }

    /// Как датчик назван в ошибках: имя из платформы и файл.
    fn label(&self) -> String {
        format!("{} ({})", self.descriptor.name, self.file_name)
    }

    /// Отвергает время, которое нарушило бы порядок файла: по нему читатель ищет делением пополам.
    fn check_time(&self, previous: Option<BoottimeNanos>, got: BoottimeNanos) -> Result<(), SceneWriteError> {
        let conflict = previous
            .filter(|previous| got <= *previous)
            .or(self.resumes_at.filter(|resumes_at| got < *resumes_at));
        conflict.map_or(Ok(()), |previous| {
            Err(SceneWriteError::SensorOutOfOrder {
                sensor: self.label(),
                previous,
                got,
            })
        })
    }

    /// Проверяет показание целиком: число значений по описанию и каждое значение — число. JSON не умеет
    /// `NaN` и бесконечность: молча они превратились бы в `null`, и сцену нельзя было бы прочитать.
    fn check_values(&self, sample: &SensorSample) -> Result<(), SceneWriteError> {
        let values = sample.values.as_slice();
        if values.len() != usize::from(self.descriptor.value_count) {
            return Err(SceneWriteError::SensorValueCountMismatch {
                sensor: self.label(),
                expected: self.descriptor.value_count,
                got: values.len(),
                time: sample.time,
            });
        }
        if values.iter().any(|value| !value.is_finite()) {
            return Err(SceneWriteError::SensorValueNotFinite {
                sensor: self.label(),
                time: sample.time,
            });
        }
        Ok(())
    }

    /// Дописывает показания. Метки обязаны строго расти, значения — быть числами; нарушение отвергает всю
    /// пачку, в файл ничего не попадает.
    pub(super) fn append(&mut self, samples: &[SensorSample]) -> Result<(), SceneWriteError> {
        let mut previous = self.summary.last;
        for sample in samples {
            self.check_values(sample)?;
            self.check_time(previous, sample.time)?;
            previous = Some(sample.time);
        }
        let lines: Vec<SensorLine> = samples.iter().copied().map(SensorLine::Sample).collect();
        self.lines.append(&lines)?;
        lines.iter().for_each(|line| self.summary.observe(line));
        Ok(())
    }

    /// Записывает потерю. `after` обязан называть последнее записанное показание: по нему читатель находит
    /// сосед слева, и чужое значение увело бы его не туда.
    pub(super) fn record_loss(&mut self, loss: SensorLoss) -> Result<(), SceneWriteError> {
        if loss.after != self.summary.last {
            return Err(SceneWriteError::SensorLossAfterMismatch {
                sensor: self.label(),
                recorded_last: self.summary.last,
                got: loss.after,
            });
        }
        self.check_time(self.summary.last, loss.before)?;
        let line = [SensorLine::Lost(loss)];
        self.lines.append(&line)?;
        self.summary.observe(&line[0]);
        self.resumes_at = Some(loss.before);
        Ok(())
    }

    pub(super) fn descriptor(&self) -> &SensorDescriptor {
        &self.descriptor
    }

    pub(super) fn sync(&mut self) -> io::Result<()> {
        self.lines.sync()
    }

    pub(super) fn file_seal(&self) -> FileSeal {
        self.lines.file_seal()
    }

    /// Строка датчика для итогового манифеста.
    pub(super) fn record(&self) -> SensorTrackRecord {
        SensorTrackRecord {
            file: self.file_name.clone(),
            description: self.descriptor.clone(),
            summary: self.summary,
        }
    }
}
