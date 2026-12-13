//! Слои журнала «чёрного ящика» в настройках (план `flight-recorder`, решения FR12, FR17, FR23).
//!
//! Словарь настроек не знает crate журнала (`frame-journal`): слой настроек — отдельный тип [`DebugLayer`], а
//! соответствие «слой настроек ↔ слой журнала» живёт только в корне сборки (`fasticamera-app`), там же тест, что
//! слой журнала без строки в настройках не появится незамеченным (FR17).
//!
//! Выбор слоёв хранит два независимых поля: тумблер «All Layers» и явно выбранный набор. Так выключение «All»
//! возвращает прежний выбор владельца, а слой, появившийся позже, «All» включает сам.

use serde::de::IntoDeserializer;
use serde::{Deserialize, Serialize};

/// Слой журнала, видимый владельцу в настройках. Новый слой добавляется вместе со своей сессией (FR17).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugLayer {
    /// «Обработка и зум»: сводки шейдеров обработки видео (FR22).
    ProcessingZoom,
    /// «Speed & Encoder»: процессор шага по стадиям, показ кадра кодеру, пакет кодера, запись в файл, подсказка
    /// системе (сессия 02, FR27).
    SpeedEncoder,
    /// «Stabilization & Gyro»: вход стабилизатора, решение по кадру, сырые отсчёты гироскопа, управление
    /// (сессия 03, FR29).
    Stabilization,
    /// «Denoise & Motion»: решения шумодава по кадру и результат совмещения плиток на видеокарте (сессия 04, FR32).
    Denoise,
    /// «Exposure»: плитки замера автоматики, замеры и вердикты расписания, ворота движка, принятые запросы экспозиции
    /// и метка в результате кадра (сессия 05, FR38).
    Exposure,
    /// «White Balance»: применённое рендером белое, решения движка по белому и оценка белого от HAL (сессия 05, FR38).
    WhiteBalance,
    /// «Focus»: состояние автофокуса и объектива по кадру, план и исход фокусировки (сессия 05, FR38).
    Focus,
}

impl DebugLayer {
    /// Все слои в порядке показа на странице. Порядок строк страницы и порядок в файле берутся отсюда.
    pub const ALL: [Self; 7] = [
        Self::ProcessingZoom,
        Self::SpeedEncoder,
        Self::Stabilization,
        Self::Denoise,
        Self::Exposure,
        Self::WhiteBalance,
        Self::Focus,
    ];

    /// Слой по имени из файла настроек (то же имя, что пишет `Serialize`); `None` — этой сборке слой неизвестен.
    /// Имена берутся у самого `Deserialize` перечисления, а не из второй таблицы: новый слой не потеряется.
    fn from_stored_name(name: &str) -> Option<Self> {
        let deserializer: serde::de::value::StrDeserializer<'_, serde::de::value::Error> = name.into_deserializer();
        Self::deserialize(deserializer).ok()
    }

    /// Бит слоя в наборе. Явный `match` без `_`: новый слой не соберётся, пока ему не дали бит.
    const fn mask(self) -> u32 {
        match self {
            Self::ProcessingZoom => 1 << 0,
            Self::SpeedEncoder => 1 << 1,
            Self::Stabilization => 1 << 2,
            Self::Denoise => 1 << 3,
            Self::Exposure => 1 << 4,
            Self::WhiteBalance => 1 << 5,
            Self::Focus => 1 << 6,
        }
    }
}

/// Положение тумблера: общего «All Layers» или одного слоя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerSwitch {
    /// Выключено — умолчание (FR23: пишется только основа).
    #[default]
    Off,
    /// Включено.
    On,
}

impl LayerSwitch {
    /// Включён ли тумблер (намерение вместо сравнения с вариантом на месте вызова).
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Набор слоёв, явно выбранных владельцем. В файле — список имён (`["processing_zoom"]`), в памяти — маска.
///
/// # Чтение файла: имена, которых эта сборка не знает, пропускаются
/// Файл настроек пишет любая сборка, а владелец переключается между сборками (сравнение «до/после»). Сборка новее
/// могла записать слой, которого в этой ещё нет (слои добавляются сессиями 02–07). Строгое чтение сочло бы весь файл
/// испорченным, и хранилище настроек отложило бы его в карантин вместе со ВСЕМИ настройками владельца. Поэтому
/// неизвестное имя слоя пропускается с предупреждением, а остальное читается как есть. Цена: эта сборка при первой же
/// записи не сохранит выбор неизвестного ей слоя — он вернётся к умолчанию «выключен» (FR23), это безопасная сторона.
/// Остальные значения настроек, как и прежде, читаются строго (недопустимое значение — испорченный файл).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(from = "Vec<String>", into = "Vec<DebugLayer>")]
pub struct DebugLayerSet {
    /// Биты слоёв ([`DebugLayer::mask`]); наружу не выдаётся.
    bits: u32,
}

impl DebugLayerSet {
    /// Пустой набор — умолчание.
    pub const EMPTY: Self = Self { bits: 0 };

    /// Набор из всех существующих слоёв (включая те, что появятся позже).
    pub fn all() -> Self {
        DebugLayer::ALL.into_iter().collect()
    }

    /// Есть ли слой в наборе.
    pub const fn contains(self, layer: DebugLayer) -> bool {
        self.bits & layer.mask() != 0
    }

    /// Пуст ли набор.
    pub const fn is_empty(self) -> bool {
        self.bits == 0
    }

    /// Набор с добавленным или убранным слоем; сам набор не меняется.
    pub const fn with(self, layer: DebugLayer, switch: LayerSwitch) -> Self {
        match switch {
            LayerSwitch::On => Self {
                bits: self.bits | layer.mask(),
            },
            LayerSwitch::Off => Self {
                bits: self.bits & !layer.mask(),
            },
        }
    }

    /// Слои набора в порядке [`DebugLayer::ALL`].
    pub fn iter(self) -> impl Iterator<Item = DebugLayer> {
        DebugLayer::ALL.into_iter().filter(move |layer| self.contains(*layer))
    }
}

impl FromIterator<DebugLayer> for DebugLayerSet {
    fn from_iter<I: IntoIterator<Item = DebugLayer>>(layers: I) -> Self {
        layers
            .into_iter()
            .fold(Self::EMPTY, |set, layer| set.with(layer, LayerSwitch::On))
    }
}

/// Файл хранит список имён; повтор имени схлопывается (набор не знает кратности), неизвестное имя пропускается.
impl From<Vec<String>> for DebugLayerSet {
    fn from(names: Vec<String>) -> Self {
        names
            .into_iter()
            .filter_map(|name| {
                let layer = DebugLayer::from_stored_name(&name);
                if layer.is_none() {
                    // Читается один раз при открытии файла настроек, так что это одно предупреждение за запуск.
                    tracing::warn!(
                        layer = %name,
                        "в настройках журнала слой, которого эта сборка не знает (файл записала другая сборка): пропущен"
                    );
                }
                layer
            })
            .collect()
    }
}

impl From<DebugLayerSet> for Vec<DebugLayer> {
    fn from(set: DebugLayerSet) -> Self {
        set.iter().collect()
    }
}

/// Выбор слоёв журнала: «All Layers» отдельно от явного набора.
///
/// Эффективный набор — [`Self::includes`]: при включённом «All» входит любой слой, иначе только выбранные.
/// Выключение «All» не стирает `chosen`, поэтому прежний выбор возвращается как был (FR12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DebugLayerSelection {
    /// Тумблер «All Layers»: пишутся все слои, в том числе будущие.
    pub all_layers: LayerSwitch,
    /// Слои, выбранные по одному. Действуют, пока «All Layers» выключен.
    pub chosen: DebugLayerSet,
}

impl DebugLayerSelection {
    /// Пишется ли слой при этом выборе.
    pub const fn includes(self, layer: DebugLayer) -> bool {
        self.all_layers.is_on() || self.chosen.contains(layer)
    }

    /// Выбор с переключённым слоем (`chosen`); тумблер «All Layers» не трогается.
    pub const fn with_layer(self, layer: DebugLayer, switch: LayerSwitch) -> Self {
        Self {
            all_layers: self.all_layers,
            chosen: self.chosen.with(layer, switch),
        }
    }

    /// Выбор с новым положением «All Layers»; `chosen` не трогается.
    pub const fn with_all_layers(self, switch: LayerSwitch) -> Self {
        Self {
            all_layers: switch,
            chosen: self.chosen,
        }
    }

    /// Все пишущиеся слои в порядке [`DebugLayer::ALL`].
    pub fn effective_layers(self) -> impl Iterator<Item = DebugLayer> {
        DebugLayer::ALL.into_iter().filter(move |layer| self.includes(*layer))
    }
}
