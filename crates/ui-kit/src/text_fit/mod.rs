//! Подгонка подписей под ширину: сокращение с «…», перенос по словам, общая ширина названия и значения.
//!
//! Мерка — настоящие метрики шрифта: каждая проба вёрстки идёт через [`LabelPainter`] (запечённые
//! продвижения, кернинг и трекинг роли), поэтому ширина, которую считает подгонка, равна ширине того, что
//! потом нарисует рендер. Подгонка ничего не рисует и предметной области не знает.
//!
//! # Правила
//! * подпись влезла — возвращается как есть ([`FitOutcome::Whole`]);
//! * не влезла — отбрасываются символы с конца, пока «префикс без хвостовых пробелов + `…`» не поместится
//!   ([`FitOutcome::Ellipsized`]);
//! * не помещается даже одно «…» (или ширина не положительна) — пустая строка ([`FitOutcome::NoRoom`]):
//!   лучше ничего, чем обрезанный наполовину знак;
//! * перенос режет только по пробелам; слово, которое одно не влезает в строку, сокращается «…» само;
//! * явных переводов строки нет: `\n` и табуляция вне запечённого набора и дают [`ViewError::Text`];
//! * символ вне запечённого набора — всегда ошибка, подпись не «проглатывается» молча.

mod ellipsis;
mod shared;
mod wrap;

use ui_draw::text::TextRun;

use crate::tokens::TextRoleKind;
use crate::view::{LabelPainter, PxPerPt, ViewError};

pub use shared::{LabelValueBudget, LabelValuePair};

/// Знак сокращения: есть в запечённом наборе (`bake.json`, `extra`).
pub(crate) const ELLIPSIS: char = '…';

/// Чем кончилась подгонка одной строки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitOutcome {
    /// Строка влезла целиком.
    Whole,
    /// Строка сокращена с «…» в конце.
    Ellipsized,
    /// Места нет даже под «…»: строка пустая.
    NoRoom,
}

/// Одна свёрстанная строка: итоговый текст, его вёрстка и ширина.
#[derive(Debug, Clone, PartialEq)]
pub struct FittedLine {
    /// Текст после подгонки (для `Whole` — исходный).
    pub text: String,
    /// Вёрстка итогового текста, готовая к рисованию.
    pub run: TextRun,
    /// Ширина итогового текста, pt.
    pub width_pt: f64,
    pub outcome: FitOutcome,
}

/// Подгонщик подписей: роль текста берётся на каждый вызов, масштаб и токены — из верстальщика.
#[derive(Debug, Clone, Copy)]
pub struct TextFitter<'a> {
    painter: LabelPainter<'a>,
    scale: PxPerPt,
}

impl<'a> TextFitter<'a> {
    pub fn new(painter: LabelPainter<'a>, scale: PxPerPt) -> Self {
        Self { painter, scale }
    }

    /// Свёрстать строку как есть, без подгонки (всегда [`FitOutcome::Whole`]).
    pub fn natural(&self, text: &str, role: TextRoleKind) -> Result<FittedLine, ViewError> {
        let run = self.painter.layout(text, role)?;
        let width_pt = f64::from(run.advance_px) / f64::from(self.scale.get());
        Ok(FittedLine {
            text: text.to_owned(),
            run,
            width_pt,
            outcome: FitOutcome::Whole,
        })
    }

    /// Ширина строки без подгонки, pt.
    pub fn measure_pt(&self, text: &str, role: TextRoleKind) -> Result<f64, ViewError> {
        Ok(self.natural(text, role)?.width_pt)
    }
}
