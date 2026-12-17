//! Запись файла датчика: показания и явные потери в порядке времени.

use std::io;
use std::path::Path;

use serde::Serialize;
use shell_contract::clock::BoottimeNanos;

use super::error::SceneWriteError;
use super::line_file::LineFileWriter;
use super::manifest::FileSeal;
use super::sensor_line::{SensorLine, SensorLoss, SensorTrackSummary, TimedSample};

#[derive(Debug)]
pub(super) struct SensorWriter {
    file_name: &'static str,
    lines: LineFileWriter,
    summary: SensorTrackSummary,
    /// Момент, с которого по последней строке потери показания снова идут: раньше него показаний быть не может.
    resumes_at: Option<BoottimeNanos>,
}

impl SensorWriter {
    pub(super) fn create(directory: &Path, file_name: &'static str) -> Result<Self, SceneWriteError> {
        Ok(Self {
            file_name,
            lines: LineFileWriter::create(directory, file_name)?,
            summary: SensorTrackSummary::default(),
            resumes_at: None,
        })
    }

    /// Отвергает время, которое нарушило бы порядок файла: по нему читатель ищет делением пополам.
    fn check_time(&self, previous: Option<BoottimeNanos>, got: BoottimeNanos) -> Result<(), SceneWriteError> {
        let conflict = previous
            .filter(|previous| got <= *previous)
            .or(self.resumes_at.filter(|resumes_at| got < *resumes_at));
        conflict.map_or(Ok(()), |previous| {
            Err(SceneWriteError::SensorOutOfOrder {
                file: self.file_name,
                previous,
                got,
            })
        })
    }

    /// Дописывает показания. Метки обязаны строго расти; нарушение отвергает всю пачку, в файл ничего не
    /// попадает.
    pub(super) fn append<Sample>(&mut self, samples: &[Sample]) -> Result<(), SceneWriteError>
    where
        Sample: TimedSample + Serialize + Copy,
    {
        let mut previous = self.summary.last;
        for sample in samples {
            self.check_time(previous, sample.time())?;
            previous = Some(sample.time());
        }
        let lines: Vec<SensorLine<Sample>> = samples.iter().copied().map(SensorLine::Sample).collect();
        self.lines.append(&lines)?;
        lines.iter().for_each(|line| self.summary.observe(line));
        Ok(())
    }

    /// Записывает, что `samples` показаний потеряно, а следующее целое пришло в `before`.
    pub(super) fn record_loss<Sample>(&mut self, before: BoottimeNanos, samples: u64) -> Result<(), SceneWriteError>
    where
        Sample: TimedSample + Serialize,
    {
        let after = self.summary.last;
        self.check_time(after, before)?;
        let line = [SensorLine::<Sample>::Lost(SensorLoss { after, before, samples })];
        self.lines.append(&line)?;
        self.summary.observe(&line[0]);
        self.resumes_at = Some(before);
        Ok(())
    }

    pub(super) fn summary(&self) -> SensorTrackSummary {
        self.summary
    }

    pub(super) fn sync(&mut self) -> io::Result<()> {
        self.lines.sync()
    }

    pub(super) fn file_seal(&self) -> FileSeal {
        self.lines.file_seal()
    }
}
