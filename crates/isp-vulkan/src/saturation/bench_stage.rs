//! Контракт стадии над мозаикой НА СТЕНДЕ НАСЫЩЕНИЯ (план `denoise`, сессия 05, пакет G1): что стенд знает о
//! стадии-кандидате сверх шва [`MosaicStage`] и что он ей сообщает о кадре серии.
//!
//! # Зачем отдельный контракт
//! Шов [`MosaicStage`] (модуль `quality::mosaic_stage`) — про команды кадра: режим плоскостей, проверка, запись,
//! освобождение слота. Стенду насыщения нужно ещё четыре вещи, которых у шва нет и быть не должно (это не дело
//! цепочки V4 и не дело переднего прохода):
//! * **факты кадра серии** ([`SequenceFrameFacts`]): известный сдвиг, экспозиция, шум — то, что в продукте стадия
//!   получит от модуля движения и модели шума; на стенде их знает генератор серии ([`super::sequence`]);
//! * **сброс перед отпечатком** ([`BenchMosaicStage::reset_for_digest`]): окно замера длится не одно и то же число
//!   кадров, поэтому выход рекурсивного фильтра после окна разный. Отпечаток снимается после сброса и РОВНО K кадров;
//! * **память GPU стадии** ([`BenchMosaicStage::memory_bytes`]) — ворота цены кандидата (память — тоже цена);
//! * **части отпечатка стадии** ([`BenchMosaicStage::digest_parts`]) — например, карта «сколько кадров сложилось».
//!
//! # Владение и порядок
//! Стадию целиком создаёт вызывающий ДО окна замера (все пайплайны и буферы — в конструкторе стадии) и отдаёт работе
//! стенда во владение ([`HostedStage`]). Работа зовёт: [`BenchMosaicStage::prepare_frame`] перед каждым кадром (до
//! первой команды кадра), шов [`MosaicStage`] внутри записи кадра, `release_slot_after_fence` рядом со своим
//! освобождением слота, а после окна — `reset_for_digest`, K блокирующих кадров и `digest_parts`.

use ash::vk;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampStage};
use gpu_vulkan::saturation::DigestPart;

use crate::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError, StreamGeneration};

/// Сдвиг «цель → опорный кадр» в координатах плоскости (пиксели мозаики): отсчёт `(x, y)` кадра-цели показывает ту же
/// точку сцены, что отсчёт `(x + dx, y + dy)` опорного кадра. Переносить память опорного кадра на цель — значит брать
/// её в `(x + dx, y + dy)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaneShift {
    /// По горизонтали, пиксели (вправо — плюс).
    pub dx: f32,
    /// По вертикали, пиксели (вниз — плюс).
    pub dy: f32,
}

impl PlaneShift {
    /// Нет сдвига.
    pub const ZERO: Self = Self { dx: 0.0, dy: 0.0 };

    /// Сдвиг «цель → опорный» по сдвигам обоих кадров сцены от кадра 0 серии (`offset_target − offset_reference`).
    pub fn target_to_reference(target_offset: Self, reference_offset: Self) -> Self {
        Self {
            dx: target_offset.dx - reference_offset.dx,
            dy: target_offset.dy - reference_offset.dy,
        }
    }
}

/// Шум сенсора кадра в единицах нормированного сенсора `s = (raw − чёрный) / (белый − чёрный)` — ДО виньетирования и
/// баланса белого: `дисперсия(s) = shot_variance_per_unit · s + read_variance`. В плоскости (после усилений `g`
/// виньетирования и баланса, см. `PlaneMeaning`) дисперсия отсчёта со значением `p`: `g · shot · p + g² · read`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SequenceNoiseFacts {
    /// Дробовой коэффициент (дисперсия на единицу нормированного сигнала).
    pub shot_variance_per_unit: f32,
    /// Дисперсия шума чтения (нормированные единицы²).
    pub read_variance: f32,
}

/// С каким кадром можно связать текущий кадр.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PreviousFrameShift {
    /// Первый кадр потока: прошлого кадра нет (память стадии чужая или пустая).
    StreamStart,
    /// Прошлый кадр потока есть, сдвиг «этот кадр → прошлый» известен.
    Known(PlaneShift),
}

/// Что стенд знает о кадре серии (в продукте это дадут модуль движения, паспорт кадра и модель шума).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SequenceFrameFacts {
    /// Номер кадра в круге серии `0..sequence_length` (какой из загруженных кадров RAW идёт сейчас).
    pub frame_in_sequence: usize,
    /// Сколько разных кадров в серии.
    pub sequence_length: usize,
    /// Сдвиг «этот кадр → прошлый кадр потока».
    pub to_previous_frame: PreviousFrameShift,
    /// Сдвиг «этот кадр → кадр 0 серии» (у кадра 0 — [`PlaneShift::ZERO`]).
    pub to_sequence_start: PlaneShift,
    /// Экспозиция этого кадра относительно кадра 0 серии (свет кадра = свет кадра 0 × это число, до обрезки).
    pub exposure_relative_to_start: f32,
    /// Экспозиция прошлого кадра потока относительно кадра 0 (равна текущей — ступени нет).
    pub previous_exposure_relative_to_start: f32,
    /// Шум сенсора этого кадра.
    pub noise: SequenceNoiseFacts,
    /// Поколение потока (то же, что получит шов в `MosaicStageFrame::stream`).
    pub stream: StreamGeneration,
    /// Номер кадра в потоке (то же, что `MosaicStageFrame::sequence`).
    pub sequence: u64,
}

/// Стадия-кандидат на стенде насыщения (см. модуль).
pub trait BenchMosaicStage: MosaicStage {
    /// Метка стадии для отчёта и ошибок (короткое имя кандидата).
    fn label(&self) -> &'static str;

    /// Факты следующего кадра — ДО записи его команд (стадия кладёт числа в свой uniform/push-константы слота). Без
    /// объектов Vulkan и без ожидания GPU.
    fn prepare_frame(&mut self, facts: &SequenceFrameFacts) -> Result<(), QualityError>;

    /// Забыть всю память прошлых кадров: следующий кадр стадия обрабатывает так, будто поток только начался. Зовут
    /// после окна замера (все кадры окна завершены), перед K кадрами отпечатка.
    fn reset_for_digest(&mut self);

    /// Байт памяти GPU, которые стадия выделила сама (буферы и картинки; uniform-буферы меньше килобайта можно не
    /// считать). Плоскости, одолженные швом (вход, черновик, выход), — не её.
    fn memory_bytes(&self) -> u64;

    /// Свои части отпечатка выхода (метки уникальны в пределах работы). Звать после конца прогона и `wait_idle`;
    /// чтение может быть блокирующим. Пусто — у стадии нет своих частей.
    fn digest_parts(&self) -> Result<Vec<DigestPart>, QualityError>;
}

/// Стадия, которую работа стенда держит (или её нет).
pub enum HostedStage {
    /// Стадии нет: работа ведёт себя ровно как без шва (те же команды, тот же отпечаток).
    NoStage,
    /// Стадия есть, работа ею владеет.
    Stage(Box<dyn BenchMosaicStage>),
}

impl std::fmt::Debug for HostedStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoStage => formatter.write_str("HostedStage::NoStage"),
            Self::Stage(stage) => write!(formatter, "HostedStage::Stage({})", stage.label()),
        }
    }
}

impl HostedStage {
    /// Есть ли стадия.
    pub fn is_present(&self) -> bool {
        matches!(self, Self::Stage(_))
    }

    /// Память стадии (0 — стадии нет).
    pub fn memory_bytes(&self) -> u64 {
        match self {
            Self::NoStage => 0,
            Self::Stage(stage) => stage.memory_bytes(),
        }
    }

    /// Режим плоскостей стадии (`None` — стадии нет): от него зависит, нужны ли запасные плоскости.
    pub(crate) fn access(&self) -> Option<MosaicStageAccess> {
        match self {
            Self::NoStage => None,
            Self::Stage(stage) => Some(stage.access()),
        }
    }

    /// Факты кадра — стадии (без стадии ничего).
    pub(crate) fn prepare_frame(&mut self, facts: &SequenceFrameFacts) -> Result<(), QualityError> {
        match self {
            Self::NoStage => Ok(()),
            Self::Stage(stage) => stage.prepare_frame(facts),
        }
    }

    /// Слот свободен после fence (без стадии ничего).
    pub(crate) fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        match self {
            Self::NoStage => Ok(()),
            Self::Stage(stage) => stage.release_slot_after_fence(frame_slot),
        }
    }

    /// Сброс памяти стадии перед кадрами отпечатка.
    pub(crate) fn reset_for_digest(&mut self) {
        if let Self::Stage(stage) = self {
            stage.reset_for_digest();
        }
    }

    /// Части отпечатка стадии (без стадии — пусто).
    pub(crate) fn digest_parts(&self) -> Result<Vec<DigestPart>, QualityError> {
        match self {
            Self::NoStage => Ok(Vec::new()),
            Self::Stage(stage) => stage.digest_parts(),
        }
    }
}

/// Обёртка стадии, которая ставит метку времени в начале прохода стадии: так передний проход (уровни) и стадия
/// меряются раздельно, не трогая сам передний проход. Метка пишется на стадии `ComputeShaderDone`: она ждёт конца
/// уровней (между ними и стадией барьер прохода уже стоит).
pub(crate) struct StageStartTimestamp<'a> {
    pub(crate) stage: &'a mut dyn BenchMosaicStage,
    pub(crate) timestamps: &'a mut GpuTimestamps,
    /// Номер точки «конец переднего прохода» в метках работы.
    pub(crate) point: usize,
}

impl MosaicStage for StageStartTimestamp<'_> {
    fn access(&self) -> MosaicStageAccess {
        self.stage.access()
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.stage.check(frame)
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.timestamps.record_point(
            command_buffer,
            frame.frame_slot,
            self.point,
            TimestampStage::ComputeShaderDone,
        )?;
        self.stage.record(command_buffer, frame)
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.stage.release_slot_after_fence(frame_slot)
    }
}
