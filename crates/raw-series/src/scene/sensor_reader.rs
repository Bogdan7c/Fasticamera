//! Чтение датчиков сцены: проходом и окном по времени, без загрузки файла в память.

use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::GyroSample;

use super::error::SceneReadError;
use super::line_file::{LineCursor, LineFile, OptionalFile, RawLine, find_first_at_or_after};
use super::sensor::{SensorDescriptor, SensorKind, SensorSample};
use super::sensor_line::{SensorLine, SensorLoss, SensorTrackSummary};
use super::sensor_typed::sample_of_gyro;

/// Датчик сцены, как его видит читатель.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneSensor {
    /// Файл показаний в каталоге сцены.
    pub file: String,
    pub kind: SensorKind,
    /// Описание из платформы; `None` — сцена без итога или серия версии 1: описание пишется в итоговый манифест.
    pub description: Option<SensorDescriptor>,
    /// Итог по показаниям; `None` — по той же причине.
    pub summary: Option<SensorTrackSummary>,
}

/// Датчик вместе с источником его показаний.
#[derive(Debug, Clone)]
pub(super) struct SensorEntry {
    pub info: SceneSensor,
    pub source: SensorSource,
}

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
        file: String,
    },
}

impl SensorSource {
    /// Файл датчика сцены (версия 2).
    pub(super) fn of_scene(lines: OptionalFile, file: &str) -> Self {
        match lines {
            OptionalFile::Present(lines) => Self::Present(SensorFile::new(lines, SensorLineFormat::Sealed)),
            OptionalFile::NotCreated => Self::NotRecorded,
            OptionalFile::Missing => Self::Missing { file: file.to_owned() },
        }
    }

    /// Показания интервала и по соседу с каждой стороны.
    pub(super) fn window(
        &self,
        from: BoottimeNanos,
        to: BoottimeNanos,
    ) -> Result<SensorWindow<SensorSample>, SceneReadError> {
        match self {
            Self::Present(file) => file.window(from, to),
            Self::NotRecorded => Ok(SensorWindow::empty()),
            Self::Missing { file } => Err(file_absent(file)),
        }
    }

    /// Все строки по порядку. У пропавшего файла единственная «строка» — ошибка.
    pub(super) fn lines(&self) -> SensorLines {
        let (cursor, missing) = match self {
            Self::Present(file) => return file.lines(),
            Self::NotRecorded => (None, None),
            Self::Missing { file } => (None, Some(file.clone())),
        };
        SensorLines {
            cursor,
            missing,
            format: SensorLineFormat::Sealed,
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

    /// То же окно с показаниями другого вида (например, гироскопа вместо общих чисел).
    pub(super) fn map<Other, Error>(
        self,
        mut convert: impl FnMut(Sample) -> Result<Other, Error>,
    ) -> Result<SensorWindow<Other>, Error> {
        Ok(SensorWindow {
            before: self.before.map(&mut convert).transpose()?,
            inside: self.inside.into_iter().map(&mut convert).collect::<Result<_, _>>()?,
            after: self.after.map(&mut convert).transpose()?,
        })
    }
}

impl SensorFile {
    pub(super) fn new(lines: LineFile, format: SensorLineFormat) -> Self {
        Self { lines, format }
    }

    /// Все строки по порядку.
    fn lines(&self) -> SensorLines {
        SensorLines {
            cursor: Some(self.lines.lines()),
            missing: None,
            format: self.format,
        }
    }

    /// Начало строки, с которой читать окно: последнее ПОКАЗАНИЕ раньше `from`, а если таких нет — первая
    /// строка окна.
    fn window_start(&self, from: BoottimeNanos) -> Result<u64, SceneReadError> {
        let find = |time: &BoottimeNanos| {
            find_first_at_or_after(&self.lines, time, |line| {
                parse_line(line, self.format).map(|line| line.order_key())
            })
        };
        let hit = find(&from)?;
        let Some(previous_line) = hit.previous_line else {
            return Ok(hit.first_line);
        };
        let previous = self.lines.lines_from(previous_line).next().transpose()?;
        let previous = previous.map(|line| parse_line(&line, self.format));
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
    fn window(&self, from: BoottimeNanos, to: BoottimeNanos) -> Result<SensorWindow<SensorSample>, SceneReadError> {
        let mut window = SensorWindow::empty();
        for line in self.lines.lines_from(self.window_start(from)?) {
            // Потеря сама по себе не показание: её видно паузой между соседями.
            let SensorLine::Sample(sample) = parse_line(&line?, self.format)? else {
                continue;
            };
            if sample.time < from {
                window.before = Some(sample);
            } else if sample.time <= to {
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
pub struct SensorLines {
    /// `None` — читать нечего: датчик не писали или файл пропал.
    cursor: Option<LineCursor>,
    /// Имя пропавшего файла: о нём надо сказать один раз.
    missing: Option<String>,
    format: SensorLineFormat,
}

impl Iterator for SensorLines {
    type Item = Result<SensorLine, SceneReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(file) = self.missing.take() {
            return Some(Err(file_absent(&file)));
        }
        let line = self.cursor.as_mut()?.next()?;
        Some(line.and_then(|line| parse_line(&line, self.format)))
    }
}

fn parse_line(line: &RawLine, format: SensorLineFormat) -> Result<SensorLine, SceneReadError> {
    match format {
        SensorLineFormat::Sealed => line.unseal(),
        SensorLineFormat::BareSample => {
            let gyro: GyroSample = serde_json::from_slice(&line.text).map_err(|error| SceneReadError::Damaged {
                place: line.place.clone(),
                message: error.to_string(),
            })?;
            Ok(SensorLine::Sample(sample_of_gyro(&gyro)))
        }
    }
}
