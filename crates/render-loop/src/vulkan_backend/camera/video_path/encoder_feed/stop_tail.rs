//! Хвост стопа у кормления кодера (sim-04d, пункт 12): срок ожидания, границы стопа и закрытие файла, когда ждать
//! кадров уже некому.
//!
//! # Что здесь решается
//! * **Срок хвоста** ([`EncoderFeed::with_stop_tail_limit`]): кадр границы стопа доходит до файла через окно
//!   «взгляда вперёд» стабилизатора, поэтому постоянные 200 мс короче честной задержки режима (`Horizon`, 133 мс на
//!   30 к/с и медленная камера). Срок = базовые 200 мс + задержка взгляда вперёд взведённого пути.
//! * **Поток ушёл, стоп принят** ([`EncoderFeed::due_filler_for_gone_stream`], [`EncoderFeed::close_stop_for_gone_stream`]):
//!   новых кадров не будет, ждать нечего. Заполнитель дописывает слоты до границы стопа (не дальше неё), и файл
//!   закрывается сразу, без `stop_tail_timeout`.
//! * **Граница стопа в шкале меток файла** ([`EncoderFeed::within_stop_boundary`]): слоты заполнителя никогда не
//!   лежат за концом файла.
//! * **Факты для журнала** ([`StopTailFacts`]): чего не хватило файлу, когда хвост всё же не дождался.

use std::time::Duration;

use frame_journal::record::EventRecord;

use super::EncoderFeed;
use crate::vulkan_backend::camera::video_path::transition_filler::FillerSlot;

/// Что известно о хвосте стопа в момент, когда он не дождался кадра границы (поля `stop_tail_timeout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct StopTailFacts {
    /// Граница стопа — метка сенсора, до которой файл должен был дойти. `None` — стоп не принимался.
    pub boundary_ns: Option<i64>,
    /// Метка сенсора последнего кадра, записанного в файл. `None` — файл кадров не получил.
    pub last_written_sensor_ns: Option<i64>,
}

impl StopTailFacts {
    /// Событие журнала `stop_tail_timeout` с этими фактами.
    pub(in crate::vulkan_backend::camera) fn into_event(self) -> EventRecord {
        EventRecord::StopTailTimeout {
            boundary_ns: self.boundary_ns,
            last_written_sensor_ns: self.last_written_sensor_ns,
        }
    }
}

impl EncoderFeed {
    /// Срок ожидания кадра границы стопа этого подключения. Меньше базового [`super::STOP_TAIL_STALL`] не бывает:
    /// срок только удлиняют задержкой взгляда вперёд пути.
    #[must_use]
    pub(in crate::vulkan_backend::camera) fn with_stop_tail_limit(mut self, limit: Duration) -> Self {
        self.stop_tail_limit = limit.max(super::STOP_TAIL_STALL);
        self
    }

    /// Действующий срок хвоста стопа.
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn stop_tail_limit(&self) -> Duration {
        self.stop_tail_limit
    }

    /// Факты хвоста для журнала: граница стопа и последний записанный кадр.
    pub(in crate::vulkan_backend::camera) fn stop_tail_facts(&self) -> StopTailFacts {
        StopTailFacts {
            boundary_ns: self.stop.map(|stop| stop.ends_at),
            last_written_sensor_ns: self.last_written_sensor_ts_ns(),
        }
    }

    /// Граница стопа в шкале меток файла (`ends_at` минус сдвиг пауз); `None` — стоп не принят.
    fn stop_boundary_pts_ns(&self) -> Option<i64> {
        let stop = self.stop?;
        let offset = self.offset_for(stop.ends_at).unwrap_or_else(|| self.latest_offset());
        Some(stop.ends_at.saturating_sub(offset.as_nanos()))
    }

    /// Оставляет слоты заполнителя не позже границы принятого стопа; без стопа — все.
    pub(super) fn within_stop_boundary(&self, mut slots: Vec<FillerSlot>) -> Vec<FillerSlot> {
        if let Some(boundary) = self.stop_boundary_pts_ns() {
            slots.retain(|slot| slot.pts_ns <= boundary);
        }
        slots
    }

    /// Стоп принят, а поток камеры ушёл: слоты заполнителя от последнего кадра до границы стопа, без «запаса в два
    /// периода» (кадров новой камеры не будет, слот не вольётся в живой кадр). Пусто — дописывать нечего (нет якоря,
    /// пауза, граница уже достигнута, окно заполнителя закрыто или молчит по предохранителю).
    pub(in crate::vulkan_backend::camera) fn due_filler_for_gone_stream(&self, now_mono_ns: i64) -> Vec<FillerSlot> {
        let (Some(_), Some(last_pts), Some(boundary)) = (self.anchor, self.last_pts, self.stop_boundary_pts_ns())
        else {
            return Vec::new();
        };
        if self.stop_reached || self.is_paused() {
            return Vec::new();
        }
        self.filler
            .due_slots_through(last_pts, boundary, self.period_ns, self.recording_clock_ns(now_mono_ns))
    }

    /// Стоп принят, поток ушёл, заполнитель дописал всё, что мог: файл закрывается без ожидания кадра границы.
    /// `true` — закрыт именно сейчас (стоп принят, а файл ещё не был закрыт).
    pub(in crate::vulkan_backend::camera) fn close_stop_for_gone_stream(&mut self) -> bool {
        if self.stop.is_none() || self.stop_reached {
            return false;
        }
        self.stop_reached = true;
        self.duplicates.abandon_pending();
        true
    }
}
