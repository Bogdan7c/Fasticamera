//! Общий пул сырых отсчётов гироскопа из записей `gyro_samples`.
//!
//! Отсчёты пишутся ровно один раз за журнал и не знают, какому экземпляру стабилизатора достались: у записи нет
//! поля `instance`. Поэтому пул один, а у каждого повторяемого экземпляра свой курсор: он отдаёт стабилизатору
//! отсчёты до «высокой воды» кадра, каждый ровно один раз.

use frame_journal::record::GyroSample;
use serde::Serialize;

/// Дыра во времени между соседними отсчётами пула.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GyroHole {
    /// Время отсчёта перед дырой, нс.
    pub from_ns: i64,
    /// Время отсчёта после дыры, нс.
    pub to_ns: i64,
}

/// Отсчёты журнала по возрастанию времени.
#[derive(Debug, Clone, Default)]
pub struct GyroPool {
    samples: Vec<GyroSample>,
}

/// Сколько отсчётов пула уже отдано одному экземпляру.
#[derive(Debug, Clone, Copy, Default)]
pub struct GyroCursor {
    next: usize,
}

impl GyroPool {
    /// Пул из отсчётов в порядке файла. Сортировка устойчивая: журнал и так пишет отсчёты по времени, а
    /// курсору нужен строгий порядок.
    pub fn new(mut samples: Vec<GyroSample>) -> Self {
        samples.sort_by_key(|sample| sample.t_ns);
        Self { samples }
    }

    /// Сколько отсчётов в пуле.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Пуст ли пул.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Время первого отсчёта журнала, нс.
    pub fn first_ns(&self) -> Option<i64> {
        self.samples.first().map(|sample| sample.t_ns)
    }

    /// Ещё не отданные курсору отсчёты со временем не позже `high_water_ns`; курсор продвигается за них.
    pub fn take_until(&self, cursor: &mut GyroCursor, high_water_ns: i64) -> &[GyroSample] {
        let rest = &self.samples[cursor.next..];
        let count = rest.partition_point(|sample| sample.t_ns <= high_water_ns);
        let taken = &rest[..count];
        cursor.next += count;
        taken
    }

    /// Дыры шире `min_spacing_ns` между соседними отсчётами (так же, как стабилизатор ищет дыру в окне кадра:
    /// допуск — `max_gyro_gap` из его настроек).
    pub fn holes_wider_than(&self, min_spacing_ns: i64) -> Vec<GyroHole> {
        self.samples
            .windows(2)
            .filter(|pair| pair[1].t_ns.saturating_sub(pair[0].t_ns) > min_spacing_ns)
            .map(|pair| GyroHole {
                from_ns: pair[0].t_ns,
                to_ns: pair[1].t_ns,
            })
            .collect()
    }
}
