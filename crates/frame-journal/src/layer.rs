//! Слои журнала (E12–E14): каждая запись принадлежит ровно одному слою, выключенный слой не создаёт записей.
//!
//! «Основа» — не слой из этого списка: она пишется всегда при включённом журнале (тип `BaseRecord`).
//! Слои появляются вместе со своими сессиями плана (FR17): «Обработка и зум» (сессия 01a), «Скорость и кодер» (02),
//! «Стабилизация и гироскоп» (03), «Denoise & Motion» (04), «Exposure», «White Balance», «Focus» (05).
//! Механизм слоёв дополнительно проверяется пробным слоем `Probe`, который существует только в
//! `#[cfg(test)]` внутри crate-а и в продукт не попадает.

use std::fmt;

use crate::summary::JournalSummaryGrid;

/// Слой журнала.
///
/// Слой добавляется в этот перечень вместе с первой записью своей сессии, с именем для заголовка, индексом
/// бита и строкой в списке настроек.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JournalLayer {
    /// «Обработка и зум» (сессия 01a): сводки шейдеров основной обработки кадра.
    ProcessingZoom,
    /// «Скорость и кодер» (сессия 02): процессор шага, показ кодеру, пакет кодера, запись в файл, подсказка системе.
    SpeedEncoder,
    /// «Stabilization & Gyro» (сессия 03): вход стабилизатора, решение по кадру, сырые отсчёты гироскопа, управление.
    Stabilization,
    /// «Denoise & Motion» (сессия 04): решения шумодава по кадру и результат совмещения плиток на GPU.
    Denoise,
    /// «Exposure» (сессия 05, FR38): кадр автоэкспозиции, замеры, решения движка, запросы к камере, результат кадра.
    Exposure,
    /// «White Balance» (сессия 05, FR38): применённое белое кадра, удерживаемое белое движка, оценка белого от HAL.
    White,
    /// «Focus» (сессия 05, FR38): состояние автофокуса и линзы кадра, план и исход фокусировки движка.
    Focus,
    /// Пробный слой для тестов механизма. В сборке продукта его нет.
    #[cfg(test)]
    Probe,
}

impl JournalLayer {
    /// Все слои, известные этой сборке (в тестах включая пробный).
    #[cfg(not(test))]
    pub const ALL: &'static [JournalLayer] = &[
        JournalLayer::ProcessingZoom,
        JournalLayer::SpeedEncoder,
        JournalLayer::Stabilization,
        JournalLayer::Denoise,
        JournalLayer::Exposure,
        JournalLayer::White,
        JournalLayer::Focus,
    ];
    /// Все слои, известные этой сборке (в тестах включая пробный).
    #[cfg(test)]
    pub const ALL: &'static [JournalLayer] = &[
        JournalLayer::ProcessingZoom,
        JournalLayer::SpeedEncoder,
        JournalLayer::Stabilization,
        JournalLayer::Denoise,
        JournalLayer::Exposure,
        JournalLayer::White,
        JournalLayer::Focus,
        JournalLayer::Probe,
    ];

    /// Слои для раздела настроек. Всегда без пробного: механизм слоёв не показывается владельцу (FR17).
    pub const PRODUCT: &'static [JournalLayer] = &[
        JournalLayer::ProcessingZoom,
        JournalLayer::SpeedEncoder,
        JournalLayer::Stabilization,
        JournalLayer::Denoise,
        JournalLayer::Exposure,
        JournalLayer::White,
        JournalLayer::Focus,
    ];

    /// Имя слоя в заголовке журнала и в конфиге запуска.
    pub fn name(self) -> &'static str {
        match self {
            JournalLayer::ProcessingZoom => "processing_zoom",
            JournalLayer::SpeedEncoder => "speed_encoder",
            JournalLayer::Stabilization => "stabilization",
            JournalLayer::Denoise => "denoise",
            JournalLayer::Exposure => "exposure",
            JournalLayer::White => "white",
            JournalLayer::Focus => "focus",
            #[cfg(test)]
            JournalLayer::Probe => "probe",
        }
    }

    /// Слой по имени из конфига запуска.
    pub fn from_name(name: &str) -> Option<JournalLayer> {
        Self::ALL.iter().copied().find(|layer| layer.name() == name)
    }

    /// Номер бита слоя в [`LayerSet`].
    fn bit_index(self) -> u32 {
        match self {
            JournalLayer::ProcessingZoom => 0,
            JournalLayer::SpeedEncoder => 1,
            JournalLayer::Stabilization => 2,
            JournalLayer::Denoise => 3,
            JournalLayer::Exposure => 4,
            JournalLayer::White => 5,
            JournalLayer::Focus => 6,
            #[cfg(test)]
            JournalLayer::Probe => 7,
        }
    }

    pub(crate) fn mask(self) -> u32 {
        1 << self.bit_index()
    }
}

/// Имя слоя из конфига запуска не найдено среди слоёв этой сборки.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown journal layer `{0}`")]
pub struct UnknownLayer(pub String);

/// Набор слоёв (компактная битовая маска; значения `Copy`, годятся для атомарной публикации).
#[derive(Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct LayerSet(u32);

impl LayerSet {
    /// Ни одного слоя: пишется только основа.
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Все слои этой сборки («включить все слои»).
    pub fn all() -> Self {
        JournalLayer::ALL
            .iter()
            .fold(Self::empty(), |set, layer| set.with(*layer))
    }

    /// Набор по именам слоёв из конфига запуска; неизвестное имя — ошибка, а не молчаливый пропуск.
    pub fn from_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Self, UnknownLayer> {
        let mut set = Self::empty();
        for name in names {
            let layer = JournalLayer::from_name(name).ok_or_else(|| UnknownLayer(name.to_owned()))?;
            set = set.with(layer);
        }
        Ok(set)
    }

    /// Набор с добавленным слоем.
    pub fn with(self, layer: JournalLayer) -> Self {
        Self(self.0 | layer.mask())
    }

    /// Набор без слоя.
    pub fn without(self, layer: JournalLayer) -> Self {
        Self(self.0 & !layer.mask())
    }

    /// Включён ли слой в набор.
    pub fn contains(self, layer: JournalLayer) -> bool {
        self.0 & layer.mask() != 0
    }

    /// Пуст ли набор.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Слои набора в порядке перечня [`JournalLayer::ALL`].
    pub fn iter(self) -> impl Iterator<Item = JournalLayer> {
        JournalLayer::ALL
            .iter()
            .copied()
            .filter(move |layer| self.contains(*layer))
    }

    /// Имена включённых слоёв для заголовка журнала.
    pub fn names(self) -> Vec<&'static str> {
        self.iter().map(JournalLayer::name).collect()
    }

    pub(crate) fn bits(self) -> u32 {
        self.0
    }

    pub(crate) fn from_bits(bits: u32) -> Self {
        Self(bits)
    }
}

impl fmt::Debug for LayerSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_set().entries(self.names()).finish()
    }
}

/// Сколько данных о сетке искажения стабилизатора пишет слой `stabilization` (FR30, E14).
///
/// Полная сетка — это около +18 МБ журнала в минуту в 1080p60, поэтому по умолчанию пишется только сводка сетки
/// (наибольший сдвиг узла в `stab_frame`). Значение, как и набор слоёв, фиксируется на старте записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WarpGridDetail {
    /// Только сводка сетки в записи кадра: строк `stab_grid` нет.
    #[default]
    SummaryOnly,
    /// Ещё и полная сетка каждого кадра (`stab_grid`): ровно то, что ушло в шейдер.
    Full,
}

impl WarpGridDetail {
    /// Включена ли полная сетка.
    pub const fn is_full(self) -> bool {
        matches!(self, Self::Full)
    }
}

/// Желаемое состояние журнала: что владелец включил в настройках.
///
/// Во время записи изменение не действует до её конца (E14: набор слоёв и сетка зон сводки фиксируются на
/// старте записи).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JournalDesired {
    /// Общий тумблер журнала.
    pub enabled: bool,
    /// Включённые слои (основа пишется при `enabled` всегда).
    pub layers: LayerSet,
    /// Сетка зон сводок шейдеров (FR21: одна на все слои). Применяется так же, как слои: служба урезает её до
    /// `JournalConfig::summary_grid_max_side`, а во время записи ждёт её конца.
    pub summary_grid: JournalSummaryGrid,
    /// Подробность сетки искажения стабилизатора (FR30). Действует, только если включён слой `stabilization`:
    /// без него приёмник полную сетку не запрашивает. Фиксируется на старте записи.
    pub warp_grid: WarpGridDetail,
}

impl JournalDesired {
    /// Журнал выключен: ни потока, ни файлов.
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            layers: LayerSet::empty(),
            summary_grid: JournalSummaryGrid::DEFAULT,
            warp_grid: WarpGridDetail::SummaryOnly,
        }
    }

    /// Журнал включён с заданным набором слоёв и сеткой зон по умолчанию (4×4).
    pub const fn enabled(layers: LayerSet) -> Self {
        Self {
            enabled: true,
            layers,
            summary_grid: JournalSummaryGrid::DEFAULT,
            warp_grid: WarpGridDetail::SummaryOnly,
        }
    }

    /// То же желание, но с выбранной сеткой зон сводок.
    pub const fn with_summary_grid(self, summary_grid: JournalSummaryGrid) -> Self {
        Self { summary_grid, ..self }
    }

    /// То же желание, но с выбранной подробностью сетки искажения стабилизатора (FR30).
    pub const fn with_warp_grid(self, warp_grid: WarpGridDetail) -> Self {
        Self { warp_grid, ..self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_operations_round_trip() {
        let set = LayerSet::empty().with(JournalLayer::Probe);
        assert!(set.contains(JournalLayer::Probe));
        assert!(
            !set.contains(JournalLayer::ProcessingZoom),
            "соседний слой не включился"
        );
        assert_eq!(set.names(), vec!["probe"]);
        assert!(!set.without(JournalLayer::Probe).contains(JournalLayer::Probe));
        assert!(set.without(JournalLayer::Probe).is_empty());
        // «Все слои» в тестах — продуктовый и пробный, в порядке перечня `ALL`.
        assert_eq!(
            LayerSet::all().names(),
            vec![
                "processing_zoom",
                "speed_encoder",
                "stabilization",
                "denoise",
                "exposure",
                "white",
                "focus",
                "probe"
            ]
        );
    }

    #[test]
    fn names_resolve_and_unknown_is_an_error() {
        assert_eq!(
            LayerSet::from_names(["processing_zoom"]),
            Ok(LayerSet::empty().with(JournalLayer::ProcessingZoom))
        );
        assert_eq!(
            LayerSet::from_names(["speed_encoder"]),
            Ok(LayerSet::empty().with(JournalLayer::SpeedEncoder))
        );
        assert_eq!(
            LayerSet::from_names(["stabilization"]),
            Ok(LayerSet::empty().with(JournalLayer::Stabilization))
        );
        assert_eq!(
            LayerSet::from_names(["denoise"]),
            Ok(LayerSet::empty().with(JournalLayer::Denoise))
        );
        assert_eq!(
            LayerSet::from_names(["exposure"]),
            Ok(LayerSet::empty().with(JournalLayer::Exposure))
        );
        assert_eq!(
            LayerSet::from_names(["white"]),
            Ok(LayerSet::empty().with(JournalLayer::White))
        );
        assert_eq!(
            LayerSet::from_names(["focus"]),
            Ok(LayerSet::empty().with(JournalLayer::Focus))
        );
        assert_eq!(
            LayerSet::from_names([
                "probe",
                "processing_zoom",
                "speed_encoder",
                "stabilization",
                "denoise",
                "exposure",
                "white",
                "focus"
            ]),
            Ok(LayerSet::all())
        );
        assert_eq!(LayerSet::from_names(["nope"]), Err(UnknownLayer("nope".to_owned())));
        assert_eq!(LayerSet::from_names([]), Ok(LayerSet::empty()));
    }

    #[test]
    fn product_list_has_the_product_layers_and_never_the_probe() {
        assert_eq!(
            JournalLayer::PRODUCT,
            &[
                JournalLayer::ProcessingZoom,
                JournalLayer::SpeedEncoder,
                JournalLayer::Stabilization,
                JournalLayer::Denoise,
                JournalLayer::Exposure,
                JournalLayer::White,
                JournalLayer::Focus
            ]
        );
        assert!(!JournalLayer::PRODUCT.contains(&JournalLayer::Probe));
        assert!(
            JournalLayer::ALL.contains(&JournalLayer::Probe),
            "в тестах пробный слой есть"
        );
    }

    #[test]
    fn layer_bits_are_distinct() {
        let masks: Vec<u32> = JournalLayer::ALL.iter().map(|layer| layer.mask()).collect();
        assert_eq!(
            masks,
            vec![
                0b0000_0001,
                0b0000_0010,
                0b0000_0100,
                0b0000_1000,
                0b0001_0000,
                0b0010_0000,
                0b0100_0000,
                0b1000_0000
            ]
        );
    }

    #[test]
    fn desired_defaults_to_the_default_grid_and_the_builder_replaces_it() {
        use crate::summary::SummaryGridSide;
        assert_eq!(
            JournalDesired::enabled(LayerSet::empty()).summary_grid,
            JournalSummaryGrid::DEFAULT
        );
        assert_eq!(JournalDesired::disabled().summary_grid, JournalSummaryGrid::DEFAULT);
        let eight = JournalSummaryGrid::square(SummaryGridSide::new(8).unwrap());
        let desired = JournalDesired::enabled(LayerSet::all()).with_summary_grid(eight);
        assert!(desired.enabled);
        assert_eq!(
            desired.layers,
            LayerSet::all(),
            "построитель сетки не трогает остальное"
        );
        assert_eq!(desired.summary_grid, eight);
    }
}
