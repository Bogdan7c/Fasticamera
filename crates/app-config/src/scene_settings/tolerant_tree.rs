//! Рабочее дерево настроек в виде JSON, которое всегда остаётся разбираемым в `AppSettings`.
//!
//! Идея терпимого чтения: начинаем с настроек по умолчанию (они заведомо разбираются) и предлагаем дереву
//! куски входного JSON. Кусок принимается, только если после подстановки всё дерево по-прежнему
//! разбирается строгим `AppSettings`; иначе дерево откатывается, а отказ записывается в список расхождений.
//! Так значение, которое больше не понимаем, не роняет остальные.
//!
//! Порядок «сначала целиком, потом по частям» важен: у настроек есть группы с связанными полями
//! (слоты таймера «короче < средний < длиннее») и перечисления с данными (`{"on": "full"}`). Такая группа
//! принимается или отвергается целиком, а по листьям её разбирать нельзя — промежуточные состояния неверны.

use serde::Deserialize;
use serde_json::Value;
use settings_contract::AppSettings;

use super::drift::{SettingsDrift, join_path};

/// Настройки не удалось превратить в JSON или обратно (на практике не бывает, но молча не глотаем).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("настройки не превращаются в JSON и обратно: {0}")]
pub struct SettingsJsonError(pub String);

/// Одна правка дерева: путь (сегменты) и новое значение узла.
pub(crate) struct TreeEdit {
    pub path: Vec<String>,
    pub value: Value,
}

/// Дерево настроек, которое всегда разбирается в `AppSettings` (инвариант держит [`Self::try_commit`]).
pub(crate) struct TolerantSettingsTree {
    tree: Value,
}

impl TolerantSettingsTree {
    /// Дерево из готовых настроек (для настроек по умолчанию или «настроек до» при применении разницы).
    pub(crate) fn from_settings(settings: &AppSettings) -> Result<Self, SettingsJsonError> {
        let tree = serde_json::to_value(settings).map_err(|error| SettingsJsonError(error.to_string()))?;
        Ok(Self { tree })
    }

    /// Дерево настроек по умолчанию.
    pub(crate) fn defaults() -> Result<Self, SettingsJsonError> {
        Self::from_settings(&AppSettings::default())
    }

    /// Узел по пути; пустой путь — корень.
    pub(crate) fn node(&self, path: &[String]) -> Option<&Value> {
        path.iter()
            .try_fold(&self.tree, |node, segment| node.get(segment.as_str()))
    }

    /// Изменяемый узел по пути; пустой путь — корень.
    fn node_mut(&mut self, path: &[String]) -> Option<&mut Value> {
        path.iter()
            .try_fold(&mut self.tree, |node, segment| node.get_mut(segment.as_str()))
    }

    /// Все правки сразу или ни одной: после подстановки дерево обязано разбираться как `AppSettings`.
    /// При отказе дерево возвращается к прежнему виду, а ошибка — текст ответа `serde`.
    pub(crate) fn try_commit(&mut self, edits: &[TreeEdit]) -> Result<(), String> {
        let backup = self.tree.clone();
        for edit in edits {
            match self.node_mut(&edit.path) {
                Some(node) => *node = edit.value.clone(),
                None => {
                    self.tree = backup;
                    return Err(format!("в настройках нет пути «{}»", join_path(&edit.path)));
                }
            }
        }
        match AppSettings::deserialize(&self.tree) {
            Ok(_) => Ok(()),
            Err(error) => {
                self.tree = backup;
                Err(error.to_string())
            }
        }
    }

    /// Предлагает дереву кусок входа по пути: целиком; если не вышло — по ключам объекта.
    ///
    /// Отказ записывается в `drift` как [`SettingsDrift::ValueRejected`] на самом узком узле, где он случился.
    /// Неизвестные и недостающие ключи здесь НЕ учитываются: их находит сравнение формы
    /// ([`super::unfolding`]) по итоговому дереву, чтобы не считать дважды.
    pub(crate) fn offer(&mut self, path: &mut Vec<String>, input: &Value, drift: &mut Vec<SettingsDrift>) {
        let edit = TreeEdit {
            path: path.clone(),
            value: input.clone(),
        };
        let reason = match self.try_commit(std::slice::from_ref(&edit)) {
            Ok(()) => return,
            Err(reason) => reason,
        };
        // Спуск возможен, только если и вход, и текущий узел — объекты (группа настроек).
        let descend_into = match (input, self.node(path)) {
            (Value::Object(fields), Some(Value::Object(_))) => Some(fields),
            _ => None,
        };
        let Some(fields) = descend_into else {
            drift.push(SettingsDrift::ValueRejected {
                path: join_path(path),
                reason,
            });
            return;
        };
        for (key, child) in fields {
            path.push(key.clone());
            // Неизвестный ключ пропускаем молча: его назовёт сравнение формы.
            if self.node(path).is_some() {
                self.offer(path, child, drift);
            }
            path.pop();
        }
    }

    /// Итог: настройки и их нормальная JSON-форма (все ключи на месте) для сравнения с входом.
    pub(crate) fn finish(self) -> Result<(AppSettings, Value), SettingsJsonError> {
        let settings = AppSettings::deserialize(&self.tree).map_err(|error| SettingsJsonError(error.to_string()))?;
        let normalized = serde_json::to_value(&settings).map_err(|error| SettingsJsonError(error.to_string()))?;
        Ok((settings, normalized))
    }
}
