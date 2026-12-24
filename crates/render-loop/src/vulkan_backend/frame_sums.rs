//! Суммы кадров (только ПК, `sim-10`): чем доказывается, что два прогона одной сцены дали побитово те же картинки.
//!
//! Поток рендера копирует каждый кадр, отданный кодеру видео, и каждый кадр экрана в память процессора тем же
//! сабмитом (`gpu_vulkan::image_readback`), считает CRC32C сырых байтов и отдаёт приёмнику [`FrameSumSink`]. Формат не
//! переводится, выравнивания строк в копии нет — сумма считается ровно по пикселям. Приёмника нет — нет ни копий, ни
//! памяти, и путь кадра не меняется.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use ash::vk;
use gpu_vulkan::image_readback::ImageBytes;
use gpu_vulkan::swapchain::FrameReadback;

const LOG_TARGET: &str = "fasticamera::render::frame_sums";

/// Приёмник сумм кадров. Зовётся на потоке рендера: долгая работа в нём задерживает кадры.
pub trait FrameSumSink: Send + Sync + fmt::Debug {
    /// Кадр отдан кодеру видео.
    fn video(&self, frame: &VideoFrameSum);
    /// Картинка того же кадра целиком, без потерь (зовётся сразу после [`Self::video`]; выгрузка кадров, `sim-12`).
    /// Это картинка кодера до перевода в YUV. Умолчание — картинка не нужна.
    fn video_picture(&self, _frame: &VideoFrameSum, _picture: ReadyPicture) {}
    /// Кадр экрана отправлен на показ.
    fn screen(&self, frame: &ScreenFrameSum);
}

/// Приёмник, общий для бэкенда и приёмника кодера.
pub type SharedFrameSumSink = Arc<dyn FrameSumSink>;

/// Сумма одной картинки: чем посчитана и по чему.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureSum {
    /// CRC32C (Кастаньоли) сырых байтов картинки, строки плотно.
    pub crc32c: u32,
    /// Ширина картинки в пикселях.
    pub width: u32,
    /// Высота картинки в пикселях.
    pub height: u32,
    /// В каком формате лежат байты.
    pub format: SumPixelFormat,
}

/// Формат байтов, по которым посчитана сумма.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SumPixelFormat {
    /// Байты R, G, B, A.
    Rgba8,
    /// Байты B, G, R, A.
    Bgra8,
    /// 32-битное слово: R в младших 10 битах, затем G, B, A.
    A2B10G10R10,
    /// 32-битное слово: B в младших 10 битах, затем G, R, A.
    A2R10G10B10,
    /// Прочий формат (номер `VkFormat`).
    Other(i32),
}

impl SumPixelFormat {
    fn of(format: vk::Format) -> Self {
        match format {
            vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => Self::Rgba8,
            vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => Self::Bgra8,
            vk::Format::A2B10G10R10_UNORM_PACK32 => Self::A2B10G10R10,
            vk::Format::A2R10G10B10_UNORM_PACK32 => Self::A2R10G10B10,
            other => Self::Other(other.as_raw()),
        }
    }
}

/// Сумма кадра, отданного кодеру видео.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFrameSum {
    /// Номер кадра камеры (`None` — кадр не из камеры: заполнитель перехода).
    pub sequence: Option<u64>,
    /// Метка кадра в файле, наносекунды.
    pub pts_ns: i64,
    /// Сумма картинки кодера.
    pub picture: PictureSum,
}

/// Картинка кадра в памяти процессора: ровно те байты, по которым посчитана сумма.
#[derive(Clone, PartialEq, Eq)]
pub struct ReadyPicture {
    /// Ширина в пикселях.
    pub width: u32,
    /// Высота в пикселях.
    pub height: u32,
    /// В каком формате лежат байты.
    pub format: SumPixelFormat,
    /// `width * height * 4` байт построчно, без выравнивания строк.
    pub bytes: Vec<u8>,
}

impl ReadyPicture {
    pub(super) fn from_copy(image: ImageBytes) -> Self {
        Self {
            width: image.extent.width,
            height: image.extent.height,
            format: SumPixelFormat::of(image.format),
            bytes: image.bytes,
        }
    }
}

impl fmt::Debug for ReadyPicture {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Пиксели в отладочный вывод не идут: это мегабайты.
        formatter
            .debug_struct("ReadyPicture")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// Сумма кадра экрана.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenFrameSum {
    /// Номер тика экрана, на котором кадр нарисован.
    pub tick: u64,
    /// Номер кадра камеры на картинке (`None` — кадра камеры на ней нет).
    pub shown_sequence: Option<u64>,
    /// Сумма картинки экрана.
    pub picture: PictureSum,
}

/// Считает сумму скопированной картинки.
pub(super) fn picture_sum(image: &ImageBytes) -> PictureSum {
    PictureSum {
        crc32c: raw_series::crc32c::crc32c(&image.bytes),
        width: image.extent.width,
        height: image.extent.height,
        format: SumPixelFormat::of(image.format),
    }
}

/// Сколько нарисованных кадров экрана помнить в ожидании их копий: копии приходят следующим кадром, запас — на серию
/// отказов чтения.
const DRAWN_FRAMES_KEPT: usize = 16;

/// Кадр экрана, чья копия ещё не прочитана.
#[derive(Debug, Clone, Copy)]
struct DrawnScreenFrame {
    present_id: u32,
    tick: u64,
    shown_sequence: Option<u64>,
}

/// Суммы кадров экрана: сопоставляет прочитанные копии (по номеру показа) с тем, что на кадре нарисовано.
#[derive(Debug)]
pub(super) struct ScreenSums {
    sink: SharedFrameSumSink,
    drawn: VecDeque<DrawnScreenFrame>,
}

impl ScreenSums {
    pub(super) fn new(sink: SharedFrameSumSink) -> Self {
        Self {
            sink,
            drawn: VecDeque::new(),
        }
    }

    /// Тот же приёмник — для приёмника кодера.
    pub(super) fn sink(&self) -> SharedFrameSumSink {
        Arc::clone(&self.sink)
    }

    /// Кадр принят на показ под номером `present_id` (он же номер кадра цели).
    pub(super) fn note_drawn(&mut self, present_id: u32, tick: u64, shown_sequence: Option<u64>) {
        if self.drawn.len() >= DRAWN_FRAMES_KEPT {
            tracing::error!(target: LOG_TARGET, "копия кадра экрана так и не пришла: суммы нет");
            self.drawn.pop_front();
        }
        self.drawn.push_back(DrawnScreenFrame {
            present_id,
            tick,
            shown_sequence,
        });
    }

    /// Отдаёт приёмнику суммы прочитанных копий. Копии кадров, не принятых на показ, отбрасываются.
    pub(super) fn deliver(&mut self, copies: Vec<FrameReadback>) {
        for copy in copies {
            let Some(position) = self.drawn.iter().position(|frame| frame.present_id == copy.frame_index) else {
                continue;
            };
            let Some(frame) = self.drawn.remove(position) else {
                continue;
            };
            match copy.image {
                Ok(image) => self.sink.screen(&ScreenFrameSum {
                    tick: frame.tick,
                    shown_sequence: frame.shown_sequence,
                    picture: picture_sum(&image),
                }),
                Err(error) => {
                    tracing::error!(target: LOG_TARGET, %error, tick = frame.tick, "копия кадра экрана не прочитана");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(bytes: Vec<u8>) -> ImageBytes {
        ImageBytes {
            extent: vk::Extent2D { width: 2, height: 1 },
            format: vk::Format::B8G8R8A8_UNORM,
            bytes,
        }
    }

    #[derive(Debug, Default)]
    struct Collected(std::sync::Mutex<Vec<ScreenFrameSum>>);

    impl FrameSumSink for Collected {
        fn video(&self, _: &VideoFrameSum) {}
        fn screen(&self, frame: &ScreenFrameSum) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(*frame);
        }
    }

    #[test]
    fn screen_copies_are_matched_to_their_tick_and_frames_never_shown_are_dropped() {
        let collected = Arc::new(Collected::default());
        let mut sums = ScreenSums::new(Arc::clone(&collected) as SharedFrameSumSink);
        sums.note_drawn(7, 100, Some(1));
        sums.note_drawn(9, 101, None);
        let copy = |frame_index, byte| FrameReadback {
            frame_index,
            image: Ok(image(vec![byte; 8])),
        };
        // Кадр 8 нарисован, но не принят на показ: его копия никому не принадлежит.
        sums.deliver(vec![copy(7, 1), copy(8, 2), copy(9, 3)]);
        let got = collected.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let described: Vec<(u64, Option<u64>, u32)> = got
            .iter()
            .map(|frame| (frame.tick, frame.shown_sequence, frame.picture.crc32c))
            .collect();
        assert_eq!(
            described,
            vec![
                (100, Some(1), raw_series::crc32c::crc32c(&[1; 8])),
                (101, None, raw_series::crc32c::crc32c(&[3; 8])),
            ]
        );
    }

    #[test]
    fn one_changed_byte_changes_the_sum_and_the_size_and_format_are_reported() {
        let first = picture_sum(&image(vec![1, 2, 3, 4, 5, 6, 7, 8]));
        let changed = picture_sum(&image(vec![1, 2, 3, 4, 5, 6, 7, 9]));
        assert_ne!(first.crc32c, changed.crc32c, "один байт пикселя обязан менять сумму");
        assert_eq!(first, picture_sum(&image(vec![1, 2, 3, 4, 5, 6, 7, 8])));
        assert_eq!((first.width, first.height, first.format), (2, 1, SumPixelFormat::Bgra8));
    }
}
