//! Публикация ручек установленного экрана для прогона сцены на ПК (`scene_replay`).

use std::sync::Arc;

use super::CameraScreenService;
use crate::scene_replay::{ScreenHandle, ScreenRemote};

impl CameraScreenService {
    /// Ячейка, куда класть ручки экрана. Зовётся сборкой до первой установки экрана.
    pub(crate) fn set_remote(&mut self, remote: ScreenRemote) {
        self.remote = remote;
    }

    /// Экран поставлен: отдаёт писателя его входа, доску отчёта и состояние службы видео.
    pub(super) fn publish_remote(&self) {
        let (Some(injector), Some(board)) = (self.input_injector(), &self.board) else {
            return;
        };
        self.remote.publish(ScreenHandle {
            injector,
            board: Arc::clone(board),
            video: self.video.state_probe(),
        });
    }
}
