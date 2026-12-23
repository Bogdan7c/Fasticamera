//! Допуски, которые судят не одно число, а целое на КАДРЕ: матрицу совмещения по углам, сводку суммой (долей от
//! суммы или от числа ячеек сетки), плитки кадра долей за порогом.
//!
//! Правило такого вида называет КОНТЕЙНЕР поля (список или матрицу), а не его элементы. Воротами служат только меры
//! кадра. Меры за всю сцену ([`SceneNotes`]) — справочные строки отчёта: вердикт от них не зависит.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use super::tolerances::Allowance;

/// Что о кадре известно помимо самой записи.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct FrameFacts {
    /// Ячеек сетки шумодава; `None` — сводок совмещения по времени в журнале нет.
    pub(super) cells: Option<u64>,
    /// Кадров в памяти шумодава на этом кадре.
    pub(super) frames_held: Option<u64>,
}

/// Суд одного значения (списка, матрицы): `None` — в допуске.
pub(super) fn judge_value(
    allowance: Allowance,
    phone: &Value,
    port: &Value,
    facts: FrameFacts,
) -> Option<(String, f64)> {
    if phone == port {
        return None;
    }
    let unreadable = |why: &str| Some((why.to_owned(), f64::INFINITY));
    match allowance {
        Allowance::Corners {
            limit_px,
            width,
            height,
        } => {
            let Some(shift) = corner_shift(phone, port, width, height) else {
                return unreadable("точно");
            };
            (shift > limit_px).then(|| {
                (
                    format!("углы кадра ±{limit_px} px (вышло {shift:.4})"),
                    shift / limit_px,
                )
            })
        }
        Allowance::FrameSum {
            relative,
            rounding_tie_at,
        } => {
            let Some((left, right)) = sum(phone).zip(sum(port)) else {
                return unreadable("точно");
            };
            // Ничья округления веса: каждая ячейка вправе округлить свой квант в другую сторону.
            if facts.frames_held.is_some() && facts.frames_held == rounding_tie_at {
                let Some(cells) = facts.cells else {
                    return unreadable("число ячеек сетки неизвестно: точно");
                };
                // Обычный допуск кадра в движении бывает шире кванта на ячейку: ничья его не сужает.
                let limit = (relative * left.abs().max(right.abs())).max(cells as f64);
                return beyond(
                    left,
                    right,
                    limit,
                    "ничья округления веса: квант на ячейку или обычный допуск",
                );
            }
            let limit = relative * left.abs().max(right.abs());
            beyond(left, right, limit, &format!("сумма кадра ±{relative:e} доли"))
        }
        Allowance::FrameCells { share } => {
            let Some((left, right)) = sum(phone).zip(sum(port)) else {
                return unreadable("точно");
            };
            let Some(cells) = facts.cells else {
                return (left != right).then(|| ("число ячеек сетки неизвестно: точно".to_owned(), f64::INFINITY));
            };
            beyond(
                left,
                right,
                share * cells as f64,
                &format!("сумма кадра ±{share:e} от ячеек сетки"),
            )
        }
        _ => unreadable("точно"),
    }
}

fn beyond(left: f64, right: f64, limit: f64, words: &str) -> Option<(String, f64)> {
    let difference = (left - right).abs();
    (difference > limit).then(|| (format!("{words} (вышло {left} и {right})"), difference / limit))
}

/// Значения одного поля за сцену.
#[derive(Debug, Clone, Default)]
struct Series {
    phone_total: f64,
    port_total: f64,
    differences: Vec<f64>,
    /// Что копится: суммы кадра (есть сумма за сцену) или отдельные значения (плитки, числа).
    summed: bool,
    limit: Option<f64>,
}

/// Справочные меры за сцену по полям.
#[derive(Debug, Clone, Default)]
pub(super) struct SceneNotes {
    series: BTreeMap<String, Series>,
}

/// Справочная строка одного поля: воротами не служит.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneReference {
    /// `вид.путь`.
    pub field: String,
    /// Разница сумм за сцену, доля от большей; `null` — поле не суммируется.
    pub scene_relative: Option<f64>,
    /// Наибольшая разница кадра (плитки, числа).
    pub max_difference: f64,
    /// 99-й процентиль разницы отдельных значений.
    pub p99_difference: Option<f64>,
    /// Доля значений за порогом правила за всю сцену.
    pub share_over_limit: Option<f64>,
}

impl SceneNotes {
    /// Сумма (или крайнее значение) кадра обеих сторон.
    pub(super) fn frame_total(&mut self, name: &str, phone: f64, port: f64, summed: bool) {
        let series = self.series.entry(name.to_owned()).or_default();
        series.phone_total += phone;
        series.port_total += port;
        series.differences.push((phone - port).abs());
        series.summed = summed;
    }

    /// Разница одного значения (плитки, числа).
    pub(super) fn single(&mut self, name: &str, difference: f64, limit: Option<f64>) {
        let series = self.series.entry(name.to_owned()).or_default();
        series.differences.push(difference);
        series.limit = limit;
    }

    /// Строки по полям, где стороны различаются.
    pub(super) fn lines(&self) -> Vec<SceneReference> {
        self.series
            .iter()
            .filter_map(|(field, series)| {
                let mut sorted = series.differences.clone();
                sorted.sort_by(f64::total_cmp);
                let max_difference = *sorted.last()?;
                if max_difference == 0.0 {
                    return None;
                }
                let larger = series.phone_total.abs().max(series.port_total.abs());
                let scene_relative =
                    (series.summed && larger > 0.0).then(|| (series.phone_total - series.port_total).abs() / larger);
                let p99_difference = (!series.summed).then(|| sorted[(sorted.len() - 1) * 99 / 100]);
                let share_over_limit = series
                    .limit
                    .map(|limit| sorted.iter().filter(|one| **one > limit).count() as f64 / sorted.len() as f64);
                Some(SceneReference {
                    field: field.clone(),
                    scene_relative,
                    max_difference,
                    p99_difference,
                    share_over_limit,
                })
            })
            .collect()
    }
}

/// Сумма списка чисел (или само число).
pub(super) fn sum(value: &Value) -> Option<f64> {
    match value {
        Value::Array(items) => items.iter().map(Value::as_f64).sum(),
        other => other.as_f64(),
    }
}

/// Крайнее (наибольшее) число списка (или само число).
pub(super) fn largest(value: &Value) -> Option<f64> {
    match value {
        Value::Array(items) => items.iter().filter_map(Value::as_f64).max_by(f64::total_cmp),
        other => other.as_f64(),
    }
}

/// Наибольшая разница числа или чисел списка по местам.
pub(super) fn distance(phone: &Value, port: &Value) -> Option<f64> {
    match (phone, port) {
        (Value::Array(phone), Value::Array(port)) if phone.len() == port.len() => phone
            .iter()
            .zip(port)
            .try_fold(0.0_f64, |worst, (phone, port)| Some(worst.max(distance(phone, port)?))),
        _ => Some((phone.as_f64()? - port.as_f64()?).abs()),
    }
}

/// Наибольшее расстояние между тем, куда две матрицы переносят четыре угла кадра `width × height`.
fn corner_shift(phone: &Value, port: &Value, width: f64, height: f64) -> Option<f64> {
    let matrix = |value: &Value| -> Option<[[f64; 3]; 3]> { serde_json::from_value(value.clone()).ok() };
    let (phone, port) = (matrix(phone)?, matrix(port)?);
    let project = |matrix: &[[f64; 3]; 3], x: f64, y: f64| {
        let row = |row: usize| matrix[row][0] * x + matrix[row][1] * y + matrix[row][2];
        (row(0) / row(2), row(1) / row(2))
    };
    let mut worst = 0.0_f64;
    for (x, y) in [(0.0, 0.0), (width, 0.0), (0.0, height), (width, height)] {
        let (one, other) = (project(&phone, x, y), project(&port, x, y));
        let shift = (one.0 - other.0).hypot(one.1 - other.1);
        // Вырожденная матрица даёт не число: это не «совпали».
        if !shift.is_finite() {
            return None;
        }
        worst = worst.max(shift);
    }
    Some(worst)
}
