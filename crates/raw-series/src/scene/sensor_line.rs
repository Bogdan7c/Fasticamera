//! Строки файлов датчиков: показание или явная потеря.
//!
//! Хозяин сырых отсчётов датчиков — сцена, а не журнал (E80): журнал отдаёт записи через очередь, которая при
//! переполнении теряет их без указания времени, и видит только то, что взял стабилизатор. Здесь пишется всё,
//! что пришло с датчика, а потеря — явная строка с местом.

use serde::{Deserialize, Serialize};
use shell_contract::clock::BoottimeNanos;

use super::sensor::SensorSample;

/// Потерянные показания: между какими моментами их нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensorLoss {
    /// Последнее записанное показание; `None` — потеря до первого.
    pub after: Option<BoottimeNanos>,
    /// С какого момента показания снова идут: следующее целое — не раньше.
    pub before: BoottimeNanos,
    /// Сколько показаний вытеснено; `None` — платформа не сказала (переполнение очереди датчика числа не даёт).
    pub samples: Option<u64>,
}

/// Строка файла датчика.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "event")]
pub enum SensorLine {
    Sample(SensorSample),
    Lost(SensorLoss),
}

impl SensorLine {
    /// Время, по которому упорядочен файл. У потери это момент, когда показания снова пошли: следующая за
    /// ней строка не раньше.
    pub(crate) fn order_key(&self) -> BoottimeNanos {
        match self {
            Self::Sample(sample) => sample.time,
            Self::Lost(loss) => loss.before,
        }
    }
}

/// Итог по файлу датчика (в манифесте сцены).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensorTrackSummary {
    pub samples: u64,
    /// Сколько показаний потеряно (сумма названных чисел в строках `lost`; неназванные сюда не входят).
    pub lost_samples: u64,
    /// Сколько было строк `lost`: потеря с неизвестным числом показаний виден хотя бы здесь.
    pub loss_events: u64,
    pub first: Option<BoottimeNanos>,
    pub last: Option<BoottimeNanos>,
    /// Самая длинная пауза между соседними показаниями, нс.
    pub largest_gap_nanos: Option<u64>,
}

impl SensorTrackSummary {
    /// Учитывает следующую строку. Порядок меток проверяет вызывающий.
    pub(crate) fn observe(&mut self, line: &SensorLine) {
        let time = match line {
            SensorLine::Sample(sample) => sample.time,
            SensorLine::Lost(loss) => {
                self.lost_samples += loss.samples.unwrap_or(0);
                self.loss_events += 1;
                return;
            }
        };
        if let Some(previous) = self.last {
            let gap = u64::try_from(time.as_nanos().saturating_sub(previous.as_nanos())).unwrap_or(0);
            self.largest_gap_nanos = Some(self.largest_gap_nanos.map_or(gap, |largest| largest.max(gap)));
        }
        self.first = self.first.or(Some(time));
        self.last = Some(time);
        self.samples += 1;
    }
}
