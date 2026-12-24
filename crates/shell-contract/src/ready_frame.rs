//! Готовый кадр записи для приёмника на ПК (`sim-12`).
//!
//! На телефоне кадр уходит в поверхность системного кодера, и никто, кроме кодера, его не видит. На ПК за портом записи
//! стоит обычный процесс, которому нужны байты. Этот модуль — договор между рендером и таким приёмником:
//!
//! * приёмник ([`ReadyFrameReceiver`]) один раз называет, в каком виде ему нужны кадры ([`ReadyFrameRequest`]);
//! * рендер отдаёт кадр ([`ReadyFrame`]) только тогда, когда видеокарта его закончила: ждать приёмнику нечего;
//! * память кадра принадлежит рендеру. Приёмник держит её, пока жив [`ReadyFrame::memory`]; `Drop` возвращает буфер.
//!
//! Кто приёмник (кодер, файл, тест), рендер не знает. Vulkan и его картинки наружу не выходят.
//!
//! # Когда свободных буферов нет
//! Приёмник, который не успевает, держит буферы дольше. Что делать рендеру, решает приёмник ([`WhenBuffersAreTaken`]):
//! в живом темпе кадр пропускается и попадает в журнал как `encoder_busy`, в пошаговом прогоне рендер ждёт, и
//! пропусков не бывает вовсе.

use std::fmt;
use std::num::NonZeroU32;
use std::time::Duration;

/// Раскладка пикселей готового кадра. Обе — YUV 4:2:0 с ограниченным диапазоном (телевизионным), строки плотно, без
/// выравнивания: плоскость яркости, сразу за ней плоскость цвета с чередованием Cb, Cr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadyFramePixels {
    /// 8 бит на отсчёт, 1,5 байта на пиксель.
    Nv12,
    /// 10 бит в старших битах 16-битного слова (младший байт первым), 3 байта на пиксель.
    P010,
}

impl ReadyFramePixels {
    /// Сколько байт занимает один отсчёт яркости или цвета.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Nv12 => 1,
            Self::P010 => 2,
        }
    }

    /// Сколько байт занимает кадр. Стороны кадра обязаны быть чётными (4:2:0), иначе — `None`.
    pub const fn frame_bytes(self, width: u32, height: u32) -> Option<usize> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return None;
        }
        let luma_samples = width as usize * height as usize;
        // Цвет хранится вчетверо реже яркости, но парами Cb и Cr — это ещё половина отсчётов яркости.
        Some((luma_samples + luma_samples / 2) * self.bytes_per_sample())
    }
}

/// Матрица перевода RGB в YUV. Обязана совпасть с цветовой меткой файла, иначе плеер покажет сдвинутые цвета.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadyFrameMatrix {
    /// ITU-R BT.709 — обычное видео SDR.
    Bt709,
    /// ITU-R BT.2020 с непостоянной яркостью — HLG и PQ.
    Bt2020NonConstant,
}

/// Что делает рендер, когда приёмник держит все буферы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenBuffersAreTaken {
    /// Пропустить кадр и записать потерю: живой темп важнее полноты.
    SkipFrame,
    /// Подождать буфер настоящее (не виртуальное) время, но не дольше предела; истёк — это ошибка приёмника.
    WaitAtMost(Duration),
}

/// В каком виде приёмнику нужны кадры. Называется один раз при подключении и до отключения не меняется.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadyFrameRequest {
    /// Раскладка пикселей.
    pub pixels: ReadyFramePixels,
    /// Матрица перевода в YUV.
    pub matrix: ReadyFrameMatrix,
    /// Сколько кадров рендер готов держать у приёмника одновременно (число буферов).
    pub buffers: NonZeroU32,
    /// Что делать, когда все буферы у приёмника.
    pub when_taken: WhenBuffersAreTaken,
}

/// Память готового кадра. `Drop` возвращает буфер рендеру, поэтому держать её дольше нужного нельзя.
pub trait ReadyFrameMemory: Send {
    /// Байты кадра: ровно [`ReadyFramePixels::frame_bytes`] штук.
    fn bytes(&self) -> &[u8];
}

/// Кадр, который видеокарта закончила.
pub struct ReadyFrame {
    /// Номер показа у этого подключения: с единицы, без пропусков; тот же, что в журнале `encoder_present`.
    pub present_id: u32,
    /// Метка на шкале файла: метка сенсора `CLOCK_BOOTTIME` за вычетом пауз, нс.
    pub pts_ns: i64,
    /// Ширина в пикселях.
    pub width: u32,
    /// Высота в пикселях.
    pub height: u32,
    /// Раскладка байтов — та, что просили.
    pub pixels: ReadyFramePixels,
    /// Сами байты.
    pub memory: Box<dyn ReadyFrameMemory>,
}

impl fmt::Debug for ReadyFrame {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Пиксели в отладочный вывод не идут: это мегабайты.
        formatter
            .debug_struct("ReadyFrame")
            .field("present_id", &self.present_id)
            .field("pts_ns", &self.pts_ns)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("pixels", &self.pixels)
            .finish_non_exhaustive()
    }
}

/// Приёмник готовых кадров записи.
pub trait ReadyFrameReceiver: Send + Sync {
    /// В каком виде нужны кадры. Рендер спрашивает один раз, когда подключает кодер.
    fn request(&self) -> ReadyFrameRequest;

    /// Принимает кадр. Зовётся с потока рендера по порядку показа, ровно один раз на кадр, и обязан вернуться быстро:
    /// долгую работу приёмник делает на своём потоке, унося [`ReadyFrame::memory`] с собой. Приёмник, который уже
    /// не может принимать (процесс кодера умер), просто отпускает кадр, а о сбое говорит своим портом записи.
    fn accept(&self, frame: ReadyFrame);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_size_matches_both_layouts_and_odd_sides_are_refused() {
        assert_eq!(ReadyFramePixels::Nv12.frame_bytes(3840, 2160), Some(12_441_600));
        assert_eq!(ReadyFramePixels::P010.frame_bytes(3840, 2160), Some(24_883_200));
        assert_eq!(ReadyFramePixels::Nv12.frame_bytes(2, 2), Some(6));
        assert_eq!(ReadyFramePixels::Nv12.frame_bytes(3, 2), None);
        assert_eq!(ReadyFramePixels::P010.frame_bytes(2, 1), None);
        assert_eq!(ReadyFramePixels::P010.frame_bytes(0, 2), None);
    }
}
