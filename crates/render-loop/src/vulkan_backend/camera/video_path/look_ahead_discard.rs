//! Кадры окна «взгляда вперёд», сброшенные без шага видео (sim-04d, пункт 2): кому они причитались и как их называет
//! журнал.
//!
//! Окно стабилизатора держит кадры, которые уже взяты из очереди видоискателя, но ещё не вышли на шаг. Когда поток
//! ушёл (переворот) или путь закрылся, эти кадры отпускаются камере и шага уже не получат. Раньше такие кадры исчезали
//! без имени: в видео журнал писал безымянный `frame_lost`, в RAW-сцене (кодера нет) не писал ничего. Теперь каждый
//! получает `frame_discarded` с номером кадра и меткой сенсора, а потеря ФАЙЛА считается только у тех кадров,
//! которые файлу причитались.

use frame_journal::record::FrameDiscardCause;

use super::state::VideoPathController;
use crate::vulkan_backend::camera::look_ahead::QueuedFrameKey;
use crate::vulkan_backend::camera::viewfinder_stats::ViewfinderStats;

/// Сброшенный кадр окна и признак «кадр причитался файлу».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct DiscardedLookAheadFrame {
    pub key: QueuedFrameKey,
    /// Файлу причитался этот кадр (идёт запись, и метка кадра лежит внутри неё): сброс — потеря файла, а не просто
    /// кадр до начала записи, после её конца или в паузе.
    pub owed_to_file: bool,
}

/// Кадры без записи (путь закрыт, кодера уже нет): файлу не причитаются.
pub(in crate::vulkan_backend::camera) fn not_owed_to_any_file(
    keys: Vec<QueuedFrameKey>,
) -> Vec<DiscardedLookAheadFrame> {
    keys.into_iter()
        .map(|key| DiscardedLookAheadFrame {
            key,
            owed_to_file: false,
        })
        .collect()
}

impl VideoPathController {
    /// Размечает сброшенные кадры: причитался ли каждый файлу идущей записи (по тому же правилу, что и кадр, вытесненный
    /// из очереди видоискателя: `EncoderSession::owes_file_frame`). Без кодера не причитается никто.
    fn tag_owed_to_file(&self, keys: Vec<QueuedFrameKey>) -> Vec<DiscardedLookAheadFrame> {
        let encoder = self.armed().and_then(|armed| armed.encoder.as_ref());
        keys.into_iter()
            .map(|key| DiscardedLookAheadFrame {
                key,
                owed_to_file: encoder.is_some_and(|encoder| encoder.owes_file_frame(key.sensor_ns)),
            })
            .collect()
    }

    /// Поток камеры ушёл: окно стабилизатора сброшено, его кадры названы (`stream_ended`), потеря файла учтена только
    /// у кадров, которые файлу причитались.
    pub(super) fn name_stream_ended_look_ahead(&self, keys: Vec<QueuedFrameKey>, stats: &mut ViewfinderStats) {
        let frames = self.tag_owed_to_file(keys);
        stats
            .video_probe_mut()
            .note_lookahead_discarded(&frames, FrameDiscardCause::StreamEnded);
    }
}
