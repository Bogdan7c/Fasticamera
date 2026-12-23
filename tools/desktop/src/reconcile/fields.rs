//! Сравнение двух записей по листьям JSON с допусками.

use std::collections::BTreeMap;

use serde_json::Value;

use super::aggregate::{FrameFacts, SceneNotes, distance, judge_value, largest, sum};
use super::material::Replay;
use super::tolerances::{Allowance, Tolerances};

/// Что написано в отчёте вместо значения, которого у стороны нет.
pub(super) const ABSENT: &str = "нет";

/// Одно поле, не уложившееся в допуск.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Mismatch {
    /// `вид.путь` с номерами элементов списков.
    pub(super) field: String,
    /// Значение телефона.
    pub(super) phone: Value,
    /// Значение порта (метки времени — уже в часах сцены).
    pub(super) port: Value,
    /// Допуск словами.
    pub(super) allowed: String,
    /// Во сколько раз превышен; бесконечность — сравнение точное.
    pub(super) excess: f64,
    /// Строка README, объясняющая расхождение пределом ПК.
    pub(super) explained_by: Option<String>,
}

/// Листья записи: путь → значение. Пустые списки и объекты — тоже значения, иначе их пропажа не видна.
fn leaves(value: &Value, path: &mut String, tolerances: &Tolerances, found: &mut BTreeMap<String, Value>) {
    let length = path.len();
    // Правило на целое называет сам контейнер: внутрь него не спускаемся.
    if tolerances
        .rule_for(&without_indices(path))
        .is_some_and(|rule| rule.allow.takes_container())
    {
        found.insert(path.clone(), value.clone());
        return;
    }
    match value {
        Value::Object(fields) if !fields.is_empty() => {
            for (key, child) in fields {
                path.push('.');
                path.push_str(key);
                leaves(child, path, tolerances, found);
                path.truncate(length);
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for (index, child) in items.iter().enumerate() {
                path.push_str(&format!("[{index}]"));
                leaves(child, path, tolerances, found);
                path.truncate(length);
            }
        }
        _ => {
            found.insert(path.clone(), value.clone());
        }
    }
}

/// `a[3].b[0]` → `a[].b[]`: правила номеров элементов не называют.
fn without_indices(field: &str) -> String {
    let mut plain = String::with_capacity(field.len());
    let mut inside = false;
    for symbol in field.chars() {
        match symbol {
            '[' => {
                plain.push('[');
                inside = true;
            }
            ']' => {
                plain.push(']');
                inside = false;
            }
            _ if !inside => plain.push(symbol),
            _ => {}
        }
    }
    plain
}

/// Как переводить метки времени порта на кадре записи.
#[derive(Clone, Copy)]
pub(super) struct FrameClock<'run> {
    pub(super) replay: &'run Replay,
    /// Сдвиг «сцена − прогон» сверяемого кадра.
    pub(super) offset: i64,
}

/// Куда складывать найденное на одном кадре.
pub(super) struct FrameSink<'frame> {
    /// Расхождения кадра.
    pub(super) found: &'frame mut Vec<Mismatch>,
    /// Справочные меры за сцену.
    pub(super) notes: &'frame mut SceneNotes,
    /// Что о кадре известно помимо записи.
    pub(super) facts: FrameFacts,
}

/// Сравнивает записи вида `kind`.
pub(super) fn compare_records(
    kind: &str,
    phone: &Value,
    port: &Value,
    tolerances: &Tolerances,
    clock: FrameClock<'_>,
    sink: &mut FrameSink<'_>,
) {
    let (mut phone_leaves, mut port_leaves) = (BTreeMap::new(), BTreeMap::new());
    leaves(phone, &mut kind.to_owned(), tolerances, &mut phone_leaves);
    leaves(port, &mut kind.to_owned(), tolerances, &mut port_leaves);
    let only_port = port_leaves.keys().filter(|key| !phone_leaves.contains_key(*key));
    // Плитки кадра судятся долей: сначала собираются все, потом один приговор на поле.
    let mut tiles: BTreeMap<String, Vec<(&String, f64)>> = BTreeMap::new();
    for field in phone_leaves.keys().chain(only_port) {
        let name = without_indices(field);
        let phone_value = phone_leaves.get(field);
        let mut port_value = port_leaves.get(field).cloned();
        if tolerances.is_scene_clock(&name)
            && let Some(pc_ns) = port_value.as_ref().and_then(Value::as_i64)
        {
            port_value = Some(Value::from(clock.replay.to_scene_ns(pc_ns, clock.offset)));
        }
        let rule = tolerances.rule_for(&name).filter(|rule| {
            rule.when.as_ref().is_none_or(|when| {
                let holds = |leaves: &BTreeMap<String, Value>| leaves.get(&when.field) == Some(&when.equals);
                holds(&phone_leaves) && holds(&port_leaves)
            })
        });
        let allowance = rule.map(|rule| rule.allow);
        if allowance == Some(Allowance::Ignore) {
            continue;
        }
        match (allowance, phone_value, port_value.as_ref()) {
            // Не ворота: копится для справки, отсутствие значения у стороны — не расхождение.
            (Some(Allowance::Reference), phone, port) => {
                if let Some((phone, port)) = phone.zip(port) {
                    match phone {
                        Value::Array(_) => {
                            if let Some((phone, port)) = largest(phone).zip(largest(port)) {
                                sink.notes.frame_total(&name, phone, port, false);
                            }
                        }
                        _ => {
                            if let Some(difference) = distance(phone, port) {
                                sink.notes.single(&name, difference, None);
                            }
                        }
                    }
                }
                continue;
            }
            (Some(Allowance::FrameShare { limit, .. }), Some(phone), Some(port)) => {
                if let Some(difference) = distance(phone, port) {
                    sink.notes.single(&name, difference, Some(limit));
                    tiles.entry(name.clone()).or_default().push((field, difference));
                    continue;
                }
            }
            (Some(Allowance::FrameSum { .. } | Allowance::FrameCells { .. }), Some(phone), Some(port)) => {
                if let Some((phone, port)) = sum(phone).zip(sum(port)) {
                    sink.notes.frame_total(&name, phone, port, true);
                }
            }
            _ => {}
        }
        let Some((allowed, excess)) = exceeded(phone_value, port_value.as_ref(), allowance, tolerances, sink.facts)
        else {
            continue;
        };
        sink.found.push(Mismatch {
            field: field.clone(),
            phone: phone_value.cloned().unwrap_or_else(|| Value::from(ABSENT)),
            port: port_value.unwrap_or_else(|| Value::from(ABSENT)),
            allowed,
            excess,
            explained_by: rule.and_then(|rule| rule.explained_by.clone()),
        });
    }
    for (name, samples) in tiles {
        let rule = tolerances.rule_for(&name);
        let Some(Allowance::FrameShare { limit, share }) = rule.map(|rule| rule.allow) else {
            continue;
        };
        let over: Vec<&(&String, f64)> = samples.iter().filter(|(_, difference)| *difference > limit).collect();
        let measured = over.len() as f64 / samples.len().max(1) as f64;
        let Some(&&(field, difference)) = over.iter().max_by(|one, other| one.1.total_cmp(&other.1)) else {
            continue;
        };
        if measured > share {
            sink.found.push(Mismatch {
                field: field.clone(),
                phone: phone_leaves.get(field).cloned().unwrap_or_default(),
                port: port_leaves.get(field).cloned().unwrap_or_default(),
                allowed: format!(
                    "выше {limit} не более {:.0} % плиток кадра (вышло {:.1} %)",
                    share * 100.0,
                    measured * 100.0
                ),
                excess: difference / limit,
                explained_by: rule.and_then(|rule| rule.explained_by.clone()),
            });
        }
    }
}

/// `None` — значения в допуске; иначе допуск словами и во сколько раз превышен.
fn exceeded(
    phone: Option<&Value>,
    port: Option<&Value>,
    allowance: Option<Allowance>,
    tolerances: &Tolerances,
    facts: FrameFacts,
) -> Option<(String, f64)> {
    let (Some(phone), Some(port)) = (phone, port) else {
        return Some(("поле у обеих сторон".to_owned(), f64::INFINITY));
    };
    if let Some(whole) = allowance.filter(|allowance| allowance.takes_container()) {
        return judge_value(whole, phone, port, facts);
    }
    let numbers = phone.as_f64().zip(port.as_f64());
    // Без правила: дробные — с общим допуском, остальное — точно.
    let allowance = allowance.unwrap_or_else(|| {
        if numbers.is_some() && (phone.is_f64() || port.is_f64()) {
            Allowance::Absolute(tolerances.float_absolute.limit)
        } else {
            Allowance::Exact
        }
    });
    let Some((left, right)) = numbers else {
        return (phone != port).then(|| ("точно".to_owned(), f64::INFINITY));
    };
    // Целые сравниваются как целые: метки времени не помещаются в f64 без потерь.
    let difference = match (phone.as_i64(), port.as_i64()) {
        (Some(left), Some(right)) => left.abs_diff(right) as f64,
        _ => (left - right).abs(),
    };
    if difference == 0.0 {
        return None;
    }
    let (limit, words) = match allowance {
        Allowance::Ignore => return None,
        // Виды на целое разобраны выше.
        Allowance::Corners { .. }
        | Allowance::FrameSum { .. }
        | Allowance::FrameCells { .. }
        | Allowance::FrameShare { .. }
        | Allowance::Reference => return None,
        Allowance::Exact => (0.0, "точно".to_owned()),
        Allowance::Absolute(limit) => (limit, format!("±{limit:e}")),
        Allowance::Relative(share) => (share * left.abs().max(right.abs()), format!("±{share:e} доли")),
    };
    (difference > limit).then(|| (words, difference / limit))
}
