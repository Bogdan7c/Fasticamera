//! Перенос строки по словам.

use super::{FittedLine, TextFitter};
use crate::tokens::TextRoleKind;
use crate::view::ViewError;

impl TextFitter<'_> {
    /// Разбить текст на строки шириной не больше `max_width_pt`; порядок слов сохраняется.
    ///
    /// Жадный перенос: слово добавляется в строку, пока она влезает. Слова делятся по пробелам (повторные
    /// пробелы схлопываются). Слово, которое не влезает в строку даже одно, сокращается «…» и занимает
    /// строку целиком. Пустой текст — ни одной строки. Ширина не положительна — тоже ни одной строки:
    /// вызывающий (раскладка группы) проверяет ширину раньше и ошибкой, а не молчанием.
    pub fn wrap(&self, text: &str, role: TextRoleKind, max_width_pt: f64) -> Result<Vec<FittedLine>, ViewError> {
        if !max_width_pt.is_finite() || max_width_pt <= 0.0 {
            return Ok(Vec::new());
        }
        let mut lines = Vec::new();
        let mut current = String::new();
        for word in text.split(' ').filter(|word| !word.is_empty()) {
            let candidate = if current.is_empty() {
                word.to_owned()
            } else {
                format!("{current} {word}")
            };
            if self.measure_pt(&candidate, role)? <= max_width_pt {
                current = candidate;
                continue;
            }
            // Слово не влезло в текущую строку: закрываем её и начинаем новую со слова.
            if !current.is_empty() {
                lines.push(self.natural(&current, role)?);
                current.clear();
            }
            if self.measure_pt(word, role)? <= max_width_pt {
                current = word.to_owned();
            } else {
                // Одно слово шире строки: сокращаем его и закрываем строку.
                lines.push(self.fit_line(word, role, max_width_pt)?);
            }
        }
        if !current.is_empty() {
            lines.push(self.natural(&current, role)?);
        }
        Ok(lines)
    }
}
