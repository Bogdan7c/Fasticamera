//! Гироскоп серии: сводка для манифеста и расчёт покрытия интервала времени.
//!
//! Покрытие — не «есть ли хоть одно показание», а «нет ли в интервале дыры длиннее допуска»:
//! шумодав использует гироскоп для оценки смаза и сдвига, и дыра посреди кадра — это потеря
//! данных, которую нужно назвать с местом (между какими моментами нет показаний).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::GyroSample;

/// Допуск покрытия: самая длинная пауза между показаниями, которая ещё не считается дырой.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GyroPolicy {
    pub max_gap: Duration,
}

impl Default for GyroPolicy {
    /// 10 мс: гироскоп телефона даёт 400 Гц (2,5 мс), запас — четыре пропущенных показания.
    fn default() -> Self {
        Self {
            max_gap: Duration::from_millis(10),
        }
    }
}

/// Покрыт ли интервал показаниями.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum GyroCoverage {
    /// Дыр длиннее допуска нет.
    Full,
    /// Есть дыра: показаний нет между `missing_from` и `missing_to`.
    Gap {
        missing_from: BoottimeNanos,
        missing_to: BoottimeNanos,
    },
    /// В интервале нет ни одного показания.
    NoData,
}

/// Показания интервала и покрытие.
#[derive(Debug, Clone, PartialEq)]
pub struct GyroSlice {
    /// Показания с меткой в `[from, to]` включительно, по возрастанию времени.
    pub samples: Vec<GyroSample>,
    pub coverage: GyroCoverage,
}

/// Сводка по гироскопу серии (в манифесте).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GyroSummary {
    pub samples: u64,
    pub first: Option<BoottimeNanos>,
    pub last: Option<BoottimeNanos>,
    /// Самая длинная пауза между соседними показаниями, нс.
    pub largest_gap_nanos: Option<u64>,
}

impl GyroSummary {
    /// Учитывает следующее показание. Порядок меток проверяет писатель, здесь он предполагается.
    pub(crate) fn observe(&mut self, time: BoottimeNanos) {
        if let Some(previous) = self.last {
            let gap = u64::try_from(time.as_nanos().saturating_sub(previous.as_nanos())).unwrap_or(0);
            self.largest_gap_nanos = Some(self.largest_gap_nanos.map_or(gap, |largest| largest.max(gap)));
        }
        if self.first.is_none() {
            self.first = Some(time);
        }
        self.last = Some(time);
        self.samples += 1;
    }
}

/// Показания интервала `[from, to]` из отсортированного по времени списка `all_samples`.
pub fn slice_between(
    all_samples: &[GyroSample],
    from: BoottimeNanos,
    to: BoottimeNanos,
    policy: GyroPolicy,
) -> GyroSlice {
    let start = all_samples.partition_point(|sample| sample.time < from);
    let end = all_samples.partition_point(|sample| sample.time <= to);
    let inside = &all_samples[start..end.max(start)];
    // Соседи вне интервала: они «держат» края — показание за 2 мс до `from` закрывает начало.
    let before = start.checked_sub(1).map(|index| all_samples[index].time);
    let after = all_samples.get(end).map(|sample| sample.time);

    let max_gap_nanos = i64::try_from(policy.max_gap.as_nanos()).unwrap_or(i64::MAX);
    let coverage = if inside.is_empty() {
        coverage_without_inside(before, after, max_gap_nanos)
    } else {
        coverage_with_inside(inside, before, after, from, to, max_gap_nanos)
    };
    GyroSlice {
        samples: inside.to_vec(),
        coverage,
    }
}

/// В интервале нет показаний: он «покрыт» только если оба соседа рядом друг с другом (точечный запрос).
fn coverage_without_inside(
    before: Option<BoottimeNanos>,
    after: Option<BoottimeNanos>,
    max_gap_nanos: i64,
) -> GyroCoverage {
    match (before, after) {
        (Some(before), Some(after)) if after.as_nanos() - before.as_nanos() <= max_gap_nanos => GyroCoverage::Full,
        _ => GyroCoverage::NoData,
    }
}

fn coverage_with_inside(
    inside: &[GyroSample],
    before: Option<BoottimeNanos>,
    after: Option<BoottimeNanos>,
    from: BoottimeNanos,
    to: BoottimeNanos,
    max_gap_nanos: i64,
) -> GyroCoverage {
    // Цепочка меток от края до края: сосед до интервала (или сам `from`, если соседа нет),
    // показания внутри, сосед после (или сам `to`).
    let mut times: Vec<BoottimeNanos> = Vec::with_capacity(inside.len() + 2);
    times.push(before.unwrap_or(from));
    times.extend(inside.iter().map(|sample| sample.time));
    times.push(after.unwrap_or(to));
    for pair in times.windows(2) {
        let (earlier, later) = (pair[0], pair[1]);
        if later.as_nanos() - earlier.as_nanos() > max_gap_nanos {
            return GyroCoverage::Gap {
                missing_from: earlier,
                missing_to: later,
            };
        }
    }
    GyroCoverage::Full
}

#[cfg(test)]
mod tests {
    use shell_contract::motion::AngularVelocity;

    use super::*;

    fn sample(time_ms: i64) -> GyroSample {
        GyroSample {
            time: BoottimeNanos::from_nanos(time_ms * 1_000_000),
            velocity: AngularVelocity {
                x_rad_per_s: 0.0,
                y_rad_per_s: 0.0,
                z_rad_per_s: 0.0,
            },
        }
    }

    fn at(time_ms: i64) -> BoottimeNanos {
        BoottimeNanos::from_nanos(time_ms * 1_000_000)
    }

    /// 400 Гц с 0 по 100 мс, кроме выкинутых отсчётов.
    fn stream_without(hole: std::ops::Range<i64>) -> Vec<GyroSample> {
        (0..=40)
            .map(|step| step * 5 / 2) // 0, 2, 5, 7, 10 …: шаг 2,5 мс округлён до целых мс
            .filter(|time_ms| !hole.contains(time_ms))
            .map(sample)
            .collect()
    }

    #[test]
    fn dense_stream_covers_the_interval_fully() {
        let slice = slice_between(&stream_without(0..0), at(20), at(60), GyroPolicy::default());
        assert_eq!(slice.coverage, GyroCoverage::Full);
        assert!(slice.samples.iter().all(|s| s.time >= at(20) && s.time <= at(60)));
        assert!(!slice.samples.is_empty());
    }

    #[test]
    fn hole_in_the_middle_is_reported_with_its_place() {
        // Выбито 30..70 мс: между показаниями 27 и 70 нет данных.
        let slice = slice_between(&stream_without(28..70), at(10), at(90), GyroPolicy::default());
        match slice.coverage {
            GyroCoverage::Gap {
                missing_from,
                missing_to,
            } => {
                assert!(missing_from <= at(28) && missing_from >= at(25));
                assert!(missing_to >= at(70) && missing_to <= at(72));
            }
            other => panic!("ожидалась дыра, получено {other:?}"),
        }
    }

    #[test]
    fn interval_before_the_first_sample_has_a_gap_at_the_start() {
        let samples: Vec<GyroSample> = (50..=100).step_by(2).map(sample).collect();
        let slice = slice_between(&samples, at(10), at(80), GyroPolicy::default());
        assert_eq!(
            slice.coverage,
            GyroCoverage::Gap {
                missing_from: at(10),
                missing_to: at(50)
            }
        );
    }

    #[test]
    fn interval_without_any_sample_is_no_data() {
        assert_eq!(
            slice_between(&[], at(0), at(10), GyroPolicy::default()).coverage,
            GyroCoverage::NoData
        );
        let far_away = vec![sample(500), sample(502)];
        let slice = slice_between(&far_away, at(0), at(10), GyroPolicy::default());
        assert_eq!(slice.coverage, GyroCoverage::NoData);
        assert!(slice.samples.is_empty());
    }

    #[test]
    fn summary_tracks_first_last_and_largest_gap() {
        let mut summary = GyroSummary::default();
        for time_ms in [10, 12, 30, 32] {
            summary.observe(at(time_ms));
        }
        assert_eq!(summary.samples, 4);
        assert_eq!(summary.first, Some(at(10)));
        assert_eq!(summary.last, Some(at(32)));
        assert_eq!(summary.largest_gap_nanos, Some(18_000_000));
    }
}
