//! JSON-текст со своей контрольной суммой внутри: строка индекса или целый файл проверяют себя сами.
//!
//! # Зачем
//! Общая сумма файла отвечает только «файл испорчен» и появляется лишь при закрытии сцены. Нам нужно
//! больше: назвать МЕСТО порчи (какая строка, какой кадр) и уметь верить строкам оборванной записи,
//! у которой итога нет. Поэтому сумма едет в самой строке.
//!
//! # Как устроено
//! Запечатанный текст — обычный JSON-объект, чьё первое поле — сумма всех байтов после него:
//! ```text
//! {"text_crc32c":"1a2b3c4d","index":0,"sequence":12, …}
//!                          └──────── сумма считается отсюда и до конца ───
//! ```
//! Сумма считается по БАЙТАМ, а не по разобранным значениям, поэтому ловит и ту порчу, после которой
//! JSON всё ещё разбирается (цифра стала другой цифрой). Читать такой файл может кто угодно: для чужого
//! разборщика `text_crc32c` — просто ещё одно поле.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::crc32c::crc32c;

/// Начало запечатанного текста: до шестнадцатеричной суммы.
const PREFIX: &[u8] = b"{\"text_crc32c\":\"";
/// Между суммой и остальным текстом.
const SEPARATOR: &[u8] = b"\",";
/// Цифр в записи CRC32C.
const CHECKSUM_DIGITS: usize = 8;
/// Сколько байт занимает печать в начале текста.
const SEAL_BYTES: usize = PREFIX.len() + CHECKSUM_DIGITS + SEPARATOR.len();

/// CRC32C в файлах сцены: восемь шестнадцатеричных цифр в нижнем регистре.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Checksum(pub u32);

impl Checksum {
    /// Сумма готового куска байт.
    pub fn of(bytes: &[u8]) -> Self {
        Self(crc32c(bytes))
    }

    /// Разбирает ровно восемь цифр `0-9a-f`: другая запись того же числа — уже не то, что мы писали.
    fn parse(digits: &[u8]) -> Option<Self> {
        let canonical =
            digits.len() == CHECKSUM_DIGITS && digits.iter().all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'));
        if !canonical {
            return None;
        }
        let text = std::str::from_utf8(digits).ok()?;
        u32::from_str_radix(text, 16).ok().map(Self)
    }
}

impl std::fmt::Display for Checksum {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:08x}", self.0)
    }
}

impl Serialize for Checksum {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Checksum {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(text.as_bytes())
            .ok_or_else(|| serde::de::Error::custom(format!("«{text}» — не CRC32C из восьми цифр 0-9a-f")))
    }
}

/// Как раскладывать текст.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JsonStyle {
    /// Одна строка без переводов строк — запись в `*.jsonl`.
    Line,
    /// С отступами — отдельный файл, который удобно читать глазами.
    Document,
}

/// Почему запечатанному тексту нельзя верить.
#[derive(Debug, thiserror::Error)]
pub(crate) enum UnsealError {
    #[error("нет печати в начале (строка обрезана или испорчена)")]
    NotSealed,
    #[error("контрольная сумма {actual}, в печати {expected} (байты испорчены)")]
    Damaged { expected: Checksum, actual: Checksum },
    /// Сумма сошлась, а содержание не разобралось: файл писал кто-то с другим набором полей.
    #[error("{0}")]
    Json(#[from] serde_json::Error),
}

/// Сериализует объект и запечатывает его. Перевода строки в конце нет: его добавляет вызывающий.
///
/// `value` обязан сериализоваться в непустой JSON-объект (структуры формата все такие).
pub(crate) fn seal<T: Serialize>(value: &T, style: JsonStyle) -> Result<Vec<u8>, serde_json::Error> {
    let body = match style {
        JsonStyle::Line => serde_json::to_vec(value)?,
        JsonStyle::Document => serde_json::to_vec_pretty(value)?,
    };
    // Пустой объект дал бы лишнюю запятую перед `}`, а не объект нельзя дополнить полем.
    let is_filled_object = body.first() == Some(&b'{') && body.len() > 2;
    if !is_filled_object {
        return Err(serde::ser::Error::custom(
            "печать ставится только на непустой JSON-объект",
        ));
    }
    // Открывающая скобка объекта заменяется на печать, остальное остаётся байт в байт.
    let sealed_part = &body[1..];
    let mut text = Vec::with_capacity(SEAL_BYTES + sealed_part.len());
    text.extend_from_slice(PREFIX);
    text.extend_from_slice(Checksum::of(sealed_part).to_string().as_bytes());
    text.extend_from_slice(SEPARATOR);
    text.extend_from_slice(sealed_part);
    Ok(text)
}

/// Начинается ли текст с печати (так манифест сцены отличается от манифеста серии версии 1).
pub(crate) fn looks_sealed(text: &[u8]) -> bool {
    text.starts_with(PREFIX)
}

/// Проверяет печать, не разбирая содержание.
pub(crate) fn check_seal(text: &[u8]) -> Result<(), UnsealError> {
    let after_prefix = text.strip_prefix(PREFIX).ok_or(UnsealError::NotSealed)?;
    let (digits, rest) = after_prefix
        .split_at_checked(CHECKSUM_DIGITS)
        .ok_or(UnsealError::NotSealed)?;
    let expected = Checksum::parse(digits).ok_or(UnsealError::NotSealed)?;
    let sealed_part = rest.strip_prefix(SEPARATOR).ok_or(UnsealError::NotSealed)?;
    let actual = Checksum::of(sealed_part);
    if actual == expected {
        Ok(())
    } else {
        Err(UnsealError::Damaged { expected, actual })
    }
}

/// Проверяет печать и разбирает содержание.
pub(crate) fn unseal<T: DeserializeOwned>(text: &[u8]) -> Result<T, UnsealError> {
    check_seal(text)?;
    Ok(serde_json::from_slice(text)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Sample {
        number: u32,
        name: String,
    }

    fn sample() -> Sample {
        Sample {
            number: 1200,
            name: "кадр".to_owned(),
        }
    }

    #[test]
    fn sealed_text_is_plain_json_and_reads_back() {
        for style in [JsonStyle::Line, JsonStyle::Document] {
            let text = seal(&sample(), style).expect("печать");
            let value: serde_json::Value = serde_json::from_slice(&text).expect("обычный JSON");
            assert_eq!(value["number"], 1200);
            assert_eq!(unseal::<Sample>(&text).expect("целый текст"), sample());
        }
    }

    #[test]
    fn every_single_changed_byte_is_noticed_even_when_json_still_parses() {
        let text = seal(&sample(), JsonStyle::Line).expect("печать");
        for position in 0..text.len() {
            let mut damaged = text.clone();
            // Младший бит: «1200» становится «0200»/«1300», JSON при этом часто остаётся разбираемым.
            damaged[position] ^= 1;
            assert!(
                unseal::<Sample>(&damaged).is_err(),
                "порча байта {position} не замечена: {}",
                String::from_utf8_lossy(&damaged)
            );
        }
    }

    #[test]
    fn every_truncation_is_noticed() {
        let text = seal(&sample(), JsonStyle::Line).expect("печать");
        for length in 0..text.len() {
            assert!(
                unseal::<Sample>(&text[..length]).is_err(),
                "обрезка до {length} не замечена"
            );
        }
    }

    #[test]
    fn uppercase_checksum_is_rejected_as_not_ours() {
        assert!(serde_json::from_str::<Checksum>("\"1A2B3C4D\"").is_err());
        assert_eq!(
            serde_json::from_str::<Checksum>("\"1a2b3c4d\"").expect("сумма"),
            Checksum(0x1a2b_3c4d)
        );
    }

    #[test]
    fn empty_object_cannot_be_sealed() {
        let nothing: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
        assert!(seal(&nothing, JsonStyle::Line).is_err());
    }
}
