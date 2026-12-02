//! Шов «стадия над мозаикой» в цепочке V4: место, куда встают лабораторные стадии и будущий шумодав
//! (план `denoise`, сессия 02; режим «чтение соседей» — сессия 04a, находка I3-01 аудита 01).
//!
//! # Где стоит
//! Уровни → **стадия над мозаикой** → Menon (8 проходов) → выход. Menon читает только плоскость мозаики
//! ([`QualityPlanes::mosaic`](super::QualityPlanes::mosaic)): она привязана к нему один раз при создании. Поэтому
//! итог стадии всегда должен лежать в ней.
//!
//! # Два режима ([`MosaicStageAccess`])
//! Режим объявляет стадия ([`MosaicStage::access`]); где лежат плоскости, решает цепочка V4 ДО записи уровней.
//! * [`MosaicStageAccess::InPlace`] — поэлементная стадия (каждая нить читает и пишет только свой пиксель).
//!   Уровни пишут в мозаику, стадия правит её на месте ([`MosaicStagePlanes::InPlace`]).
//! * [`MosaicStageAccess::ReadNeighbours`] — стадия читает соседние пиксели текущего кадра (фильтр по окрестности,
//!   зажим к окрестности). На месте такая стадия гонялась бы сама с собой: одна группа перезаписывает пиксели,
//!   которые соседняя ещё читает. Поэтому уровни пишут в ДРУГУЮ, свободную в этот момент плоскость цепочки, и
//!   стадия получает [`MosaicStagePlanes::ReadNeighbours`]: вход (выход уровней), черновик и выход (= мозаика).
//!   Лишней полнокадровой копии нет: число полнокадровых записей плоскостей за кадр то же, что «на месте».
//!
//! Плоскости только одолжены на время прохода стадии: ими владеет цепочка (`QualityPlanes`), к прочим её плоскостям
//! стадия доступа не получает, а после прохода стадии Menon переписывает и вход, и черновик.
//!
//! # Что лежит во входе
//! `f32` на пиксель, строка за строкой, ширина строки = `extent.width`. Это выход прохода уровней:
//! `min(max(raw − чёрный, 0) / (белый − чёрный) · виньетирование · баланс белого, обрезка)`.
//! Значит, отрицательные отсчёты уже обрезаны, а баланс белого применён. Для честного шумодава (инвариант 1
//! плана: «среднее сохраняется») это ограничение снимается разрезом уровней в сессии 08 плана `denoise`.
//!
//! Что значит каждое число, стадия узнаёт из [`MosaicStageFrame::meaning`] ([`crate::plane_meaning`]): CPU-факты
//! (уровни, баланс, политика обрезки, было ли виньетирование) для `check`/`record` и привязки GPU (uniform смысла и
//! карта виньетирования писателя) для своих шейдеров — через общий заголовок `shaders/mosaic_plane_meaning.glsl`
//! (`plane_sample_gain`, `plane_clip_level`, `plane_sample_saturated_or_clipped`). Смысл пишет писатель плоскости
//! (цепочка V4 или передний проход `NormalizedPlaneFrontPass`) из тех же `IspParams`, что получил проход уровней.
//! Стадия, которая меняет значения, обязана сохранить этот смысл (её выход читают как ту же плоскость).
//!
//! Мозаика живёт только до Menon: Menon пишет в этот же буфер итоговый зелёный
//! ([`LinearRgbPlanes::green`](super::LinearRgbPlanes)). После кадра там зелёный канал, а не мозаика (на зелёных
//! местах CFA они совпадают). Стадия, которой кадр нужен позже (память прошлых кадров), сохраняет его в свою память
//! во время своего прохода.
//!
//! # Контракт
//! * [`MosaicStageSlot::Empty`] — цепочка не записывает ни одной лишней команды: картинка бит-в-бит прежняя.
//! * Режим [`MosaicStage::access`] стадия отдаёт один и тот же от проверки до записи кадра (меняется он только между
//!   кадрами — например, набор настроек включил другую стадию). Цепочка спрашивает его один раз на кадр.
//! * В режиме «чтение соседей» стадия обязана записать ВЕСЬ выход (каждый пиксель мозаики): старое содержимое
//!   мозаики — прошлый кадр. Вход отдельная стадия только читает. Составная стадия (цепочка стадий стенда) вправе
//!   использовать вход и черновик как рабочие буферы своих внутренних стадий: после её прохода цепочка V4 их не читает.
//! * **Барьеры шва покрывают только compute-проходы.** Барьер «уровни дописали → стадия читает» и «стадия
//!   дописала → Menon читает» ставит цепочка, и это глобальный барьер `COMPUTE_SHADER → COMPUTE_SHADER`
//!   (`record_compute_pass_dependency`). Команды других стадий конвейера — копирование (`vkCmdCopyBuffer`), заливка
//!   (`vkCmdFillBuffer`) и прочие передачи — в его области не входят (спецификация Vulkan: области барьера
//!   включают только стадии его масок). Такие команды стадия обязана обрамлять своими барьерами с обеих сторон
//!   (как `DeviceBuffer::record_clear_for_compute`), иначе получит гонку с уровнями или Menon.
//! * Стадия из нескольких проходов ставит барьеры между своими проходами сама.
//! * Проверки стадии ([`MosaicStage::check`]) идут ДО первой команды кадра, вместе с проверками цепочки.
//! * Цепочка стадией не владеет (берёт её на время записи кадра). Поэтому ресурсы слота освобождает владелец
//!   стадии: после fence слота он зовёт [`MosaicStage::release_slot_after_fence`] — рядом с
//!   [`VideoHeadroomWorkload::collect`](super::VideoHeadroomWorkload::collect) того же слота.

use ash::vk;
use gpu_vulkan::device_buffer::DeviceBuffer;
use isp_model::cfa::BayerPattern;

use super::error::QualityError;
use super::input::StreamGeneration;
use super::planes::{PlaneSlot, QualityPlanes};
use crate::plane_meaning::PlaneMeaning;

/// Как стадия обращается с мозаикой кадра (см. модуль). Объявляет стадия, плоскости раскладывает цепочка V4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MosaicStageAccess {
    /// Поэлементная стадия: читает и пишет только свой пиксель, правит мозаику на месте.
    InPlace,
    /// Стадия читает соседей текущего кадра: вход только для чтения, выход — мозаика, записанная целиком.
    ReadNeighbours,
}

/// Плоскости, одолженные стадии «чтение соседей» на время её прохода.
#[derive(Debug, Clone, Copy)]
pub struct NeighbourPlanes<'a> {
    /// Выход уровней (мозаика кадра до стадии). Читать; см. контракт модуля о составных стадиях.
    pub input: &'a DeviceBuffer,
    /// Черновик размера плоскости: содержимое не определено, живёт только до конца прохода стадии.
    pub scratch: &'a DeviceBuffer,
    /// Выход: плоскость, которую прочтёт Menon. Записать каждый пиксель.
    pub output: &'a DeviceBuffer,
}

impl NeighbourPlanes<'_> {
    /// Проверяет, что вход, черновик и выход — три РАЗНЫХ буфера (контракт режима «чтение соседей»). Совпадение —
    /// отказ [`QualityError::InvalidInput`]: стадия читала бы пиксели, которые сама же перезаписывает (гонка), или
    /// портила бы вход черновиком. Дешёвая проверка без команд GPU: её зовут проверки стадий и цепочек
    /// ([`MosaicStage::check`]) до первой команды кадра.
    pub fn check_distinct(&self) -> Result<(), QualityError> {
        let roles = [("вход", self.input), ("черновик", self.scratch), ("выход", self.output)];
        for (position, (first_role, first_buffer)) in roles.iter().enumerate() {
            for (second_role, second_buffer) in roles.iter().skip(position + 1) {
                if is_same_buffer(first_buffer, second_buffer) {
                    return Err(QualityError::InvalidInput {
                        what: format!(
                            "стадии «чтение соседей» нужны три разных буфера, а {first_role} и {second_role} — один буфер"
                        ),
                    });
                }
            }
        }
        Ok(())
    }
}

/// Один ли это буфер Vulkan. Ресурс привязки несёт хэндл `vk::Buffer` (и размер): у разных буферов хэндлы разные,
/// у одного — и хэндл, и размер совпадают, поэтому равенство ресурсов — это равенство хэндлов.
fn is_same_buffer(first: &DeviceBuffer, second: &DeviceBuffer) -> bool {
    first.read_write_binding() == second.read_write_binding()
}

/// Что стадия получает в кадре: план ввода-вывода по её режиму.
#[derive(Debug, Clone, Copy)]
pub enum MosaicStagePlanes<'a> {
    /// Режим [`MosaicStageAccess::InPlace`]: одна плоскость, читать и писать на месте.
    InPlace {
        /// Мозаика кадра (её же прочтёт Menon).
        mosaic: &'a DeviceBuffer,
    },
    /// Режим [`MosaicStageAccess::ReadNeighbours`]: вход, черновик и выход — три разных буфера.
    ReadNeighbours(NeighbourPlanes<'a>),
}

impl<'a> MosaicStagePlanes<'a> {
    /// Режим, под который разложены плоскости.
    pub fn access(&self) -> MosaicStageAccess {
        match self {
            Self::InPlace { .. } => MosaicStageAccess::InPlace,
            Self::ReadNeighbours(_) => MosaicStageAccess::ReadNeighbours,
        }
    }

    /// Плоскость, в которой лежит мозаика кадра на входе стадии (выход уровней).
    pub fn input(&self) -> &'a DeviceBuffer {
        match self {
            Self::InPlace { mosaic } => mosaic,
            Self::ReadNeighbours(planes) => planes.input,
        }
    }

    /// Плоскость, в которой должен лежать итог стадии (её прочтёт Menon).
    pub fn output(&self) -> &'a DeviceBuffer {
        match self {
            Self::InPlace { mosaic } => mosaic,
            Self::ReadNeighbours(planes) => planes.output,
        }
    }
}

/// Что стадия знает о кадре, когда её зовут.
#[derive(Debug, Clone, Copy)]
pub struct MosaicStageFrame<'a> {
    /// Плоскости кадра по режиму стадии.
    pub planes: MosaicStagePlanes<'a>,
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
    /// Смысл чисел плоскости (см. модуль): факты CPU и привязки GPU писателя. Живёт до конца записи кадра.
    pub meaning: &'a PlaneMeaning,
}

/// Стадия над мозаикой (см. модуль).
pub trait MosaicStage {
    /// Режим стадии в этом кадре. Цепочка V4 спрашивает его до привязки уровней и раскладывает плоскости под него.
    fn access(&self) -> MosaicStageAccess;

    /// Проверяет, что стадия может записать кадр: размеры, режим плоскостей, свободные ресурсы слота. Без команд GPU.
    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError>;

    /// Записывает проходы стадии в `command_buffer` (после [`Self::check`] того же кадра). Только compute-проходы
    /// или команды, обрамлённые своими барьерами (см. контракт модуля).
    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError>;

    /// Fence последнего сабмита слота сигнален: ресурсы слота стадии снова свободны.
    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError>;

    /// Записанный в `frame_slot` кадр НЕ был отправлен в очередь GPU (сбой сабмита):
    /// стадия с памятью откатывает незафиксированное состояние слота, не трогая отправленные кадры.
    fn note_frame_not_submitted(&mut self, _frame_slot: usize) {}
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

/// Раскладка плоскостей кадра вокруг стадии — решение цепочки V4 (стадия только объявляет режим).
///
/// Один источник для двух мест: куда пишут уровни ([`Self::levels_output`]) и что одалживается стадии
/// ([`Self::stage_planes`]). Поэтому выход уровней и вход стадии не могут разойтись.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageRoute {
    /// Стадии нет: уровни пишут в мозаику, как в продукте.
    NoStage,
    /// Стадия есть, плоскости — под её режим.
    Stage(MosaicStageAccess),
}

impl StageRoute {
    /// Раскладка для поданного слота: режим спрашивается у стадии один раз на кадр.
    pub(crate) fn for_slot(slot: &MosaicStageSlot<'_>) -> Self {
        match slot {
            MosaicStageSlot::Empty => Self::NoStage,
            MosaicStageSlot::Stage(stage) => Self::Stage(stage.access()),
        }
    }

    /// Роль плоскости, в которую пишут уровни: при «чтении соседей» — вход стадии, иначе итоговая плоскость
    /// (её прочтёт следующий проход). Одна развилка для всех писателей (цепочка V4, передний проход).
    pub(crate) fn levels_target(self) -> LevelsTarget {
        match self {
            Self::NoStage | Self::Stage(MosaicStageAccess::InPlace) => LevelsTarget::FinalPlane,
            Self::Stage(MosaicStageAccess::ReadNeighbours) => LevelsTarget::NeighbourStageInput,
        }
    }

    /// Плоскость цепочки V4, в которую пишут уровни. «Чтение соседей» — свободная плоскость, иначе мозаика.
    pub(crate) fn levels_output(self) -> PlaneSlot {
        match self.levels_target() {
            LevelsTarget::FinalPlane => PlaneSlot::Mosaic,
            LevelsTarget::NeighbourStageInput => QualityPlanes::NEIGHBOUR_STAGE_INPUT,
        }
    }

    /// Плоскости цепочки V4, одолженные стадии (`None` — стадии нет).
    pub(crate) fn stage_planes(
        self,
        planes: &QualityPlanes,
    ) -> Result<Option<MosaicStagePlanes<'_>>, crate::quality::QualityError> {
        match self {
            Self::NoStage => Ok(None),
            Self::Stage(MosaicStageAccess::InPlace) => Ok(Some(MosaicStagePlanes::InPlace {
                mosaic: planes.mosaic(),
            })),
            Self::Stage(MosaicStageAccess::ReadNeighbours) => Ok(Some(MosaicStagePlanes::ReadNeighbours(
                planes.neighbour_stage_planes()?,
            ))),
        }
    }
}

/// Куда пишут уровни при данной раскладке (см. [`StageRoute::levels_target`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LevelsTarget {
    /// В плоскость, где лежит итог кадра для следующего прохода (стадии нет или она правит на месте).
    FinalPlane,
    /// Во вход стадии «чтение соседей»: итог запишет стадия.
    NeighbourStageInput,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality::demosaic::{MenonPass, PlaneAccess};

    /// Первый доступ Menon к плоскости `slot` в кадре (`None` — Menon её не трогает).
    fn first_menon_access(slot: PlaneSlot) -> Option<PlaneAccess> {
        MenonPass::ORDER.iter().find_map(|pass| {
            pass.plane_accesses().iter().copied().find(|access| match access {
                PlaneAccess::Read(read) => *read == slot,
                PlaneAccess::Write(written) => *written == slot,
            })
        })
    }

    #[test]
    fn levels_write_to_the_mosaic_unless_the_stage_reads_neighbours() {
        assert_eq!(StageRoute::NoStage.levels_output(), PlaneSlot::Mosaic);
        assert_eq!(
            StageRoute::Stage(MosaicStageAccess::InPlace).levels_output(),
            PlaneSlot::Mosaic
        );
        assert_ne!(
            StageRoute::Stage(MosaicStageAccess::ReadNeighbours).levels_output(),
            PlaneSlot::Mosaic,
            "стадия «чтение соседей» не должна читать и писать один буфер"
        );
        // Та же развилка в ролях (её берёт передний проход): итог стадии «чтение соседей» пишет стадия.
        assert_eq!(StageRoute::NoStage.levels_target(), LevelsTarget::FinalPlane);
        assert_eq!(
            StageRoute::Stage(MosaicStageAccess::InPlace).levels_target(),
            LevelsTarget::FinalPlane
        );
        assert_eq!(
            StageRoute::Stage(MosaicStageAccess::ReadNeighbours).levels_target(),
            LevelsTarget::NeighbourStageInput
        );
    }

    #[test]
    fn neighbour_planes_are_distinct_and_free_until_demosaic_writes_them() {
        let input = QualityPlanes::NEIGHBOUR_STAGE_INPUT;
        let scratch = QualityPlanes::NEIGHBOUR_STAGE_SCRATCH;
        assert_ne!(input, scratch);
        assert_ne!(input, PlaneSlot::Mosaic);
        assert_ne!(scratch, PlaneSlot::Mosaic);
        // Свободны: Menon сначала ПИШЕТ их (проход 1), а не читает — содержимое стадии до него не доживает и
        // ни во что не подмешивается.
        for slot in [input, scratch] {
            assert!(
                matches!(first_menon_access(slot), Some(PlaneAccess::Write(_))),
                "{slot:?}: первый доступ Menon — {:?}",
                first_menon_access(slot)
            );
        }
        // А мозаику Menon сначала читает: она и есть его вход.
        assert!(matches!(
            first_menon_access(PlaneSlot::Mosaic),
            Some(PlaneAccess::Read(_))
        ));
    }
}
