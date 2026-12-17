//! Чтение датчиков сцены: проходом и окном по времени, без загрузки файла в память.

use std::marker::PhantomData;

use serde::de::DeserializeOwned;
use shell_contract::clock::BoottimeNanos;

use super::error::SceneReadError;
use super::line_file::{LineCursor, LineFile, OptionalFile, RawLine, find_first_at_or_after};
use super::sensor_line::{SensorLine, SensorLoss, TimedSample};

/// Как записаны строки датчика.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SensorLineFormat {
    /// Сцена: запечатанная строка с показанием или потерей.
    Sealed,
    /// Серия версии 1: голое показание.
    BareSample,
}

/// Открытый файл датчика.
#[derive(Debug, Clone)]
pub(super) struct SensorFile {
    lines: LineFile,
    format: SensorLineFormat,
}

/// Откуда берутся показания датчика.
#[derive(Debug, Clone)]
pub(super) enum SensorSource {
    Present(SensorFile),
    /// Датчик в этой записи не писали: показаний нет, и это не ошибка.
    NotRecorded,
    /// Файл был, но пропал: любой запрос — ошибка, а не «показаний нет».
    Missing {
        file: &'static str,
    },
}

impl SensorSource {
    /// Файл датчика сцены (версия 2).
    pub(super) fn of_scene(lines: OptionalFile, file: &'static str) -> Self {
        match lines {
            OptionalFile::Present(lines) => Self::Present(SensorFile::new(lines, SensorLineFormat::Sealed)),
            OptionalFile::NotCreated => Self::NotRecorded,
            OptionalFile::Missing => Self::Missing { file },
        }
    }

    /// Показания интервала и по соседу с каждой стороны.
    pub(super) fn window<Sample>(
        &self,
        from: BoottimeNanos,
        to: BoottimeNanos,
    ) -> Result<SensorWindow<Sample>, SceneReadError>
    where
        Sample: TimedSample + DeserializeOwned,
    {
        match self {
            Self::Present(file) => file.window(from, to),
            Self::NotRecorded => Ok(SensorWindow::empty()),
            Self::Missing { file } => Err(file_absent(file)),
        }
    }

    /// Все строки по порядку. У пропавшего файла единственная «строка» — ошибка.
    pub(super) fn lines<Sample>(&self) -> SensorLines<Sample> {
        let (cursor, missing) = match self {
            Self::Present(file) => return file.lines(),
            Self::NotRecorded => (None, None),
            Self::Missing { file } => (None, Some(*file)),
        };
        SensorLines {
            cursor,
            missing,
            format: SensorLineFormat::Sealed,
            sample: PhantomData,
        }
    }
}

fn file_absent(file: &str) -> SceneReadError {
    SceneReadError::FileAbsent { name: file.to_owned() }
}

/// Показания вокруг интервала `[from, to]`.
#[derive(Debug, Clone, PartialEq)]
pub struct SensorWindow<Sample> {
    /// Последнее показание раньше `from`: у датчика с памятью «последнее значение» именно оно в силе.
    pub before: Option<Sample>,
    /// Показания внутри интервала, обе границы включительно.
    pub inside: Vec<Sample>,
    /// Первое показание позже `to`.
    pub after: Option<Sample>,
}

impl<Sample> SensorWindow<Sample> {
    /// Окно файла, в котором ничего нет.
    fn empty() -> Self {
        Self {
            before: None,
            inside: Vec::new(),
            after: None,
        }
    }
}

impl SensorFile {
    pub(super) fn new(lines: LineFile, format: SensorLineFormat) -> Self {
        Self { lines, format }
    }

    /// Все строки по порядку.
    fn lines<Sample>(&self) -> SensorLines<Sample> {
        SensorLines {
            cursor: Some(self.lines.lines()),
            missing: None,
            format: self.format,
            sample: PhantomData,
        }
    }

    /// Начало строки, с которой читать окно: последнее ПОКАЗАНИЕ раньше `from`, а если таких нет — первая
    /// строка окна.
    fn window_start<Sample>(&self, from: BoottimeNanos) -> Result<u64, SceneReadError>
    where
        Sample: TimedSample + DeserializeOwned,
    {
        let find = |time: &BoottimeNanos| {
            find_first_at_or_after(&self.lines, time, |line| {
                parse_line::<Sample>(line, self.format).map(|line| line.order_key())
            })
        };
        let hit = find(&from)?;
        let Some(previous_line) = hit.previous_line else {
            return Ok(hit.first_line);
        };
        let previous = self.lines.lines_from(previous_line).next().transpose()?;
        let previous = previous.map(|line| parse_line::<Sample>(&line, self.format));
        match previous.transpose()? {
            // Перед окном стоит потеря: показание, за которым она случилась, названо в ней самой.
            Some(SensorLine::Lost(SensorLoss {
                after: Some(last_sample),
                ..
            })) => Ok(find(&last_sample)?.first_line),
            _ => Ok(previous_line),
        }
    }

    /// Показания интервала и по соседу с каждой стороны.
    fn window<Sample>(&self, from: BoottimeNanos, to: BoottimeNanos) -> Result<SensorWindow<Sample>, SceneReadError>
    where
        Sample: TimedSample + DeserializeOwned,
    {
        let mut window = SensorWindow::empty();
        for line in self.lines.lines_from(self.window_start::<Sample>(from)?) {
            // Потеря сама по себе не показание: её видно паузой между соседями.
            let SensorLine::Sample(sample) = parse_line::<Sample>(&line?, self.format)? else {
                continue;
            };
            if sample.time() < from {
                window.before = Some(sample);
            } else if sample.time() <= to {
                window.inside.push(sample);
            } else {
                window.after = Some(sample);
                break;
            }
        }
        Ok(window)
    }
}

/// Проход по строкам датчика.
#[derive(Debug)]
pub struct SensorLines<Sample> {
    /// `None` — читать нечего: датчик не писали или файл пропал.
    cursor: Option<LineCursor>,
    /// Имя пропавшего файла: о нём надо сказать один раз.
    missing: Option<&'static str>,
    format: SensorLineFormat,
    sample: PhantomData<fn() -> Sample>,
}

impl<Sample: DeserializeOwned> Iterator for SensorLines<Sample> {
    type Item = Result<SensorLine<Sample>, SceneReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(file) = self.missing.take() {
            return Some(Err(file_absent(file)));
        }
        let line = self.cursor.as_mut()?.next()?;
        Some(line.and_then(|line| parse_line(&line, self.format)))
    }
}

fn parse_line<Sample: DeserializeOwned>(
    line: &RawLine,
    format: SensorLineFormat,
) -> Result<SensorLine<Sample>, SceneReadError> {
    match format {
        SensorLineFormat::Sealed => line.unseal(),
        SensorLineFormat::BareSample => serde_json::from_slice(&line.text)
            .map(SensorLine::Sample)
            .map_err(|error| SceneReadError::Damaged {
                place: line.place.clone(),
                message: error.to_string(),
            }),
    }
}
