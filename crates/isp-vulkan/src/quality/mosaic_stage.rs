//! Шов «стадия над мозаикой» в цепочке V4: место, куда встают лабораторные стадии и будущий шумодав
//! (план `denoise`, сессия 02).
//!
//! # Где стоит
//! Уровни → **стадия над мозаикой** → Menon (8 проходов) → выход. Стадия правит плоскость мозаики
//! ([`QualityPlanes::mosaic`](super::QualityPlanes::mosaic)) **на месте**: Menon привязан к этой плоскости один
//! раз при создании, поэтому другой буфер он не прочтёт. Стадии со своей памятью (история, копия входа для
//! фильтра по соседям) держат её сами.
//!
//! # Что лежит в плоскости
//! `f32` на пиксель, строка за строкой, ширина строки = `extent.width`. Это выход прохода уровней:
//! `min(max(raw − чёрный, 0) / (белый − чёрный) · виньетирование · баланс белого, белый точки)`.
//! Значит, отрицательные отсчёты уже обрезаны, а баланс белого применён. Для честного шумодава (инвариант 1
//! плана: «среднее сохраняется») это ограничение снимается разрезом уровней в сессии 08 плана `denoise`.
//!
//! Плоскость мозаики живёт только до Menon: Menon пишет в этот же буфер итоговый зелёный
//! ([`LinearRgbPlanes::green`](super::LinearRgbPlanes)). После кадра там зелёный канал, а не мозаика (на зелёных
//! местах CFA они совпадают). Стадия, которой мозаика кадра нужна позже (память прошлых кадров), копирует её
//! к себе во время своего прохода.
//!
//! # Контракт
//! * [`MosaicStageSlot::Empty`] — цепочка не записывает ни одной лишней команды: картинка бит-в-бит прежняя.
//! * Барьер «уровни дописали → стадия читает» и «стадия дописала → Menon читает» ставит цепочка. Стадия из
//!   нескольких проходов ставит барьеры между своими проходами сама.
//! * Проверки стадии ([`MosaicStage::check`]) идут ДО первой команды кадра, вместе с проверками цепочки.
//! * Цепочка стадией не владеет (берёт её на время записи кадра). Поэтому ресурсы слота освобождает владелец
//!   стадии: после fence слота он зовёт [`MosaicStage::release_slot_after_fence`] — рядом с
//!   [`VideoHeadroomWorkload::collect`](super::VideoHeadroomWorkload::collect) того же слота.

use ash::vk;
use gpu_vulkan::device_buffer::DeviceBuffer;
use isp_model::cfa::BayerPattern;

use super::error::QualityError;
use super::input::StreamGeneration;

/// Что стадия знает о кадре, когда её зовут.
#[derive(Debug, Clone, Copy)]
pub struct MosaicStageFrame<'a> {
    /// Плоскость мозаики `f32` (читать и писать на месте).
    pub mosaic: &'a DeviceBuffer,
    /// Размер плоскости (полезная область кадра).
    pub extent: vk::Extent2D,
    /// Раскладка фильтров Bayer от левого верхнего угла плоскости.
    pub pattern: BayerPattern,
    /// Слот кадра (наборы дескрипторов и uniform стадии — по слотам).
    pub frame_slot: usize,
    /// Поколение потока: сменилось — память прошлых кадров стадии чужая.
    pub stream: StreamGeneration,
    /// Номер кадра в потоке (для журнала стадии и проверок порядка).
    pub sequence: u64,
}

/// Стадия над мозаикой (см. модуль).
pub trait MosaicStage {
    /// Проверяет, что стадия может записать кадр: размеры, свободные ресурсы слота. Без команд GPU.
    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError>;

    /// Записывает проходы стадии в `command_buffer` (после [`Self::check`] того же кадра).
    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError>;

    /// Fence последнего сабмита слота сигнален: ресурсы слота стадии снова свободны.
    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError>;
}

/// Есть ли в кадре стадия над мозаикой.
pub enum MosaicStageSlot<'a> {
    /// Стадии нет: цепочка как в продукте, ни одной лишней команды.
    Empty,
    /// Стадия есть: её зовут между уровнями и Menon.
    Stage(&'a mut dyn MosaicStage),
}

impl std::fmt::Debug for MosaicStageSlot<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => formatter.write_str("MosaicStageSlot::Empty"),
            Self::Stage(_) => formatter.write_str("MosaicStageSlot::Stage(..)"),
        }
    }
}
