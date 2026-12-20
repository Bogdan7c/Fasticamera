//! Раскодирование процентов в одном сегменте пути.
//!
//! Путь сначала режется по `/`, и только потом каждый сегмент раскодируется: `%2F` внутри имени
//! не создаёт новый сегмент, а остаётся символом `/` в имени, который служба отвергнет.
//! Ничего не нормализуется: `%2e%2e` даёт `..`, и решает про него служба, а не разбор запроса.

/// Почему сегмент не раскодировался.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PercentError {
    /// После `%` нет двух шестнадцатеричных цифр.
    #[error("после «%» нет двух шестнадцатеричных цифр")]
    BadEscape,
    /// Раскодированные байты не образуют UTF-8.
    #[error("после раскодирования получилась не UTF-8 строка")]
    NotUtf8,
}

/// Раскодирует один сегмент. Знак `+` остаётся плюсом: это путь, а не форма.
pub(crate) fn decode_segment(segment: &str) -> Result<String, PercentError> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] == b'%' {
            let digits = bytes.get(position + 1..position + 3).ok_or(PercentError::BadEscape)?;
            let high = hex_value(digits[0]).ok_or(PercentError::BadEscape)?;
            let low = hex_value(digits[1]).ok_or(PercentError::BadEscape)?;
            decoded.push(high * 16 + low);
            position += 3;
        } else {
            decoded.push(bytes[position]);
            position += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| PercentError::NotUtf8)
}

fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_escapes_without_normalising() {
        assert_eq!(decode_segment("series.json").as_deref(), Ok("series.json"));
        assert_eq!(decode_segment("%2e%2e").as_deref(), Ok(".."));
        assert_eq!(decode_segment("a%2Fb").as_deref(), Ok("a/b"));
        assert_eq!(decode_segment("a+b").as_deref(), Ok("a+b"));
        assert_eq!(decode_segment("%D0%B0").as_deref(), Ok("а"));
    }

    #[test]
    fn broken_escapes_are_errors() {
        assert_eq!(decode_segment("%"), Err(PercentError::BadEscape));
        assert_eq!(decode_segment("%4"), Err(PercentError::BadEscape));
        assert_eq!(decode_segment("%zz"), Err(PercentError::BadEscape));
        assert_eq!(decode_segment("%ff"), Err(PercentError::NotUtf8));
    }
}
