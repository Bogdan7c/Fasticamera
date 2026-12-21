//! Разница настроек для записи-входа `settings_change` и её применение (порт играет изменения по ходу сцены).
//!
//! Разница — список изменившихся листьев `путь через точку → новое значение JSON` в стабильном порядке
//! (по алфавиту ключей: так сериализует `serde_json::Map`). Применение идёт той же терпимой механикой, что и
//! развёртывание снимка: значение, которое больше не понимаем, не роняет остальные изменения.

use serde_json::Value;
use settings_contract::AppSettings;

use super::drift::{SettingsDrift, join_path, split_path};
use super::tolerant_tree::{SettingsJsonError, TolerantSettingsTree, TreeEdit};

/// Один изменившийся лист настроек.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsLeafChange {
    /// Путь через точку, как в [`SettingsDrift`]: `video.stabilization.mode`.
    pub path: String,
    /// Новое значение листа в JSON.
    pub value: Value,
}

/// Чем закончилось применение разницы.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsApplication {
    /// Настройки после применения.
    pub settings: AppSettings,
    /// Изменения, которые не легли: путь неизвестен ([`SettingsDrift::UnknownSkipped`]) или значение не
    /// разобралось ([`SettingsDrift::ValueRejected`]). Остальные изменения применены.
    pub drift: Vec<SettingsDrift>,
}

/// Листья, которые различаются между `before` и `after`, в стабильном порядке.
///
/// Объекты сравниваются по ключам вглубь, пока набор ключей у обеих сторон одинаковый. Если набор разный
/// (перечисление с данными сменило вариант: `"off"` ↔ `{"on": "full"}`), лист — весь узел целиком.
pub fn diff_settings(before: &AppSettings, after: &AppSettings) -> Result<Vec<SettingsLeafChange>, SettingsJsonError> {
    let before_json = serde_json::to_value(before).map_err(|error| SettingsJsonError(error.to_string()))?;
    let after_json = serde_json::to_value(after).map_err(|error| SettingsJsonError(error.to_string()))?;
    let mut changes = Vec::new();
    collect_changes(&mut Vec::new(), &before_json, &after_json, &mut changes);
    Ok(changes)
}

fn collect_changes(path: &mut Vec<String>, before: &Value, after: &Value, changes: &mut Vec<SettingsLeafChange>) {
    if before == after {
        return;
    }
    if let (Value::Object(before_fields), Value::Object(after_fields)) = (before, after)
        && before_fields.len() == after_fields.len()
        && before_fields.keys().all(|key| after_fields.contains_key(key))
    {
        for (key, before_child) in before_fields {
            path.push(key.clone());
            // Ключ точно есть: набор ключей проверен выше.
            if let Some(after_child) = after_fields.get(key) {
                collect_changes(path, before_child, after_child, changes);
            }
            path.pop();
        }
        return;
    }
    changes.push(SettingsLeafChange {
        path: join_path(path),
        value: after.clone(),
    });
}

/// Применяет разницу к `base` терпимо.
///
/// Изменения связанных полей (слоты таймера) по одному могут давать неверное промежуточное состояние,
/// поэтому не легшие изменения пробуются повторно после остальных, пока хоть одно ложится.
/// Что не легло и так, называется в `drift`.
pub fn apply_settings_changes(
    base: &AppSettings,
    changes: &[SettingsLeafChange],
) -> Result<SettingsApplication, SettingsJsonError> {
    let mut tree = TolerantSettingsTree::from_settings(base)?;
    let mut drift = Vec::new();

    // Неизвестные пути отсеиваются сразу: повторять нечего.
    let mut pending = Vec::new();
    for change in changes {
        let path = split_path(&change.path);
        if tree.node(&path).is_some() {
            pending.push(TreeEdit {
                path,
                value: change.value.clone(),
            });
        } else {
            drift.push(SettingsDrift::UnknownSkipped {
                path: change.path.clone(),
            });
        }
    }

    let mut last_rejection = Vec::new();
    loop {
        let before_pass = pending.len();
        let mut rejected = Vec::new();
        last_rejection.clear();
        for edit in pending {
            match tree.try_commit(std::slice::from_ref(&edit)) {
                Ok(()) => {}
                Err(reason) => {
                    last_rejection.push(reason);
                    rejected.push(edit);
                }
            }
        }
        pending = rejected;
        if pending.is_empty() || pending.len() == before_pass {
            break;
        }
    }
    for (edit, reason) in pending.into_iter().zip(last_rejection) {
        drift.push(SettingsDrift::ValueRejected {
            path: join_path(&edit.path),
            reason,
        });
    }

    let (settings, _) = tree.finish()?;
    Ok(SettingsApplication { settings, drift })
}
