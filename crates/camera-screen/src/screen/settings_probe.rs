//! Пробы тестов страницы настроек: узкие запросы к сцене вместо доступа к её полям из тестов.

use ui_core::geometry::Rect;

use super::CameraScreen;
use crate::settings_page::PageContent;
use shell_contract::clock::MonotonicNanos;

impl CameraScreen {
    /// Содержимое страницы, как её построила сцена; `None` — страницы в сцене нет.
    pub(crate) fn settings_page_content(&self) -> Option<&PageContent> {
        self.stage.as_ref()?.settings_page().content()
    }

    /// Рамка строки страницы с подписью `label` (pt, с учётом прокрутки).
    pub(crate) fn settings_row_frame(&self, label: &str) -> Option<Rect> {
        self.stage.as_ref()?.settings_page().row_frame_of(label)
    }

    /// Рамка кнопки «назад» страницы (pt).
    pub(crate) fn settings_back_frame(&self) -> Option<Rect> {
        self.stage.as_ref()?.settings_page().back_frame()
    }

    /// Смещение прокрутки страницы (pt).
    pub(crate) fn settings_scroll_offset(&self, now: MonotonicNanos) -> Option<f64> {
        self.stage.as_ref()?.settings_page().scroll_offset(now)
    }

    /// Положение ползунка переключателя строки `label`.
    pub(crate) fn settings_knob_progress(&self, label: &str, now: MonotonicNanos) -> Option<f32> {
        self.stage.as_ref()?.settings_page().knob_progress_of(label, now)
    }
}
