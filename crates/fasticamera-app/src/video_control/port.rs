//! Порт экрана к службе видеозаписи: тонкая ручка на потоке рендера, только короткие операции под блокировкой.

use std::sync::Arc;

use camera_screen::{VideoCommandSubmission, VideoRecorderUpdate, VideoScreenIntent};

use super::shared::{ControlShared, ScreenAttachment};
use crate::camera_screen_video::{VideoPortContext, VideoScreenPort};

/// Подключение одного экрана к долгоживущей службе. Уничтожение порта (снятие экрана) не трогает запись: она
/// принадлежит службе, и свежий экран подхватит её через новое подключение.
pub struct VideoControlPort {
    shared: Arc<ControlShared>,
    attachment: ScreenAttachment,
    /// Последний отправленный контекст: блокировка берётся, только если контекст изменился.
    last_sent_context: Option<VideoPortContext>,
}

impl VideoControlPort {
    pub(super) fn new(shared: Arc<ControlShared>, attachment: ScreenAttachment) -> Self {
        Self {
            shared,
            attachment,
            last_sent_context: None,
        }
    }
}

impl VideoScreenPort for VideoControlPort {
    fn submit(&mut self, intent: VideoScreenIntent, ctx: &VideoPortContext) -> VideoCommandSubmission {
        self.shared.submit(self.attachment, intent, ctx)
    }

    fn update_context(&mut self, ctx: &VideoPortContext) {
        if self.last_sent_context.as_ref() == Some(ctx) {
            return;
        }
        self.shared.update_context(self.attachment, ctx);
        self.last_sent_context = Some(ctx.clone());
    }

    fn poll_updates(&mut self) -> VideoRecorderUpdate {
        self.shared.take_updates(self.attachment)
    }
}

impl Drop for VideoControlPort {
    fn drop(&mut self) {
        self.shared.detach_screen(self.attachment);
    }
}
