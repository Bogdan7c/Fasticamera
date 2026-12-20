//! Заголовок `Range`: разбор и расчёт отрезка файла.
//!
//! Поддержаны две формы: `bytes=N-` и `bytes=N-M`. Всё остальное (суффикс `bytes=-N`, несколько
//! диапазонов, `N > M`, мусор) — это `Unsupported`, и служба отвечает 416: молча отдать весь
//! файл с кодом 200 нельзя, клиент докачки дописал бы его в конец частичного файла и испортил.

/// Что клиент попросил заголовком `Range`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeRequest {
    /// Заголовка нет: нужен весь файл.
    Absent,
    /// `bytes=first-` (если `last` нет) или `bytes=first-last` (включительно).
    Bytes {
        /// Первый нужный байт.
        first: u64,
        /// Последний нужный байт включительно.
        last: Option<u64>,
    },
    /// Заголовок есть, но форма не поддерживается или записана с ошибкой.
    Unsupported,
}

/// Итог применения диапазона к файлу известной длины.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeOutcome {
    /// Отдать файл целиком (200).
    Whole,
    /// Отдать байты `first..=last` (206).
    Partial {
        /// Первый байт отрезка.
        first: u64,
        /// Последний байт отрезка включительно.
        last: u64,
    },
    /// Отрезок невыполним (416).
    NotSatisfiable,
}

impl RangeRequest {
    /// Разбирает значение заголовка `Range`.
    pub fn parse(value: &str) -> Self {
        let Some(spec) = value.trim().strip_prefix("bytes=") else {
            return Self::Unsupported;
        };
        // Несколько диапазонов (`0-1,5-6`) ответили бы multipart: v1 их не поддерживает.
        let Some((first_text, last_text)) = spec.trim().split_once('-') else {
            return Self::Unsupported;
        };
        let Ok(first) = first_text.trim().parse::<u64>() else {
            return Self::Unsupported;
        };
        let last_text = last_text.trim();
        if last_text.is_empty() {
            return Self::Bytes { first, last: None };
        }
        match last_text.parse::<u64>() {
            Ok(last) if last >= first => Self::Bytes {
                first,
                last: Some(last),
            },
            _ => Self::Unsupported,
        }
    }

    /// Применяет запрос к файлу длины `total`. Смещение, равное длине файла или больше, — 416;
    /// конец за пределами файла обрезается по правилам HTTP.
    pub fn resolve(&self, total: u64) -> RangeOutcome {
        match *self {
            Self::Absent => RangeOutcome::Whole,
            Self::Unsupported => RangeOutcome::NotSatisfiable,
            Self::Bytes { first, last } => {
                if first >= total {
                    return RangeOutcome::NotSatisfiable;
                }
                let last_in_file = total - 1;
                let last = last.map_or(last_in_file, |requested| requested.min(last_in_file));
                RangeOutcome::Partial { first, last }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supported_forms() {
        assert_eq!(
            RangeRequest::parse("bytes=100-"),
            RangeRequest::Bytes { first: 100, last: None }
        );
        assert_eq!(
            RangeRequest::parse("bytes=0-0"),
            RangeRequest::Bytes {
                first: 0,
                last: Some(0)
            }
        );
        assert_eq!(
            RangeRequest::parse(" bytes=5-9 "),
            RangeRequest::Bytes {
                first: 5,
                last: Some(9)
            }
        );
    }

    #[test]
    fn unsupported_and_broken_forms_are_never_treated_as_whole_file() {
        for value in [
            "bytes=-500",
            "bytes=0-1,5-6",
            "bytes=9-3",
            "items=0-1",
            "bytes=a-b",
            "bytes=",
            "bytes=5",
            "",
        ] {
            assert_eq!(
                RangeRequest::parse(value),
                RangeRequest::Unsupported,
                "значение {value:?}"
            );
            assert_eq!(RangeRequest::Unsupported.resolve(1000), RangeOutcome::NotSatisfiable);
        }
    }

    #[test]
    fn resolve_clamps_end_and_rejects_offset_at_or_past_length() {
        let open = RangeRequest::Bytes { first: 10, last: None };
        assert_eq!(open.resolve(100), RangeOutcome::Partial { first: 10, last: 99 });
        let clamped = RangeRequest::Bytes {
            first: 10,
            last: Some(5000),
        };
        assert_eq!(clamped.resolve(100), RangeOutcome::Partial { first: 10, last: 99 });
        let exact = RangeRequest::Bytes {
            first: 10,
            last: Some(19),
        };
        assert_eq!(exact.resolve(100), RangeOutcome::Partial { first: 10, last: 19 });
        assert_eq!(
            RangeRequest::Bytes { first: 100, last: None }.resolve(100),
            RangeOutcome::NotSatisfiable
        );
        assert_eq!(
            RangeRequest::Bytes { first: 0, last: None }.resolve(0),
            RangeOutcome::NotSatisfiable
        );
        assert_eq!(RangeRequest::Absent.resolve(0), RangeOutcome::Whole);
    }
}
