//! Цвет экрана из журнала сцены (`screen_color`, sim-11): в каком пространстве телефон считал картинку.
//!
//! Это свойство окна телефона — вход, а не решение: без него порт считал бы в цвете своей поверхности.

use frame_journal::input_reader::JournalInput;
/// Значения цвета экрана — тело входа `screen_color`.
pub use frame_journal::record::ScreenColorSpace;

use crate::journal_state::AvailableInputs;

/// Что сцена говорит о цвете экрана.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneScreenColor {
    /// Записан.
    Recorded {
        /// Действовавший с начала журнала.
        initial: ScreenColorSpace,
        /// Менялся ли он дальше по сцене.
        changes_later: bool,
    },
    /// Сборка, снявшая сцену, его не писала (или журнала со входами нет).
    NotWritten,
    /// Записано имя, которого эта сборка не знает.
    Unknown(String),
}

impl SceneScreenColor {
    pub(crate) fn from_journal(inputs: &AvailableInputs) -> Self {
        // Строки идут по возрастанию сквозного номера (E134): первая и есть начальная.
        let mut names = inputs.lines.iter().filter_map(|line| match &line.input {
            JournalInput::ScreenColor(color) => Some(color.color_space.as_str()),
            _ => None,
        });
        let Some(first) = names.next() else {
            return Self::NotWritten;
        };
        match ScreenColorSpace::from_wire(first) {
            Some(initial) => Self::Recorded {
                initial,
                changes_later: names.any(|name| name != first),
            },
            None => Self::Unknown(first.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use frame_journal::input_reader::{JournalInputs, parse_journal_inputs};
    use raw_series::scene::SealCheck;

    use super::*;

    fn color_of(body: &[&str]) -> SceneScreenColor {
        let text: String = std::iter::once(r#"{"k":"header","schema":3}"#)
            .chain(body.iter().copied())
            .map(|line| format!("{line}\n"))
            .collect();
        let JournalInputs::Available {
            schema,
            lines,
            pace_records,
            ..
        } = parse_journal_inputs(&text).expect("журнал разбирается")
        else {
            panic!("схема 3 несёт входы");
        };
        SceneScreenColor::from_journal(&AvailableInputs {
            schema,
            file_check: SealCheck::Verified,
            lines,
            ordinal_gaps: Vec::new(),
            unreadable_lines: 0,
            truncated_tail: false,
            pace_records,
        })
    }

    fn line(n: u64, color: &str) -> String {
        format!(r#"{{"t":1,"n":{n},"k":"screen_color","seq":{n},"sensor_ns":{n},"color_space":"{color}"}}"#)
    }

    #[test]
    fn the_initial_color_a_later_change_an_absent_record_and_an_unknown_name_are_told_apart() {
        let (p3, again, srgb) = (line(1, "display_p3"), line(2, "display_p3"), line(3, "srgb"));
        let recorded = |initial, changes_later| SceneScreenColor::Recorded { initial, changes_later };
        assert_eq!(color_of(&[&p3, &again]), recorded(ScreenColorSpace::DisplayP3, false));
        assert_eq!(color_of(&[&p3, &srgb]), recorded(ScreenColorSpace::DisplayP3, true));
        assert_eq!(color_of(&[]), SceneScreenColor::NotWritten);
        assert_eq!(
            color_of(&[&line(1, "rec2020")]),
            SceneScreenColor::Unknown("rec2020".to_owned())
        );
    }
}
