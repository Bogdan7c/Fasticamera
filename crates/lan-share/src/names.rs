//! Первичная проверка имён сцены и файла в запросе.
//!
//! Полка проверяет имена по своим правилам (она знает, как выглядят настоящие), а эта проверка —
//! страховка на входе: имя, которое ни при каких правилах не может быть простым именем внутри
//! каталога, не доходит до полки вообще. Хуже от двух проверок не бывает.

/// Самое длинное имя, которое принимаем (предел имени файла в большинстве файловых систем).
const MAX_NAME_BYTES: usize = 255;

/// Годится ли строка в простые имена: непустая, без `/`, `\`, NUL и управляющих символов,
/// не `.` и не `..`.
pub(crate) fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|symbol| symbol == '/' || symbol == '\\' || symbol.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_pass() {
        for name in [
            "20261219T064114Z",
            "series.json",
            "frames-0001.raw",
            "а.json",
            "a b",
            ".hidden",
        ] {
            assert!(is_plain_name(name), "{name:?} должно проходить");
        }
    }

    #[test]
    fn traversal_and_separators_are_refused() {
        for name in ["", ".", "..", "../x", "a/b", "a\\b", "a\0b", "a\nb", "/etc/passwd"] {
            assert!(!is_plain_name(name), "{name:?} должно отвергаться");
        }
        assert!(!is_plain_name(&"a".repeat(256)));
    }
}
