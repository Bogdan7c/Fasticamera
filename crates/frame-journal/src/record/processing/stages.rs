//! Словарь стадий ISP и отпечаток вида для записи `processing_params` (сессия 04, пакет F2).
//!
//! Журнал не знает типов `isp-vulkan` и `look-contract` (продюсер переводит свои типы сам, как и для `ParamChange`):
//! здесь только закрытый словарь имён стадий, набор из них без кучи и 64-битный отпечаток с видом строки.

use std::fmt;

use serde::Serialize;
use serde::ser::{SerializeSeq, Serializer};

/// Стадия прохода ISP (`processing_params.stages`). Порядок вариантов — порядок прохода; он же порядок имён в строке.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingStage {
    /// Уровни чёрного и белого.
    Levels,
    /// Коррекция виньетирования по калибровке объектива.
    LensShading,
    /// Баланс белого и обрезка пересвета.
    WhiteBalance,
    /// Демозаик 2×2.
    Demosaic,
    /// Матрицы камера → XYZ → экран.
    Color,
    /// Мягкое сжатие охвата.
    GamutCompression,
    /// Тон-кривая основы.
    Tone,
    /// Цвет вида: насыщенность, сочность, полосы оттенка.
    LookColor,
    /// Таблица вида (LUT).
    LookLut,
    /// Мягкое сжатие охвата выхода после основы.
    OutputGamutCompression,
    /// Кривая передачи выхода.
    Oetf,
    /// Статистика для AWB по плиткам.
    AwbStatistics,
}

impl ProcessingStage {
    /// Все стадии в порядке прохода.
    pub const ALL: [ProcessingStage; 12] = [
        ProcessingStage::Levels,
        ProcessingStage::LensShading,
        ProcessingStage::WhiteBalance,
        ProcessingStage::Demosaic,
        ProcessingStage::Color,
        ProcessingStage::GamutCompression,
        ProcessingStage::Tone,
        ProcessingStage::LookColor,
        ProcessingStage::LookLut,
        ProcessingStage::OutputGamutCompression,
        ProcessingStage::Oetf,
        ProcessingStage::AwbStatistics,
    ];

    /// Бит стадии в [`ProcessingStageSet`]: порядок ряда `ALL`.
    const fn bit(self) -> u16 {
        1 << (self as u16)
    }
}

/// Набор стадий ISP. Без кучи (`Copy`, два байта); в строку пишется массивом имён в порядке прохода
/// ([`ProcessingStage::ALL`]), пустой набор — `[]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProcessingStageSet(u16);

impl ProcessingStageSet {
    /// Пустой набор.
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Набор с добавленной стадией.
    pub const fn with(self, stage: ProcessingStage) -> Self {
        Self(self.0 | stage.bit())
    }

    /// Есть ли стадия в наборе.
    pub const fn contains(self, stage: ProcessingStage) -> bool {
        self.0 & stage.bit() != 0
    }

    /// Стадии набора в порядке прохода.
    pub fn iter(self) -> impl Iterator<Item = ProcessingStage> {
        ProcessingStage::ALL
            .into_iter()
            .filter(move |stage| self.contains(*stage))
    }
}

impl FromIterator<ProcessingStage> for ProcessingStageSet {
    fn from_iter<T: IntoIterator<Item = ProcessingStage>>(iter: T) -> Self {
        iter.into_iter().fold(Self::empty(), Self::with)
    }
}

impl Serialize for ProcessingStageSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(None)?;
        for stage in self.iter() {
            sequence.serialize_element(&stage)?;
        }
        sequence.end()
    }
}

/// Отпечаток вида (`LookRecipe::fingerprint()`): то же число, что пишут строки лога вида (сессия 14o) и снимок. В
/// строку журнала идёт как ровно 16 шестнадцатеричных цифр (нижний регистр, с ведущими нулями) — так отпечаток ищется
/// по логу текстом. Число лежит в записи как `u64`: запись остаётся `Copy` без кучи, текст строится при записи в файл.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LookFingerprint(pub u64);

impl fmt::Display for LookFingerprint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:016x}", self.0)
    }
}

impl Serialize for LookFingerprint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Без промежуточной строки: `serde_json` пишет `Display` прямо в выход.
        serializer.collect_str(self)
    }
}
