//! Группы настроек, которых в словаре больше нет, но которые лежат в уже записанных файлах.
//!
//! `AppSettings` читается строго (`deny_unknown_fields`): неизвестная группа — испорченный файл, и он уходит в
//! карантин вместе со всеми настройками владельца. А сохранение писало ВСЕ группы, поэтому в каждом
//! `settings.json`, записанном до удаления группы, она лежит. Перед разбором такие группы вырезаются.
//! Версию схемы не повышаем: поле только убирается, а сборка до удаления, на которую могут откатиться, читает файл
//! без группы по `serde(default)` (иначе она увидела бы «файл новее» и отказалась писать).

use serde_json::Value;

/// Группы `settings.*`, которые удалены из словаря. Дописывать сюда, а не оставлять поле-заглушку в `AppSettings`.
const REMOVED_SETTINGS_GROUPS: [&str; 1] = [
    // Рекордер серий RAW (длина серии): ушёл вместе со сборкой `rec` (план `flight-recorder`, FR88).
    "recorder",
];

/// Вырезает удалённые группы из `settings` документа. Всё остальное, включая остальные группы, не трогает;
/// документ без `settings` или с не-объектом на его месте остаётся как есть (строгий разбор отвергнет его сам).
pub(crate) fn strip_removed_settings_groups(document: &mut Value) {
    let Some(settings) = document.get_mut("settings").and_then(Value::as_object_mut) else {
        return;
    };
    for group in REMOVED_SETTINGS_GROUPS {
        settings.remove(group);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn removed_group_disappears_and_neighbours_are_untouched() {
        let mut document = json!({
            "schema_version": 3,
            "settings": { "recorder": { "series_length": "five_seconds" }, "photo": { "format": "jpeg" } },
        });
        strip_removed_settings_groups(&mut document);
        assert_eq!(
            document,
            json!({ "schema_version": 3, "settings": { "photo": { "format": "jpeg" } } })
        );
    }

    #[test]
    fn a_document_without_settings_is_left_as_it_is() {
        for original in [json!({ "schema_version": 3 }), json!({ "settings": 5 }), json!([1, 2])] {
            let mut document = original.clone();
            strip_removed_settings_groups(&mut document);
            assert_eq!(document, original);
        }
    }
}
