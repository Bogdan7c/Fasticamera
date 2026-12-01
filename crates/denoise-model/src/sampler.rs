//! Выборка истории только по своему цвету — CPU-двойник будущей выборки в GLSL.
//!
//! # Подсетка цвета
//! Отсчёты одной позиции квадрата 2×2 (одного цвета; два зелёных — разные позиции) образуют
//! подсетку с шагом 2. Для отсчёта цели с чётностью `(px, py)` перенесённая точка `p` (непрерывные
//! координаты плоскости, центр отсчёта `(x, y)` — `(x + 0.5, y + 0.5)`) переводится в координату
//! подсетки:
//! ```text
//! s = (p − 0.5 − px) / 2      — узел k подсетки — отсчёт плоскости 2k + px
//! ```
//! Интерполяция идёт только между узлами этой подсетки, поэтому цвета не смешиваются ни при
//! каком переносе. Чётность берётся у отсчёта ЦЕЛИ: перенос на нечётное число пикселей читает
//! узлы того же цвета, ближайшие к точке, а не соседей другого цвета.
//!
//! # Край и действительность
//! * Точка вне отрезка узлов `[0, n − 1]` по любой оси — памяти нет (`None`).
//! * Catmull–Rom у края берёт крайние узлы повторно (узел за краем = крайний узел).
//! * Если хоть один узел с ненулевым весом не имеет памяти (`count = 0`), памяти нет: значение
//!   такого узла — мусор, подмешивать его нельзя.
//! * Ось с нулевой дробной частью читается точно (одним узлом), без умножения на веса: тождество и
//!   сдвиг на целое число узлов дают значение бит-в-бит.
//!
//! # Карта накопления
//! Число кадров в перенесённой точке — счёт БЛИЖАЙШЕГО узла подсетки (того, к которому ближе точка по каждой оси; это
//! всегда узел с ненулевым весом), значение при этом интерполируется выбранным способом. Интерполировать счёт теми же
//! весами нельзя: у Catmull–Rom есть отрицательные веса, число «перелетело» бы за узлы (в том числе выше предела).
//!
//! Прежнее правило — НАИМЕНЬШИЙ счёт среди узлов с весом — раздувало любой отсчёт со сброшенной памятью (выброс шума,
//! счёт 1) на след выборки: каждый сосед, чей след его накрывает, получал его счёт, на следующем кадре — их соседи. Рост
//! на один след за кадр (у Catmull–Rom 4×4 узла подсетки = 8×8 пикселей), а восстановление — только +1 за кадр: по
//! кадру росли квадраты 40–50 px (серия владельца `20261130-071016_cam2`, сессия 05, пакет I). Счёт ближайшего узла
//! переносит сброс ровно туда, куда переехал сам отсчёт, и никуда больше.
//!
//! Метка насыщения собирается по-прежнему: хоть один насыщенный узел с весом — история насыщена (подмешан неизвестный
//! сигнал). Это не раздувается: недоверенная история даёт отсчёту цели «только текущий» со счётом 1, а метку
//! записываемой памяти решают только текущий отсчёт и записанное значение (`driver::written_saturation`), не история.
//! Так же не раздувается «узел с весом без памяти (`count = 0`) — памяти нет»: такой отсчёт начинает память со счётом 1.

use crate::alignment::{PlanePoint, PlaneTransform};
use crate::clip::SensorSaturation;
use crate::memory::TemporalMemory;
use crate::params::HistorySampler;

/// История в точке отсчёта цели.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HistorySample {
    /// Значение памяти (её единицы: линейный сигнал при опорной экспозиции).
    pub value: f32,
    /// Сколько кадров в памяти здесь (≥ 1).
    pub count: f32,
    /// Насыщена, если насыщен хоть один узел с ненулевым весом (подмешан неизвестный сигнал).
    pub saturation: SensorSaturation,
}

/// Откуда читать историю для отсчёта цели.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HistoryWarp {
    /// Без переноса: отсчёт цели читается из того же места памяти.
    Identity,
    /// Перенос модуля движения.
    Transform(PlaneTransform),
}

/// Один узел оси с весом.
#[derive(Debug, Clone, Copy)]
struct AxisTap {
    index: u32,
    weight: f64,
}

/// Узлы одной оси: от 1 (точное попадание, ближайший) до 4 (Catmull–Rom), и узел, ближайший к точке (из него
/// берётся счёт кадров, см. модуль).
#[derive(Debug, Clone, Copy)]
struct AxisTaps {
    taps: [AxisTap; 4],
    len: usize,
    nearest: u32,
}

impl AxisTaps {
    fn single(index: u32) -> Self {
        Self {
            taps: [AxisTap { index, weight: 1.0 }; 4],
            len: 1,
            nearest: index,
        }
    }

    fn as_slice(&self) -> &[AxisTap] {
        &self.taps[..self.len]
    }
}

/// История для отсчёта цели `(x, y)`: значения, карта накопления и метки насыщения памяти
/// читаются по переносу `warp` способом `sampler`. `None` — памяти в этой точке нет.
pub fn sample_history(
    memory: &TemporalMemory,
    warp: HistoryWarp,
    sampler: HistorySampler,
    x: u32,
    y: u32,
) -> Option<HistorySample> {
    let geometry = memory.geometry();
    let (taps_x, taps_y) = match warp {
        HistoryWarp::Identity => (AxisTaps::single(x), AxisTaps::single(y)),
        HistoryWarp::Transform(transform) => {
            let point = transform.map(PlanePoint::sample_centre(x, y))?;
            let taps_x = axis_taps(point.x, x % 2, geometry.width(), sampler)?;
            let taps_y = axis_taps(point.y, y % 2, geometry.height(), sampler)?;
            (taps_x, taps_y)
        }
    };
    gather(memory, &taps_x, &taps_y)
}

/// Сложить узлы обеих осей: значение по весам, число кадров — у ближайшего узла, насыщение — если насыщен хоть один
/// узел с весом ≠ 0; узел с весом без памяти — памяти нет.
fn gather(memory: &TemporalMemory, taps_x: &AxisTaps, taps_y: &AxisTaps) -> Option<HistorySample> {
    let (values, counts, saturation) = (memory.linear_values(), memory.counts(), memory.saturation());
    // Точное попадание: значение как есть, без арифметики (сохраняет и −0.0).
    if let ([only_x], [only_y]) = (taps_x.as_slice(), taps_y.as_slice()) {
        let count = counts.count(only_x.index, only_y.index);
        return (count > 0.0).then(|| HistorySample {
            value: values.value(only_x.index, only_y.index),
            count,
            saturation: saturation.saturation(only_x.index, only_y.index),
        });
    }
    let mut value = 0.0f64;
    let mut any_saturated = SensorSaturation::Unsaturated;
    for tap_y in taps_y.as_slice() {
        for tap_x in taps_x.as_slice() {
            let weight = tap_x.weight * tap_y.weight;
            if weight == 0.0 {
                continue;
            }
            let tap_count = counts.count(tap_x.index, tap_y.index);
            if tap_count <= 0.0 {
                return None;
            }
            if saturation.saturation(tap_x.index, tap_y.index) == SensorSaturation::Saturated {
                any_saturated = SensorSaturation::Saturated;
            }
            value += weight * f64::from(values.value(tap_x.index, tap_y.index));
        }
    }
    // Ближайший узел — среди узлов с весом (выше проверено, что у всех них память есть): счёт ≥ 1.
    let count = counts.count(taps_x.nearest, taps_y.nearest);
    Some(HistorySample {
        value: value as f32,
        count,
        saturation: any_saturated,
    })
}

/// Узлы одной оси для координаты плоскости `coordinate` и чётности цели `parity`.
fn axis_taps(coordinate: f64, parity: u32, plane_length: u32, sampler: HistorySampler) -> Option<AxisTaps> {
    let nodes = subgrid_nodes(plane_length, parity);
    let last = f64::from(nodes - 1);
    let subgrid = (coordinate - 0.5 - f64::from(parity)) / 2.0;
    if !(0.0..=last).contains(&subgrid) {
        return None;
    }
    let base = subgrid.floor();
    let fraction = subgrid - base;
    // `base` в [0, n − 1]: приведение к u32 точно.
    let base = base as u32;
    let to_plane = |node: u32| 2 * node + parity;
    if fraction == 0.0 {
        return Some(AxisTaps::single(to_plane(base)));
    }
    // Ближайший узел: половина — к следующему (как `floor(s + 0.5)` в шейдере). `fraction > 0` значит
    // `subgrid < n − 1`, узел base + 1 существует.
    let nearest = to_plane(if fraction >= 0.5 { base + 1 } else { base });
    let mut taps = match sampler {
        HistorySampler::Nearest => return Some(AxisTaps::single(nearest)),
        HistorySampler::Bilinear => {
            let mut taps = AxisTaps::single(to_plane(base));
            taps.taps[0].weight = 1.0 - fraction;
            taps.taps[1] = AxisTap {
                index: to_plane(base + 1),
                weight: fraction,
            };
            taps.len = 2;
            taps
        }
        HistorySampler::CatmullRom => {
            let weights = catmull_rom_weights(fraction);
            let clamp = |offset: i64| {
                let node = (i64::from(base) + offset).clamp(0, i64::from(nodes - 1));
                to_plane(node as u32)
            };
            let mut taps = AxisTaps::single(0);
            for (slot, (offset, weight)) in taps.taps.iter_mut().zip([-1i64, 0, 1, 2].into_iter().zip(weights)) {
                *slot = AxisTap {
                    index: clamp(offset),
                    weight,
                };
            }
            taps.len = 4;
            taps
        }
    };
    taps.nearest = nearest;
    Some(taps)
}

/// Число узлов подсетки с чётностью `parity` на оси длины `plane_length` (≥ 2, так что ≥ 1 узла).
fn subgrid_nodes(plane_length: u32, parity: u32) -> u32 {
    (plane_length - parity).div_ceil(2)
}

/// Веса Catmull–Rom для узлов `k − 1, k, k + 1, k + 2` при дробной части `t` (сумма — 1).
fn catmull_rom_weights(t: f64) -> [f64; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        0.5 * (-t3 + 2.0 * t2 - t),
        0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
        0.5 * (-3.0 * t3 + 4.0 * t2 + t),
        0.5 * (t3 - t2),
    ]
}

#[cfg(test)]
#[path = "sampler_tests.rs"]
mod tests;
