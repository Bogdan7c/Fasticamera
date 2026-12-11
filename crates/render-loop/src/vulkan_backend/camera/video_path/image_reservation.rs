//! Заранее полученные картинки кодера: шаг видео не тратится на кадр, который кодер не может принять.
//!
//! # Зачем
//! Картинка кодера берётся (`vkAcquireNextImageKHR` без ожидания) ДО шага: ISP, шумодав и варп отрабатывают только
//! для кадра, у которого есть куда попасть в файл. Раньше после одного пробуждения без картинки кадр обрабатывался
//! «как есть», для кодера он пропадал, а работа GPU тратилась впустую (на 4K60 телефона так уходила четверть
//! кадров). Теперь правило одно: нет картинки - кадр ждёт в очереди видоискателя и шаг не начинается. Картинка
//! кодера освобождается за 5-30 мс; очередь видеопути достаточно глубока (`video_queue_depth_frames`), чтобы кадр
//! пережил это ожидание, а метка кадра - время сенсора, задержка на неё не влияет. Если очередь всё же
//! переполнилась, самый старый кадр уходит как потеря «кодер занят» (счёт - у владельца очереди и сессии камеры),
//! GPU на него не тратится.
//!
//! # Владение
//! Полученная картинка нигде не отдаётся обратно: её семафор acquire уже сигналит. Поэтому резерв живёт в
//! [`ImageReservations`] до записи копии, которая его заберёт; при закрытии кодера оставшиеся резервы делают
//! приёмник «испорченным» (отключение дождётся простоя устройства, не вешая семафор в воздухе).
//!
//! Чистая логика без GPU.

use gpu_vulkan::video_encoder_target::AcquiredEncoderImage;

/// Ответ на «можно ли начинать шаг для кадра» с точки зрения кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum ImageReservation {
    /// Кодеру кадр не нужен (запись в сбое, на паузе или закончена): шаг идёт как обычно.
    NotNeeded,
    /// Картинка кодера получена заранее (или уже была): шаг идёт, копия заберёт её без `Busy`.
    Reserved,
    /// Все картинки кодера заняты: кадр остаётся в очереди, шаг повторится на следующем пробуждении.
    WaitForImage,
}

/// Заранее полученные картинки по полосам кодера.
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct ImageReservations {
    held: Vec<(usize, AcquiredEncoderImage)>,
}

impl ImageReservations {
    /// Есть ли резерв на полосе `lane`.
    pub(in crate::vulkan_backend::camera) fn holds(&self, lane: usize) -> bool {
        self.held.iter().any(|(held_lane, _)| *held_lane == lane)
    }

    /// Запоминает полученную картинку полосы `lane` (полоса без забранного резерва второй раз не берётся:
    /// семафор acquire полосы ещё сигналит).
    pub(in crate::vulkan_backend::camera) fn hold(&mut self, lane: usize, image: AcquiredEncoderImage) {
        debug_assert!(
            !self.holds(lane),
            "вторая картинка на полосе {lane} при непотреблённом семафоре"
        );
        self.held.push((lane, image));
    }

    /// Забирает резерв полосы `lane` (копия кадра пишется в эту картинку).
    pub(in crate::vulkan_backend::camera) fn take(&mut self, lane: usize) -> Option<AcquiredEncoderImage> {
        let index = self.held.iter().position(|(held_lane, _)| *held_lane == lane)?;
        Some(self.held.swap_remove(index).1)
    }

    /// Младшая ПЕРВИЧНАЯ полоса (`lane % lanes_per_step == 0`), на которой лежит неиспользованный резерв
    /// (`None` — таких резервов нет).
    ///
    /// Инвариант владельца: картинка swapchain, однажды полученная, не возвращается драйверу, а полоса (семафор
    /// acquire, дескрипторы) принадлежит слоту шага. Поэтому резерв, который шаг получает перед кадром, обязан забрать
    /// СЛЕДУЮЩИЙ шаг ЭТОГО слота: выдача слотов спрашивает полосу резерва
    /// ([`super::encoder::EncoderSession::reserved_lane`]) и не уходит на другой слот. Иначе при пределе «держим одну
    /// картинку» (телефон: выдано 18 из `minImageCount` 18) другой слот просит вторую картинку, получает `Busy` и
    /// ждёт вечно, а резерв так и лежит нетронутым.
    ///
    /// Вторичные полосы (дубль кадра фронталки, второй заполнитель) слот не закрепляют: их резерв появляется, когда
    /// кадр шага не дошёл до записи, и достаётся следующему дублю того же слота; закрепи он слот, шаги навсегда
    /// сузились бы до одного слота.
    pub(in crate::vulkan_backend::camera) fn first_held_primary_lane(&self, lanes_per_step: usize) -> Option<usize> {
        self.held
            .iter()
            .map(|(lane, _)| *lane)
            .filter(|lane| lane % lanes_per_step == 0)
            .min()
    }

    /// Сколько резервов не забрано.
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn held_count(&self) -> usize {
        self.held.len()
    }

    /// Снимает все резервы (закрытие кодера): картинки уходят вместе с приёмником.
    pub(in crate::vulkan_backend::camera) fn clear(&mut self) -> usize {
        let count = self.held.len();
        self.held.clear();
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::{self, Handle};

    fn image(index: u32) -> AcquiredEncoderImage {
        AcquiredEncoderImage {
            image_index: index,
            frame_slot: 0,
            acquire_semaphore: vk::Semaphore::from_raw(0),
            render_finished_semaphore: vk::Semaphore::from_raw(0),
        }
    }

    #[test]
    fn a_held_image_is_taken_once_by_its_lane_only() {
        let mut reservations = ImageReservations::default();
        reservations.hold(2, image(7));
        assert!(reservations.holds(2));
        assert!(reservations.take(0).is_none(), "чужая полоса резерв не получает");
        assert_eq!(reservations.take(2).map(|taken| taken.image_index), Some(7));
        assert!(reservations.take(2).is_none(), "второй раз тот же резерв не выдаётся");
        assert_eq!(reservations.held_count(), 0);
    }

    #[test]
    fn the_lowest_primary_lane_is_reported_until_its_image_is_taken() {
        let mut reservations = ImageReservations::default();
        assert_eq!(reservations.first_held_primary_lane(2), None);
        reservations.hold(6, image(1));
        reservations.hold(4, image(2));
        assert_eq!(reservations.first_held_primary_lane(2), Some(4));
        assert!(reservations.take(4).is_some());
        assert_eq!(reservations.first_held_primary_lane(2), Some(6));
        assert!(reservations.take(6).is_some());
        assert_eq!(reservations.first_held_primary_lane(2), None);
    }

    #[test]
    fn a_stray_duplicate_lane_reserve_never_pins_a_step_slot() {
        let mut reservations = ImageReservations::default();
        // Кадр шага не дошёл до записи: вернулись обе картинки, первичная (полоса 2) и вторичная (полоса 3).
        reservations.hold(3, image(1));
        assert_eq!(
            reservations.first_held_primary_lane(2),
            None,
            "одна вторичная полоса слот не закрепляет"
        );
        reservations.hold(2, image(2));
        assert_eq!(reservations.first_held_primary_lane(2), Some(2));
        assert!(reservations.take(2).is_some());
        assert_eq!(
            reservations.first_held_primary_lane(2),
            None,
            "вторичный резерв остался, слот свободен"
        );
        assert_eq!(reservations.held_count(), 1, "картинка вторичной полосы не потеряна");
    }

    #[test]
    fn clear_reports_how_many_images_were_left_unused() {
        let mut reservations = ImageReservations::default();
        reservations.hold(0, image(1));
        reservations.hold(2, image(2));
        assert_eq!(reservations.clear(), 2);
        assert_eq!(reservations.held_count(), 0);
    }
}
