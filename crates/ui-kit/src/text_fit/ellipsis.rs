//! Сокращение одной строки с «…» на конце.

use super::{ELLIPSIS, FitOutcome, FittedLine, TextFitter};
use crate::tokens::TextRoleKind;
use crate::view::ViewError;

impl TextFitter<'_> {
    /// Уложить строку в `max_width_pt`: целиком, с «…» или пустой (см. правила модуля).
    ///
    /// Пустая строка всегда `Whole`: сокращать нечего, даже при нулевой ширине.
    pub fn fit_line(&self, text: &str, role: TextRoleKind, max_width_pt: f64) -> Result<FittedLine, ViewError> {
        let natural = self.natural(text, role)?;
        if text.is_empty() || natural.width_pt <= max_width_pt {
            return Ok(natural);
        }
        let chars: Vec<char> = text.chars().collect();
        // Ширина варианта «первые `kept` символов + …»; пробелы перед «…» не оставляем («Hello …» некрасиво).
        let candidate = |kept: usize| -> String {
            let prefix: String = chars[..kept].iter().collect();
            format!("{}{ELLIPSIS}", prefix.trim_end())
        };
        let fits =
            |kept: usize| -> Result<bool, ViewError> { Ok(self.measure_pt(&candidate(kept), role)? <= max_width_pt) };
        // Нет места даже под одно «…» (в том числе нулевая, отрицательная или нечисловая ширина).
        if !max_width_pt.is_finite() || !fits(0)? {
            return self.no_room(role);
        }
        // Бинарный поиск наибольшего числа сохранённых символов. Ширина префикса растёт с длиной почти
        // монотонно (кернинг двигает её на доли пикселя); `low` всегда помещается, поэтому результат
        // гарантированно влезает, даже если из-за кернинга на один символ осторожнее оптимума.
        let (mut low, mut high) = (0_usize, chars.len().saturating_sub(1));
        while low < high {
            let middle = low + (high - low).div_ceil(2);
            if fits(middle)? {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        let text = candidate(low);
        let mut line = self.natural(&text, role)?;
        line.outcome = FitOutcome::Ellipsized;
        Ok(line)
    }

    /// Пустая строка с исходом [`FitOutcome::NoRoom`].
    pub(super) fn no_room(&self, role: TextRoleKind) -> Result<FittedLine, ViewError> {
        let mut line = self.natural("", role)?;
        line.outcome = FitOutcome::NoRoom;
        Ok(line)
    }
}
