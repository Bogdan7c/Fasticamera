//! Окружение элемента: то, что экран передаёт при создании (токены, предпочтение движения, размер области).

use ui_core::time::MotionPreference;

use crate::text_fit::TextFitter;
use crate::tokens::UiKitTokens;
use crate::view::{LabelPainter, PxPerPt};

/// Окружение, общее для шкалы и карусели. Берётся «взаймы» только на время создания:
/// элемент копирует нужные числа и дальше токенов не держит.
#[derive(Debug, Clone, Copy)]
pub struct ElementEnvironment<'a> {
    /// Токены движения, плотности и хаптики.
    pub tokens: &'a UiKitTokens,
    /// Предпочтение движения: при `Reduced` пружины без перелёта.
    pub motion: MotionPreference,
    /// Размер видимой области вдоль оси, pt (от него зависит «резинка»). Приходит из раскладки экрана.
    pub viewport_extent_points: f64,
}

/// Окружение страницы: окружение элементов плюс масштаб «пикселей на pt». Нужно элементам, которым при
/// создании надо мерить текст в pt (список, шапка): ширина подписи считается по метрикам шрифта.
#[derive(Debug, Clone, Copy)]
pub struct PageEnvironment<'a> {
    pub element: ElementEnvironment<'a>,
    pub scale: PxPerPt,
}

impl<'a> PageEnvironment<'a> {
    /// Токены окружения.
    pub fn tokens(&self) -> &'a UiKitTokens {
        self.element.tokens
    }

    /// Подгонщик подписей под этот масштаб и эти токены типографики.
    pub fn fitter(&self) -> TextFitter<'a> {
        TextFitter::new(
            LabelPainter::new(&self.element.tokens.typography, self.scale),
            self.scale,
        )
    }
}
