//! Подключение второго потока кадров (`Dual-Cam`) на [`VulkanDisplayBackend`].

use raw_frame_stream::ViewfinderFrames;

use super::VulkanDisplayBackend;

impl VulkanDisplayBackend {
    /// Подключает второй поток кадров (`Dual-Cam` PiP, сессия 09) к существующему камерному бэкенду.
    #[must_use]
    pub fn with_secondary_camera_frames(mut self, frames: ViewfinderFrames) -> Self {
        if let Some(feed) = self.camera_feed.take() {
            self.camera_feed = Some(feed.with_secondary_frames(frames));
        }
        self
    }
}
