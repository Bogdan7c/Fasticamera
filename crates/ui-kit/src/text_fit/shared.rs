//! Название и значение в одной строке делят ширину.

use super::{FittedLine, TextFitter};
use crate::tokens::TextRoleKind;
use crate::view::ViewError;

/// Бюджет ширины строки «название — значение».
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LabelValueBudget {
    /// Вся доступная ширина, pt.
    pub available_width_pt: f64,
    /// Минимальный зазор между названием и значением, pt (нужен, только когда есть значение).
    pub min_gap_pt: f64,
    /// Доля доступной ширины, которую значение держит за собой, пока название не уместилось (0..1).
    pub value_max_share: f64,
}

/// Результат: подогнанные название и (если было) значение.
#[derive(Debug, Clone, PartialEq)]
pub struct LabelValuePair {
    pub label: FittedLine,
    pub value: Option<FittedLine>,
}

impl TextFitter<'_> {
    /// Разделить ширину между названием и значением.
    ///
    /// # Правило приоритета (решение сессии 16, P4)
    /// **Значение удерживается, название сокращается первым.** Значение («Off», «HEIF», «3 · 5 · 10 s»)
    /// короткое и несёт состояние; название можно прочитать по началу. (iOS при нехватке места сокращает
    /// значение; здесь выбрано обратное, чтобы текущее состояние не терялось.)
    /// 1. значению резервируется `min(естественная ширина, value_max_share × доступная)`;
    /// 2. название получает остаток минус зазор и сокращается «…», если не влезает;
    /// 3. значению отдаётся всё, что осталось после уже подогнанного названия: если название короткое,
    ///    длинное значение может вырасти сверх доли, но сокращается «…», если не влезает и так.
    ///
    /// Пустое значение — как его отсутствие: название получает всю ширину, зазор не берётся.
    pub fn fit_label_and_value(
        &self,
        label: &str,
        value: Option<&str>,
        roles: (TextRoleKind, TextRoleKind),
        budget: LabelValueBudget,
    ) -> Result<LabelValuePair, ViewError> {
        let (label_role, value_role) = roles;
        let value = value.filter(|value| !value.is_empty());
        let Some(value) = value else {
            return Ok(LabelValuePair {
                label: self.fit_line(label, label_role, budget.available_width_pt)?,
                value: None,
            });
        };
        let value_natural = self.measure_pt(value, value_role)?;
        let reserved_for_value = value_natural.min(budget.value_max_share * budget.available_width_pt);
        let label_budget = budget.available_width_pt - budget.min_gap_pt - reserved_for_value;
        let label_line = self.fit_line(label, label_role, label_budget)?;
        let value_budget = budget.available_width_pt - budget.min_gap_pt - label_line.width_pt;
        let value_line = self.fit_line(value, value_role, value_budget)?;
        Ok(LabelValuePair {
            label: label_line,
            value: Some(value_line),
        })
    }
}
