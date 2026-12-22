//! Типы запросов и результатов кадра «фото во время записи видео» (`VD19` / A1).
//!
//! Нейтральный словарь между приложением (`fasticamera-app`), mailbox-командами потока рендера и
//! `vulkan_backend::camera::video_still`. Захват идёт прямо из активного `VideoOutputImage`
//! (`VideoFastIsp`) в разрешении видеопотока, без смены режима сенсора и без пропуска видеокадров.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use camera_contract::geometry::PixelSize;
use shell_contract::surface::NativeSurface;
use still_contract::shot::{OwnedPixels, PixelStorageSizeMismatch, Rgba8Image};

/// Итоговый формат фото, снятого из видеопотока.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoStillKind {
    Heif,
    Jpeg,
}

/// Целевой формат фото во время записи видео.
pub enum VideoStillFormat {
    /// HEIF 8-bit прямо через `EncoderInputTarget` + `HeifSurfaceEncoder` без чтения пикселей на CPU.
    Heif {
        /// Входная поверхность аппаратного HEIF-кодера (`ANativeWindow`).
        surface: NativeSurface,
    },
    /// JPEG через асинхронный readback 8-bit RGBA в память хоста (`HostReadbackBuffer`).
    Jpeg,
}

impl std::fmt::Debug for VideoStillFormat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Heif { .. } => formatter.write_str("VideoStillFormat::Heif"),
            Self::Jpeg => formatter.write_str("VideoStillFormat::Jpeg"),
        }
    }
}

/// Срок ответа рендера на одно видеофото, считая ОТ СОЗДАНИЯ ЗАПРОСА (а не от старта GPU-работы): МЕНЬШЕ ожидания
/// приложения (`GPU_STILL_TIMEOUT` = 5 с в `fasticamera-app`, оно тоже идёт от создания запроса). Рендер обязан успеть
/// сам назвать этап, на котором завис (или сказать, что команда пролежала в очереди), прежде чем приложение скажет
/// «таймаут». Раньше срок шёл от старта работы, и команда, прождавшая в ящике занятого потока 2 с, получала ещё 3 с:
/// приложение сдавалось раньше ответа рендера (телефон 09.12: «рендер не ответил за 5000 мс»).
pub const VIDEO_STILL_REPLY_DEADLINE: Duration = Duration::from_secs(3);

/// Ответ на запрос видеофото: готовый кадр либо типизированный отказ с причиной.
pub type VideoStillAnswer = Result<VideoStillCaptureResult, String>;

/// Дошёл ли ответ до получателя ([`StillResponder::send`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StillDelivery {
    /// Ответ лежит в канале получателя.
    Delivered,
    /// Получатель уже ушёл (приложение бросило ожидание): отвечать больше некому, это не ошибка рендера.
    ReceiverGone,
}

/// Одноразовый канал ответа на видеофото с ГАРАНТИЕЙ ответа: запрос не может «потеряться молча».
///
/// Приложение ждёт ответ с таймаутом; тихо брошенный запрос (команда уничтожена до исполнения, сессия
/// пересоздана, сбой бэкенда) выглядел бы для него как «GPU завис». Поэтому `Drop` недоставленного ответа сам
/// отправляет отказ «запрос брошен без ответа» — у каждого запроса ровно один итог: кадр или причина отказа.
pub struct StillResponder {
    /// `None` — ответ уже отправлен (или получатель ушёл), `Drop` ничего не добавляет.
    sender: Option<mpsc::SyncSender<VideoStillAnswer>>,
}

impl StillResponder {
    /// Оборачивает отправляющую половину одноразового канала (ёмкость канала — 1).
    pub fn new(sender: mpsc::SyncSender<VideoStillAnswer>) -> Self {
        Self { sender: Some(sender) }
    }

    /// Отправляет итог и закрывает канал. Не блокируется: канал ёмкостью 1 всегда свободен для единственного ответа.
    pub fn send(mut self, answer: VideoStillAnswer) -> StillDelivery {
        self.deliver(answer)
    }

    fn deliver(&mut self, answer: VideoStillAnswer) -> StillDelivery {
        match self.sender.take() {
            Some(sender) => match sender.try_send(answer) {
                Ok(()) => StillDelivery::Delivered,
                Err(_) => StillDelivery::ReceiverGone,
            },
            None => StillDelivery::ReceiverGone,
        }
    }
}

impl Drop for StillResponder {
    fn drop(&mut self) {
        if self.sender.is_some() {
            let _ = self.deliver(Err(ABANDONED_WITHOUT_ANSWER.to_owned()));
        }
    }
}

impl std::fmt::Debug for StillResponder {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StillResponder")
            .field("answered", &self.sender.is_none())
            .finish()
    }
}

/// Причина отказа, которую получает приложение, когда запрос уничтожили, так и не ответив на него.
pub const ABANDONED_WITHOUT_ANSWER: &str =
    "запрос видеофото брошен рендером без ответа (команда уничтожена до исполнения)";

/// Запрос на захват одного фото из активного `VideoFastIsp` во время записи видео.
pub struct VideoStillRequest {
    /// Желаемый контейнер/кодек фото (`HEIF` или `JPEG`).
    pub format: VideoStillFormat,
    /// Одноразовый ответ после завершения асинхронной GPU-работы и чтения/показа (или отказ с причиной).
    pub responder: StillResponder,
    /// Когда приложение создало запрос (момент часов порта, `TimeSource::instant`). Срок ответа рендера считается ОТ
    /// ЭТОГО момента, а не от начала GPU-работы:
    /// приложение ждёт со своего «сейчас», и время, которое команда пролежала в ящике занятого потока рендера, —
    /// такая же часть ожидания (иначе рендер «успевал бы» по своим часам, а приложение уже сказало «таймаут»).
    requested_at: Instant,
}

impl VideoStillRequest {
    /// Новый запрос. `requested_at` — «сейчас» по тем же часам порта, что у потока рендера: сам запрос часов не
    /// читает, потому что живёт на потоке приложения и своих часов не имеет.
    pub fn new(format: VideoStillFormat, responder: StillResponder, requested_at: Instant) -> Self {
        Self {
            format,
            responder,
            requested_at,
        }
    }

    /// Запрос, созданный `already_waited` назад (команда уже пролежала в очереди столько же): для стендов и
    /// диагностики, которым нужен запрос с известным возрастом без реального ожидания.
    #[must_use]
    pub fn aged_by(mut self, already_waited: Duration) -> Self {
        self.requested_at = self
            .requested_at
            .checked_sub(already_waited)
            .unwrap_or(self.requested_at);
        self
    }

    /// Момент создания запроса (начало отсчёта срока ответа).
    pub fn requested_at(&self) -> Instant {
        self.requested_at
    }
}

impl std::fmt::Debug for VideoStillRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VideoStillRequest")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

/// Где лежат пиксели готового видеофото.
///
/// Разные варианты — разные ответы на вопрос «что делать дальше»: у HEIF пикселей на стороне хоста нет вовсе, у JPEG
/// они лежат в памяти, куда их записал GPU, и уходят потребителю БЕЗ копирования (владение, не байты).
#[derive(Debug, Clone)]
pub enum VideoStillPixels {
    /// HEIF: кадр уже показан в поверхность аппаратного кодера (GPU-в-GPU), на стороне хоста пикселей нет.
    InEncoderSurface,
    /// JPEG: картинка RGBA8 над памятью, видимой процессору, куда её записал GPU. Клон картинки делит то же
    /// хранилище (`Arc`), байты не копируются; память освобождается, когда уйдёт последний владелец.
    Rgba8(Rgba8Image),
}

impl VideoStillPixels {
    /// Картинка из байтов в обычной памяти процесса (CPU-пути и тестовые рендеры): `width * height * 4` байт RGBA8.
    /// Боевой путь рендера строит картинку над памятью GPU без копирования, этот конструктор ему не нужен.
    pub fn owned_rgba8(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, PixelStorageSizeMismatch> {
        let size = PixelSize { width, height };
        Rgba8Image::new(size, Arc::new(OwnedPixels(rgba))).map(Self::Rgba8)
    }
}

impl PartialEq for VideoStillPixels {
    /// Сравнение по содержимому (размер и байты): нужно тестам, `Rgba8Image` само равенства не даёт.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::InEncoderSurface, Self::InEncoderSurface) => true,
            (Self::Rgba8(left), Self::Rgba8(right)) => {
                left.size() == right.size() && left.rgba_bytes() == right.rgba_bytes()
            }
            _ => false,
        }
    }
}

impl Eq for VideoStillPixels {}

/// Готовый результат фото во время видеозаписи, снятого из `VideoFastIsp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoStillCaptureResult {
    /// Итоговый формат фото.
    pub kind: VideoStillKind,
    /// Ширина фото (равна целевому разрешению видео).
    pub width: u32,
    /// Высота фото (равна целевому разрешению видео).
    pub height: u32,
    /// Пиксели: у JPEG — картинка `R8G8B8A8_UNORM` без копирования байт, у HEIF — уже в поверхности кодера.
    pub pixels: VideoStillPixels,
    /// Таймштамп сенсора исходного кадра видео-ISP, нс.
    pub sensor_timestamp_nanos: i64,
    /// Номер кадра сенсора.
    pub sequence: u64,
}

impl VideoStillCaptureResult {
    /// Байты RGBA8 для JPEG-кодирования; `None` — пикселей на стороне хоста нет (HEIF, кадр в поверхности кодера).
    pub fn rgba_bytes(&self) -> Option<&[u8]> {
        match &self.pixels {
            VideoStillPixels::Rgba8(image) => Some(image.rgba_bytes()),
            VideoStillPixels::InEncoderSurface => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_result() -> VideoStillCaptureResult {
        let image = Rgba8Image::new(PixelSize { width: 4, height: 2 }, Arc::new(OwnedPixels(vec![7; 32])))
            .expect("32 байта = 4x2 RGBA");
        VideoStillCaptureResult {
            kind: VideoStillKind::Jpeg,
            width: 4,
            height: 2,
            pixels: VideoStillPixels::Rgba8(image),
            sensor_timestamp_nanos: 11,
            sequence: 3,
        }
    }

    #[test]
    fn a_sent_answer_reaches_the_receiver_exactly_once() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let responder = StillResponder::new(sender);
        assert_eq!(responder.send(Ok(sample_result())), StillDelivery::Delivered);
        assert_eq!(receiver.try_recv().expect("ответ лежит в канале"), Ok(sample_result()));
        assert!(
            matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Disconnected)),
            "второго ответа нет, канал закрыт"
        );
    }

    #[test]
    fn a_refusal_keeps_its_reason() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let _ = StillResponder::new(sender).send(Err("слот занят".to_owned()));
        assert_eq!(
            receiver.try_recv().expect("отказ лежит в канале"),
            Err("слот занят".to_owned())
        );
    }

    /// Корень отказа «таймаут GPU видеофото»: брошенный запрос молчал, приложение ждало весь срок. Теперь `Drop`
    /// отвечает типизированным отказом сразу.
    #[test]
    fn a_dropped_request_answers_with_a_typed_refusal_instead_of_silence() {
        let (sender, receiver) = mpsc::sync_channel(1);
        drop(StillResponder::new(sender));
        assert_eq!(
            receiver.try_recv().expect("брошенный запрос обязан ответить"),
            Err(ABANDONED_WITHOUT_ANSWER.to_owned())
        );
    }

    #[test]
    fn a_vanished_receiver_is_reported_not_panicked_on() {
        let (sender, receiver) = mpsc::sync_channel(1);
        drop(receiver);
        let responder = StillResponder::new(sender);
        assert_eq!(responder.send(Ok(sample_result())), StillDelivery::ReceiverGone);
    }

    #[test]
    fn dropping_after_the_answer_adds_nothing() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let _ = StillResponder::new(sender).send(Ok(sample_result()));
        let _ = receiver.try_recv().expect("единственный ответ");
        assert!(matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
    }
}

#[cfg(test)]
mod pixels_tests {
    use super::*;

    fn image(fill: u8) -> Rgba8Image {
        Rgba8Image::new(PixelSize { width: 2, height: 1 }, Arc::new(OwnedPixels(vec![fill; 8]))).expect("8 байт")
    }

    /// Результат JPEG отдаёт байты картинки как есть, у HEIF на стороне хоста байт нет.
    #[test]
    fn only_a_jpeg_result_exposes_host_bytes() {
        let jpeg = VideoStillCaptureResult {
            kind: VideoStillKind::Jpeg,
            width: 2,
            height: 1,
            pixels: VideoStillPixels::Rgba8(image(5)),
            sensor_timestamp_nanos: 0,
            sequence: 0,
        };
        assert_eq!(jpeg.rgba_bytes(), Some([5_u8; 8].as_slice()));
        let heif = VideoStillCaptureResult {
            kind: VideoStillKind::Heif,
            pixels: VideoStillPixels::InEncoderSurface,
            ..jpeg.clone()
        };
        assert_eq!(heif.rgba_bytes(), None);
    }

    /// Равенство пикселей — по содержимому: другое число или другой вариант — не равны; клон делит хранилище.
    #[test]
    fn pixels_compare_by_content_and_a_clone_shares_the_storage() {
        assert_eq!(VideoStillPixels::Rgba8(image(1)), VideoStillPixels::Rgba8(image(1)));
        assert_ne!(VideoStillPixels::Rgba8(image(1)), VideoStillPixels::Rgba8(image(2)));
        assert_ne!(VideoStillPixels::Rgba8(image(1)), VideoStillPixels::InEncoderSurface);
        let original = image(9);
        let VideoStillPixels::Rgba8(cloned) = VideoStillPixels::Rgba8(original.clone()).clone() else {
            unreachable!("клон того же варианта")
        };
        assert!(
            std::ptr::eq(original.rgba_bytes().as_ptr(), cloned.rgba_bytes().as_ptr()),
            "клон картинки не копирует байты"
        );
    }
}
