//! Типы мер шумодава на границе «окно ↔ движок»: запрос, ход работы, итоговая таблица по зонам яркости.
//!
//! Таблица — свёртка мер `denoise-metrics` по кадрам серии: окно её только показывает и форматирует, ничего не
//! считает. Исход каждой меры — число или явная причина его отсутствия ([`Measurement`]): «в зоне нет отсчётов» и
//! «в эталоне нет фактуры» — разные ситуации, и владельцу важно видеть, какая случилась.

use std::sync::Arc;

use denoise_metrics::{Measurement, Zone};

/// Запрос на расчёт мер.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MeasureRequest {
    /// Сколько первых кадров серии мерить. `None` — половина серии: остальные кадры идут в эталон (кадры, которые
    /// меряем, в эталон не входят — иначе их шум коррелировал бы с эталоном и «осталось шума» занижалось бы).
    pub measured_frames: Option<u64>,
    /// Сколько кадров взять в эталон (из оставшихся после измеряемых, начиная с первого оставшегося). `None` — все
    /// оставшиеся. Полный кадр 12 Мп стоит заметного времени на кадр эталона, поэтому у длинной серии число
    /// ограничивают: чем больше кадров, тем меньше собственный шум эталона.
    pub reference_frames: Option<u64>,
}

/// Какая часть работы идёт.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasurePhase {
    /// Эталон «чистого кадра»: среднее «до» кадров, которые не меряем.
    Reference,
    /// Измеряемые кадры по порядку через набор A.
    Measuring,
}

/// Ход работы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasureProgress {
    /// Часть работы.
    pub phase: MeasurePhase,
    /// Сколько кадров части готово.
    pub done: u64,
    /// Сколько кадров в части.
    pub total: u64,
}

/// Состояние мер для окна.
#[derive(Debug, Clone, Default)]
pub enum MeasuresState {
    /// Меры не считали (или серию сменили).
    #[default]
    Idle,
    /// Идёт работа.
    Running(MeasureProgress),
    /// Готово: таблица.
    Finished(Arc<MeasureTable>),
    /// Работу прервала новая команда: таблицы нет (полуготовые числа за готовые не выдаются).
    Interrupted(MeasureProgress),
    /// Работа не удалась (в серии мало кадров, GPU или мера отказала).
    Failed(String),
}

/// Шум канала: до и после, доля «осталось».
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseRow {
    /// СКО «до» (без шума эталона).
    pub before_rms: f64,
    /// СКО «после» (без шума эталона).
    pub after_rms: f64,
    /// Остаточный шум самого эталона, который вычтен.
    pub reference_noise_rms: f64,
    /// Доля «осталось шума»: 1 — ничего не убрано, 0 — убрано всё.
    pub remaining_share: Measurement<f64>,
}

/// Цветные пятна: до и после.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlotchRow {
    /// СКО пятен «до».
    pub before_rms: f64,
    /// СКО пятен «после».
    pub after_rms: f64,
}

/// Сдвиг среднего канала.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShiftRow {
    /// В линейных долях белого.
    pub absolute: f64,
    /// В долях среднего эталона в зоне.
    pub relative: Measurement<f64>,
}

/// Мерцание: разброс от кадра к кадру до и после.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlickerRow {
    /// Яркость «до».
    pub before_luma: f64,
    /// Яркость «после».
    pub after_luma: f64,
    /// Цвет «до».
    pub before_color: f64,
    /// Цвет «после».
    pub after_color: f64,
    /// Во сколько раз изменилась яркостная часть («после» / «до»).
    pub luma_ratio: Measurement<f64>,
}

/// Все меры одной зоны яркости, усреднённые по измеренным кадрам.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoneRow {
    /// Квадратов 2×2 в зоне.
    pub quad_count: usize,
    /// Среднее яркости эталона в зоне.
    pub reference_mean_luma: f64,
    /// Шум яркости.
    pub luma_noise: NoiseRow,
    /// Шум цвета.
    pub color_noise: NoiseRow,
    /// Сохранение фактуры (1 — всё на месте).
    pub texture_retention: Measurement<f64>,
    /// Цветные пятна.
    pub blotches: Measurement<BlotchRow>,
    /// Сдвиг среднего яркости.
    pub luma_shift: ShiftRow,
    /// Сдвиг среднего R − G.
    pub red_minus_green_shift: ShiftRow,
    /// Сдвиг среднего B − G.
    pub blue_minus_green_shift: ShiftRow,
    /// Мерцание.
    pub flicker: Measurement<FlickerRow>,
}

/// Итог: меры по четырём зонам яркости и условия расчёта.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasureTable {
    /// Сколько кадров измерено.
    pub measured_frames: usize,
    /// Из скольких кадров построен эталон.
    pub reference_frames: usize,
    /// Пар соседних кадров в мере мерцания.
    pub flicker_pairs: usize,
    /// Названных пропусков записи среди измеренных кадров (мерцание считает через них как через соседей).
    pub gaps_in_measured_frames: usize,
    /// Среднее время на измеряемый кадр (кадр через набор A, чтение срезов и меры), мс.
    pub milliseconds_per_measured_frame: f64,
    zones: [Measurement<ZoneRow>; denoise_metrics::ZONE_COUNT],
}

impl MeasureTable {
    /// Собирает таблицу из готовых строк зон (порядок — `Zone::ALL`).
    pub fn new(conditions: MeasureConditions, zones: [Measurement<ZoneRow>; denoise_metrics::ZONE_COUNT]) -> Self {
        Self {
            measured_frames: conditions.measured_frames,
            reference_frames: conditions.reference_frames,
            flicker_pairs: conditions.flicker_pairs,
            gaps_in_measured_frames: conditions.gaps_in_measured_frames,
            milliseconds_per_measured_frame: conditions.milliseconds_per_measured_frame,
            zones,
        }
    }

    /// Меры зоны или причина, почему их нет.
    pub fn zone(&self, zone: Zone) -> &Measurement<ZoneRow> {
        &self.zones[zone.index()]
    }
}

/// Условия расчёта (что попало в таблицу).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeasureConditions {
    /// Измеренных кадров.
    pub measured_frames: usize,
    /// Кадров эталона.
    pub reference_frames: usize,
    /// Пар кадров мерцания.
    pub flicker_pairs: usize,
    /// Пропусков записи среди измеренных.
    pub gaps_in_measured_frames: usize,
    /// Мс на измеряемый кадр.
    pub milliseconds_per_measured_frame: f64,
}
