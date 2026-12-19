//! Движок камеры узнаёт, что идёт запись, и что она кончилась.
//!
//! От этого факта зависят решения движка, а не картинка: `Lock Camera` держит задний объектив, фонарик `Auto` один раз
//! решает на старте, пересборка потока запрещена. Записей у приложения две — видеофайл и RAW-сцена, — и для камеры они
//! одинаковы (решение владельца 19.12.2026: сцена ведёт себя как видео). Поэтому пара команд живёт в одном месте, а
//! старт, откат старта и стоп обеих записей зовут её.

use camera_contract::flash::VideoRecordingActivity;
use camera_contract::zoom::{StandbyPolicy, VideoLensLockPolicy};

use super::service::{ProductVideoRecorder, log_camera_send};

impl ProductVideoRecorder {
    /// Запись начинается: движок держит защёлку фонарика `Auto` и блокировку заднего объектива из настройки.
    pub(crate) fn tell_camera_recording_started(&self) {
        let Some(camera) = self.camera() else { return };
        log_camera_send(
            "set_video_recording_activity",
            camera.set_video_recording_activity(VideoRecordingActivity::Active),
        );
        log_camera_send(
            "set_video_lens_lock",
            camera.set_video_lens_lock(self.lock_camera_policy()),
        );
    }

    /// Записи больше нет (стоп или откат старта): объектив свободен, защёлка снята. Порядок обратный старту.
    pub(crate) fn tell_camera_recording_stopped(&self) {
        let Some(camera) = self.camera() else { return };
        log_camera_send(
            "set_video_lens_lock",
            camera.set_video_lens_lock(VideoLensLockPolicy::Unlocked),
        );
        log_camera_send(
            "set_video_recording_activity",
            camera.set_video_recording_activity(VideoRecordingActivity::Inactive),
        );
    }

    /// Когда соседнюю камеру можно держать тёплой. Видео этого не ограничивает, сцена — ограничивает на своё время.
    pub(crate) fn tell_camera_standby_policy(&self, policy: StandbyPolicy) {
        let Some(camera) = self.camera() else { return };
        log_camera_send("set_standby_policy", camera.set_standby_policy(policy));
    }

    /// Сцена кончилась: если за её время поток пересобрался не под тумблер «RAW Scene» (камеру перевернули сразу после
    /// стопа, тумблер выключили посреди сцены), поток собирается заново. Зовётся ПОСЛЕ
    /// [`Self::tell_camera_recording_stopped`]: пока движок считает, что запись идёт, он пересборку отвергает.
    pub(crate) fn settle_stream_after_scene(&self) {
        self.arming.settle_stream_after_scene();
    }
}
