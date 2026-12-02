//! Граница «окно ↔ движок»: команды окна и снимок состояния движка.
//!
//! Движок (ISP, стадии, чтение серии) живёт в своём потоке: кадр 12 Мп через Menon стоит ≈ 30 мс на 780M, и окно
//! не должно ждать GPU. Окно шлёт команды ([`EngineCommand`]) и каждый кадр забирает последний снимок
//! ([`EngineSnapshot`]). Снимок — только факты для показа: окно ничего не вычисляет про ISP.

use std::path::PathBuf;
use std::sync::Arc;

use lab_stages::{SettingsSet, StageFrameOutcome, StageId, StageMemoryState};

use super::alignment_api::{AlignmentDisplay, AlignmentReport};
use crate::playback::{LoopMode, PlayState, PlaybackCommand, Tempo};
use crate::view::{ComparisonLayout, PixelExtent, Side, ViewTransform};

/// Какой путь ISP показывать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IspPath {
    /// Качественный путь продукта (цепочка V4: уровни → стадии → Menon → цвет, тон).
    Quality,
    /// Видоискатель: продукт — слитый проход как есть («до»); наборы — передний проход → стадии набора →
    /// видоискатель, читающий плоскость (так кандидата видно таким, каким его покажет видоискатель).
    Viewfinder,
}

/// Что показывает сторона сравнения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideSource {
    /// Продукт без стадий («до»).
    Product,
    /// Набор настроек A.
    SetA,
    /// Набор настроек B.
    SetB,
    /// Вид «что убрано» набора: серая картинка 0,5 + (до − после) · усиление (считается по срезу мозаики набора).
    Removed(SettingsSlot),
    /// Вид «Совмещение»: картинка по CPU-плоскостям (разность с прошлым кадром, наложение). Стороны качественного
    /// пути ему не нужны: он строится по самой мозаике кадров.
    Alignment(AlignmentDisplay),
    /// Вид «Сложилось кадров» набора: карта накопления временной стадии (считается по той же стороне набора).
    CountMap(SettingsSlot),
}

impl SideSource {
    /// Сторона качественного пути, которая считает кадр для этого источника. У вида «что убрано» своей стороны
    /// нет: он строится по срезу стороны набора, второй цепочки V4 не будет.
    pub fn quality_side(self) -> SideSource {
        match self {
            Self::Removed(SettingsSlot::A) | Self::CountMap(SettingsSlot::A) => Self::SetA,
            Self::Removed(SettingsSlot::B) | Self::CountMap(SettingsSlot::B) => Self::SetB,
            // Вид «Совмещение» стороны ISP не считает: `Sides::needed` отбрасывает его из списка сторон.
            Self::Product | Self::SetA | Self::SetB | Self::Alignment(_) => self,
        }
    }

    /// Сторона видоискателя для этого источника: продукт и наборы — свои стороны; видов по мозаике (что убрано,
    /// совмещение, сложилось кадров) у видоискателя нет — там показывается продукт.
    pub fn viewfinder_side(self) -> SideSource {
        match self {
            Self::SetA | Self::SetB => self,
            Self::Product | Self::Removed(_) | Self::Alignment(_) | Self::CountMap(_) => Self::Product,
        }
    }

    /// Набор, чей вид «Сложилось кадров» это (`None` — другой источник).
    pub fn count_map_slot(self) -> Option<SettingsSlot> {
        match self {
            Self::CountMap(slot) => Some(slot),
            Self::Product | Self::SetA | Self::SetB | Self::Removed(_) | Self::Alignment(_) => None,
        }
    }

    /// Вариант вида «Совмещение», который это (`None` — другой источник).
    pub fn alignment_display(self) -> Option<AlignmentDisplay> {
        match self {
            Self::Alignment(display) => Some(display),
            Self::Product | Self::SetA | Self::SetB | Self::Removed(_) | Self::CountMap(_) => None,
        }
    }

    /// Набор, чей вид «что убрано» это (`None` — обычная сторона).
    pub fn removed_slot(self) -> Option<SettingsSlot> {
        match self {
            Self::Removed(slot) => Some(slot),
            Self::Product | Self::SetA | Self::SetB | Self::Alignment(_) | Self::CountMap(_) => None,
        }
    }
}

/// Какой набор настроек меняется.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSlot {
    /// Набор A.
    A,
    /// Набор B.
    B,
}

/// Демозаик стороны A/B на стенде `isp-lab` (ветка 07: оценка качества кандидатов в полном кадре).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LabDemosaic {
    /// Эталон фото: Menon 2007 (8 проходов).
    #[default]
    Menon,
    /// Однопроходный направленный Hamilton–Adams 5×5.
    HamiltonAdams,
    /// Направленная яркость G_full + половинная цветоразность.
    HalfResGuided,
    /// Простейший билинейный 3×3.
    Bilinear,
}

impl LabDemosaic {
    /// Все варианты для выпадающего списка UI.
    pub const ALL: [Self; 4] = [Self::Menon, Self::HamiltonAdams, Self::HalfResGuided, Self::Bilinear];

    /// Подпись в интерфейсе.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Menon => "Menon 2007",
            Self::HamiltonAdams => "Hamilton–Adams 5×5",
            Self::HalfResGuided => "HalfResGuided",
            Self::Bilinear => "Bilinear 3×3",
        }
    }

    /// Имя для аргументов CLI (`--demosaic-a` / `--demosaic-b`).
    pub const fn cli_name(self) -> &'static str {
        match self {
            Self::Menon => "menon",
            Self::HamiltonAdams => "ha",
            Self::HalfResGuided => "hrc",
            Self::Bilinear => "bilinear",
        }
    }

    /// Разбор имени из CLI.
    pub fn from_cli_name(name: &str) -> Option<Self> {
        match name {
            "menon" => Some(Self::Menon),
            "ha" | "hamilton-adams" => Some(Self::HamiltonAdams),
            "hrc" | "half-res-guided" => Some(Self::HalfResGuided),
            "bilinear" | "bil" => Some(Self::Bilinear),
            _ => None,
        }
    }

    /// Вариант для `VideoHeadroomWorkload`.
    pub const fn to_variant(self) -> isp_vulkan::quality::DemosaicVariant {
        match self {
            Self::Menon => isp_vulkan::quality::DemosaicVariant::Reference,
            Self::HamiltonAdams => isp_vulkan::quality::DemosaicVariant::HamiltonAdams,
            Self::HalfResGuided => isp_vulkan::quality::DemosaicVariant::HalfResGuided,
            Self::Bilinear => isp_vulkan::quality::DemosaicVariant::Bilinear,
        }
    }
}

/// Сравнение: что слева, что справа и как они делят окно.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Comparison {
    /// Левая сторона.
    pub left: SideSource,
    /// Правая сторона.
    pub right: SideSource,
    /// Раскладка.
    pub layout: ComparisonLayout,
}

impl Comparison {
    /// «До / после» шторкой: слева продукт без стадий, справа набор A.
    pub fn before_after() -> Self {
        Self {
            left: SideSource::Product,
            right: SideSource::SetA,
            layout: ComparisonLayout::Shutter { split: 0.5 },
        }
    }

    /// Два набора: A слева, B справа, раскладка на выбор.
    pub fn two_sets(layout: ComparisonLayout) -> Self {
        Self {
            left: SideSource::SetA,
            right: SideSource::SetB,
            layout,
        }
    }

    /// Источник стороны.
    pub fn source(&self, side: Side) -> SideSource {
        match side {
            Side::Left => self.left,
            Side::Right => self.right,
        }
    }
}

/// По какой стороне считать приборы продукта (гистограмма и waveform).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopesTarget {
    /// Приборы выключены: ничего не считается.
    Off,
    /// Приборы по выходу этой стороны (`Product`, `SetA` или `SetB`; вид «что убрано» — не выход ISP).
    Side(SideSource),
}

impl ScopesTarget {
    /// Сторона качественного пути, по картинке которой считаются приборы (`None` — выключены).
    pub fn quality_side(self) -> Option<SideSource> {
        match self {
            Self::Off => None,
            Self::Side(source) => Some(source.quality_side()),
        }
    }
}

/// Команда окна движку.
#[derive(Debug, Clone)]
pub enum EngineCommand {
    /// Открыть серию из каталога.
    OpenSeries(PathBuf),
    /// Проигрывание.
    Playback(PlaybackCommand),
    /// Путь ISP.
    SetPath(IspPath),
    /// Сравнение.
    SetComparison(Comparison),
    /// Новый набор настроек A или B (уже проверен по реестру).
    SetSettings {
        /// Какой набор.
        slot: SettingsSlot,
        /// Набор.
        settings: SettingsSet,
    },
    /// Демозаик стороны A или B в качественном пути.
    SetDemosaic {
        /// Какой набор.
        slot: SettingsSlot,
        /// Выбранный алгоритм демозаика.
        demosaic: LabDemosaic,
    },
    /// Размер области кадра в окне, физические пиксели.
    SetViewport(PixelExtent),
    /// Масштаб и центр вида.
    SetView(ViewTransform),
    /// Пиксель окна под курсором (`None` — курсор вне кадра).
    SetProbe(Option<[u32; 2]>),
    /// Сбросить память стадий обоих наборов.
    ResetMemory,
    /// По какой стороне считать приборы.
    SetScopes(ScopesTarget),
    /// Посчитать меры шумодава по текущей серии и набору A (фоновая работа движка; ход виден в снимке).
    StartMeasures(super::measure_api::MeasureRequest),
    /// Прервать расчёт мер (если он идёт).
    CancelMeasures,
    /// Усиление вида «что убрано» (пересборка картинки без пересчёта кадра).
    SetRemovedGain(crate::removed_gain::RemovedGain),
    /// Остановить движок (окно закрывается).
    Shutdown,
}

/// Картинка для окна: RGBA8 sRGB размера области кадра, без полей между пикселями.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// Размер.
    pub extent: PixelExtent,
    /// Пиксели RGBA8 построчно.
    pub rgba8: Vec<u8>,
    /// Номер картинки: растёт с каждой новой (окно перекладывает текстуру только при смене).
    pub generation: u64,
}

/// Открытая серия.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesSummary {
    /// Имя серии (каталог).
    pub id: String,
    /// Камера.
    pub camera: String,
    /// Размер кадра.
    pub frame: PixelExtent,
    /// Записанных кадров.
    pub frames_written: u64,
    /// Названных пропусков записи.
    pub frames_skipped: u64,
    /// Частота кадров съёмки.
    pub capture_fps: f64,
    /// Чем кончилась запись (как в манифесте).
    pub outcome: String,
    /// Вырезка, а не весь кадр (виньетирование на стенде выключено).
    pub is_crop: bool,
    /// Поворот показа «как на экране телефона» (ориентация сенсора из паспорта потока): умолчание вида окна.
    pub upright_rotation: crate::view::Rotation,
}

/// Пропуск записи перед кадром.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GapNote {
    /// Сколько кадров камеры не записано между этим кадром и прошлым.
    pub missing_frames: u64,
    /// Причины из журнала серии (пусто — пропуск виден только по номерам).
    pub reasons: Vec<String>,
}

/// Откуда белое кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeutralSource {
    /// Подсказки телефона этого кадра.
    PhoneThisFrame,
    /// У кадра подсказок нет: белое прошлого кадра с подсказками.
    PhonePreviousFrame {
        /// Кадр, чьё белое взято.
        from_index: u64,
    },
    /// Подсказок нет ни у одного кадра до этого: белое D50 по профилю камеры.
    ProfileFallback,
}

/// Обработанный кадр.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameReport {
    /// Номер среди записанных.
    pub index: u64,
    /// Номер кадра камеры.
    pub sequence: u64,
    /// Выдержка, мс (`None` — у кадра нет результата камеры).
    pub exposure_ms: Option<f64>,
    /// ISO.
    pub iso: Option<u32>,
    /// Пропуск записи перед кадром.
    pub gap_before: Option<GapNote>,
    /// Откуда белое.
    pub neutral: NeutralSource,
}

/// Состояние проигрывания.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaybackReport {
    /// Играет или стоит.
    pub state: PlayState,
    /// Петля.
    pub loop_mode: LoopMode,
    /// Темп.
    pub tempo: Tempo,
    /// Сколько кадров в секунду реально показано (скользящее среднее).
    pub achieved_fps: f64,
}

/// Что охватывает время стороны.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingCoverage {
    /// Всю работу стороны над кадром.
    WholeSide,
    /// Только видоискатель из плоскости: передний проход и стадии набора меток времени не имеют и не входят.
    PlaneViewfinderPassOnly,
}

/// Время одной стороны на ПК (справочно: не Adreno).
#[derive(Debug, Clone, PartialEq)]
pub struct SideTiming {
    /// Сторона.
    pub source: SideSource,
    /// Проходы: метка и мс.
    pub passes: Vec<(String, f64)>,
    /// Весь кадр стороны (или то, что охватывает `coverage`), мс.
    pub total_ms: f64,
    /// Что охватывает время.
    pub coverage: TimingCoverage,
}

/// Значения под курсором.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeReport {
    /// Пиксель кадра.
    pub frame_pixel: [u32; 2],
    /// Код RAW из файла серии (10 бит) и цвет фильтра (`R`, `G`, `B`).
    pub raw: Option<(u16, char)>,
    /// Выход левой стороны (0…1 после OETF).
    pub left_rgb: Option<[f32; 3]>,
    /// Выход правой стороны.
    pub right_rgb: Option<[f32; 3]>,
}

/// Снимок состояния движка для окна.
#[derive(Debug, Clone, Default)]
pub struct EngineSnapshot {
    /// Последняя картинка.
    pub picture: Option<Arc<Picture>>,
    /// Открытая серия.
    pub series: Option<SeriesSummary>,
    /// Последний обработанный кадр.
    pub frame: Option<FrameReport>,
    /// Проигрывание.
    pub playback: Option<PlaybackReport>,
    /// Время сторон на ПК.
    pub timings: Vec<SideTiming>,
    /// Под курсором.
    pub probe: Option<ProbeReport>,
    /// Память стадий по наборам (сторон текущего пути).
    pub memory: Vec<(SideSource, StageId, StageMemoryState)>,
    /// Что включённые стадии наборов сделали с последним кадром (сторон текущего пути).
    pub stage_outcomes: Vec<(SideSource, StageId, StageFrameOutcome)>,
    /// Почему у открытой серии нет модели шума для стадий (таблица не прочитана, не разобрана, чужого устройства);
    /// `None` — модель есть. Это не ошибка движка: кадры обрабатываются, стадии называют причину.
    pub noise_model_problem: Option<String>,
    /// Путь ISP.
    pub path: Option<IspPath>,
    /// Меры шумодава: ход работы или итог.
    pub measures: super::measure_api::MeasuresState,
    /// Картинки приборов продукта последнего кадра (`None` — выключены или кадра нет).
    pub scopes: Option<Arc<crate::gpu::stand_scopes::ScopePictures>>,
    /// Размер кадра текущего пути (качество — полезная область, видоискатель — вдвое меньше): по нему окно
    /// считает раскладку, курсор и увеличение. Сменился — вид окна сбрасывается на «вписать».
    pub frame_extent: Option<PixelExtent>,
    /// Совмещение показанного кадра с прошлым (`None` — вид «Совмещение» не показан или кадра нет).
    pub alignment: Option<AlignmentReport>,
    /// Последняя ошибка (серия не открылась, кадр не прочитался, GPU отказал) — текстом для окна.
    pub error: Option<String>,
}
