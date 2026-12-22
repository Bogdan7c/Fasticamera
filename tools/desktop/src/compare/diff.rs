//! Расхождения двух значений JSON по путям полей.

use serde_json::Value;

/// Поле, различающееся у двух строк.
pub(super) struct FieldDifference {
    pub(super) path: String,
    pub(super) left: Option<Value>,
    pub(super) right: Option<Value>,
}

/// Дописывает в `found` все различия `left` и `right`.
pub(super) fn differences(left: &Value, right: &Value, path: &str, found: &mut Vec<FieldDifference>) {
    match (left, right) {
        (Value::Object(first), Value::Object(second)) => {
            let only_second = second.keys().filter(|key| !first.contains_key(*key));
            for key in first.keys().chain(only_second) {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                step(first.get(key), second.get(key), child, found);
            }
        }
        (Value::Array(first), Value::Array(second)) => {
            for index in 0..first.len().max(second.len()) {
                step(first.get(index), second.get(index), format!("{path}[{index}]"), found);
            }
        }
        // Числа сравниваются по записи: `0.0` и `-0.0` равны как числа, но это разные биты.
        (Value::Number(first), Value::Number(second)) if first.to_string() == second.to_string() => {}
        (Value::Number(_), Value::Number(_)) => found.push(difference(path, Some(left), Some(right))),
        _ if left == right => {}
        _ => found.push(difference(path, Some(left), Some(right))),
    }
}

fn step(left: Option<&Value>, right: Option<&Value>, path: String, found: &mut Vec<FieldDifference>) {
    match (left, right) {
        (Some(left), Some(right)) => differences(left, right, &path, found),
        _ => found.push(difference(&path, left, right)),
    }
}

fn difference(path: &str, left: Option<&Value>, right: Option<&Value>) -> FieldDifference {
    FieldDifference {
        path: path.to_owned(),
        left: left.cloned(),
        right: right.cloned(),
    }
}
