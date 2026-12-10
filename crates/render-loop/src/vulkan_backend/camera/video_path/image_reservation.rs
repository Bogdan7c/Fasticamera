//! Заранее полученные картинки кодера: шаг видео не тратится на кадр, который кодер не может принять.
//!
//! # Зачем
//! Раньше картинка кодера бралась (`vkAcquireNextImageKHR` без ожидания) уже ПОСЛЕ записи всего шага: ISP, шумодав
//! и варп отрабатывали полностью, и только потом выяснялось, что кодер держит все картинки (`Busy`): кадр терялся,
//! а работа GPU пропадала впустую (на 4K60 телефона так уходила четверть кадров). Теперь картинка берётся ДО шага:
//! нет картинки - кадр остаётся в очереди видоискателя (она ограничена, переполнение считается потерей камеры) и
//! шаг повторяется на следующем пробуждении. Картинка кодера освобождается за 5-30 мс, поэтому обычно кадр не
//! теряется, а лишь немного задерживается; метка кадра - время сенсора, задержка на неё не влияет.
//!
//! # Предел ожидания
//! Бесконечно держать кадры нельзя: экран берёт картинку превью из выхода шага, и очередь переполнилась бы. После
//! предела ожидания ([`MAX_ENCODER_IMAGE_WAIT_WAKES`]) шаг идёт как раньше: кадр обработается для экрана, а кодеру
//! его не достанется (честный `Busy`, считается).
//!
//! # Владение
//! Полученная картинка нигде не отдаётся обратно: её семафор acquire уже сигналит. Поэтому резерв живёт в
//! [`ImageReservations`] до записи копии, которая его заберёт; при закрытии кодера оставшиеся резервы делают
//! приёмник «испорченным» (отключение дождётся простоя устройства, не вешая семафор в воздухе).
//!
//! Чистая логика без GPU.

use gpu_vulkan::video_encoder_target::AcquiredEncoderImage;

/// Сколько пробуждений подряд шаг может ждать картинку кодера, прежде чем кадр пойдёт «как есть». Одно: очередь
/// видоискателя вмещает `max_queued = 2` кадра (`ViewfinderPacing::EveryFrame`), и на втором ожидании следующий кадр
/// камеры вытеснил бы ждущий старейший (потеря камеры вместо потери кодера, суммарно хуже). Одного пробуждения
/// (~17 мс) хватает на измеренное на OnePlus 11 освобождение картинки (p50 ~7 мс, p90 ~11 мс). Значение обязано
/// оставаться меньше `max_queued` очереди видоискателя.
pub(in crate::vulkan_backend::camera) const MAX_ENCODER_IMAGE_WAIT_WAKES: u32 = 1;

/// Ответ на «можно ли начинать шаг для кадра» с точки зрения кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum ImageReservation {
    /// Кодеру кадр не нужен (запись в сбое, на паузе или закончена): шаг идёт как обычно.
    NotNeeded,
    /// Картинка кодера получена заранее (или уже была): шаг идёт, копия заберёт её без `Busy`.
    Reserved,
    /// Все картинки кодера заняты: кадр остаётся в очереди, шаг повторится на следующем пробуждении.
    WaitForImage,
    /// Картинки нет уже [`MAX_ENCODER_IMAGE_WAIT_WAKES`] пробуждений: шаг идёт, кадр не достанется кодеру.
    GraceExpired,
}

/// Заранее полученные картинки по полосам кодера и счёт пробуждений ожидания.
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) struct ImageReservations {
    held: Vec<(usize, AcquiredEncoderImage)>,
    busy_wakes: u32,
    /// Предел ожидания в пробуждениях (A/B `video_path_ab.encoder_image_wait`; продукт — [`MAX_ENCODER_IMAGE_WAIT_WAKES`]).
    max_wait_wakes: u32,
}

impl Default for ImageReservations {
    fn default() -> Self {
        Self::with_max_wait_wakes(MAX_ENCODER_IMAGE_WAIT_WAKES)
    }
}

impl ImageReservations {
    /// Резервы с заданным пределом ожидания; `0` — не ждать вовсе (кадр без картинки идёт «как есть»).
    pub(in crate::vulkan_backend::camera) fn with_max_wait_wakes(max_wait_wakes: u32) -> Self {
        Self {
            held: Vec::new(),
            busy_wakes: 0,
            max_wait_wakes,
        }
    }

    /// Предел ожидания в пробуждениях (проверка, что переключатель A/B дошёл до владельца).
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn max_wait_wakes(&self) -> u32 {
        self.max_wait_wakes
    }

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
        self.busy_wakes = 0;
    }

    /// Забирает резерв полосы `lane` (копия кадра пишется в эту картинку).
    pub(in crate::vulkan_backend::camera) fn take(&mut self, lane: usize) -> Option<AcquiredEncoderImage> {
        let index = self.held.iter().position(|(held_lane, _)| *held_lane == lane)?;
        Some(self.held.swap_remove(index).1)
    }

    /// Кодеру картинка не понадобилась или уже есть: счёт ожидания начинается заново.
    pub(in crate::vulkan_backend::camera) fn note_not_waiting(&mut self) {
        self.busy_wakes = 0;
    }

    /// Все картинки кодера заняты на этом пробуждении: ждать ещё или пускать кадр как есть.
    pub(in crate::vulkan_backend::camera) fn note_busy(&mut self) -> ImageReservation {
        if self.busy_wakes >= self.max_wait_wakes {
            self.busy_wakes = 0;
            return ImageReservation::GraceExpired;
        }
        self.busy_wakes += 1;
        ImageReservation::WaitForImage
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
    fn waiting_is_bounded_and_then_the_frame_goes_as_is() {
        let mut reservations = ImageReservations::default();
        let answers: Vec<ImageReservation> = (0..MAX_ENCODER_IMAGE_WAIT_WAKES + 2)
            .map(|_| reservations.note_busy())
            .collect();
        let waits = MAX_ENCODER_IMAGE_WAIT_WAKES as usize;
        assert!(answers[..waits].iter().all(|a| *a == ImageReservation::WaitForImage));
        assert_eq!(answers[waits], ImageReservation::GraceExpired);
        // После отпущенного кадра следующий снова получает полный срок ожидания.
        assert_eq!(answers[waits + 1], ImageReservation::WaitForImage);
    }

    #[test]
    fn a_zero_wait_limit_lets_the_frame_go_at_once_every_time() {
        let mut reservations = ImageReservations::with_max_wait_wakes(0);
        for _ in 0..3 {
            assert_eq!(reservations.note_busy(), ImageReservation::GraceExpired);
        }
    }

    #[test]
    fn a_ready_image_or_no_need_restarts_the_wait() {
        let mut reservations = ImageReservations::default();
        for _ in 0..MAX_ENCODER_IMAGE_WAIT_WAKES {
            assert_eq!(reservations.note_busy(), ImageReservation::WaitForImage);
        }
        reservations.note_not_waiting();
        assert_eq!(reservations.note_busy(), ImageReservation::WaitForImage);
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
