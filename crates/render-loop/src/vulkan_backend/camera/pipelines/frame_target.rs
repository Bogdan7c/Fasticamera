//! [`FrameTarget`] — то, что записи кадра видоискателя нужно знать о цели кадра.
//!
//! Раньше запись принимала `&DisplayFrame` swapchain. Но `DisplayFrame` собирает только сама цепочка
//! показа, а нам из него нужны шесть значений. Узкий тип делает запись компоновки и UI проверяемой на
//! offscreen-цели, которую можно прочитать (swapchain headless-стенда читать нельзя): тест строит
//! `FrameTarget` из `OffscreenTarget`, а бой — из `DisplayFrame`. Логики владения здесь нет.

use ash::vk;
use gpu_vulkan::swapchain::{DisplayColorSpace, DisplayFrame};
use gpu_vulkan::test_pattern::{PatternTarget, SurfaceTransform};
use isp_vulkan::video::DirectEncoderWrite;

use super::denoise_summaries::DenoiseJournalRequest;
use super::front_levels::FrontLevelsRequest;
use super::video_chain::tail_summary::TailSummaryRequest;

/// Цель одного кадра: куда и с каким поворотом дисплея записывать команды.
#[derive(Debug, Clone, Copy)]
pub struct FrameTarget {
    /// Командный буфер, в который идёт запись (уже в состоянии записи).
    pub command_buffer: vk::CommandBuffer,
    /// Представление цели и её физический размер.
    pub pattern_target: PatternTarget,
    /// Формат цели.
    pub format: vk::Format,
    /// Пространство цвета дисплея.
    pub display_color_space: DisplayColorSpace,
    /// Поворот дисплея (`preTransform`).
    pub transform: SurfaceTransform,
    /// Слот кольца кадров.
    pub ring_slot: usize,
}

/// Пишет ли проход ISP кадр прямо в картинку кодера (блок P2 сессии video 11a).
#[derive(Debug, Clone, Copy, Default)]
pub enum EncoderWrite {
    /// Только выход цепочки: в кодер кадр попадает отдельным проходом переноса (или не попадает вовсе).
    #[default]
    NotRequested,
    /// Хвост видео-ISP пишет готовый кадр ещё и в эту картинку кодера (владелец картинки — сессия кодера).
    Direct(DirectEncoderWrite),
}

/// Цель только прохода ISP (без картинки экрана): командный буфер, слот и пространство цвета дисплея.
///
/// Нужна шагу видео (D1): кадр камеры обрабатывается своим сабмитом без swapchain, а на экран выход цепочки
/// компонует тик показа. Слот — номер слота ресурсов проходов (у шагов видео — слоты после слотов показа).
#[derive(Debug, Clone, Copy)]
pub struct IspTarget {
    /// Командный буфер, в который идёт запись (уже в состоянии записи).
    pub command_buffer: vk::CommandBuffer,
    /// Пространство цвета дисплея (охват выхода ISP).
    pub display_color_space: DisplayColorSpace,
    /// Слот ресурсов проходов.
    pub ring_slot: usize,
    /// Прямая запись кадра в картинку кодера (только шаги видео с видеоцепочкой; иначе `NotRequested`).
    pub encoder_write: EncoderWrite,
    /// Сводка шейдера хвоста видеоцепочки для этого кадра (решает журнал на шаге видео; у кадров показа — `Off`).
    pub tail_summary: TailSummaryRequest,
    /// Сводка уровней переднего прохода / шумодава для этого кадра (так же: решает журнал на шаге видео, иначе `Off`).
    pub front_levels: FrontLevelsRequest,
    /// Сводки стадий шумодава и копия плиток совмещения для журнала (слой «Denoise & Motion»; решает журнал на шаге
    /// видео, иначе `OFF`).
    pub denoise_journal: DenoiseJournalRequest,
}

impl FrameTarget {
    /// Половина цели, нужная проходу ISP.
    pub fn isp_target(&self) -> IspTarget {
        IspTarget {
            command_buffer: self.command_buffer,
            display_color_space: self.display_color_space,
            ring_slot: self.ring_slot,
            encoder_write: EncoderWrite::NotRequested,
            tail_summary: TailSummaryRequest::Off,
            front_levels: FrontLevelsRequest::Off,
            denoise_journal: DenoiseJournalRequest::OFF,
        }
    }

    /// Цель из кадра цепочки показа.
    pub fn of(frame: &DisplayFrame) -> Self {
        Self {
            command_buffer: frame.command_buffer(),
            pattern_target: frame.pattern_target(),
            format: frame.format(),
            display_color_space: frame.display_color_space(),
            transform: frame.transform(),
            ring_slot: frame.ring_slot(),
        }
    }
}
