//! Слои журнала (E12–E14): каждая запись принадлежит ровно одному слою, выключенный слой не создаёт записей.
//!
//! «Основа» — не слой из этого списка: она пишется всегда при включённом журнале (тип `BaseRecord`).
//! В продукте слоёв пока нет (FR17): они появляются вместе со своими сессиями плана. Механизм проверяется
//! пробным слоем `Probe`, который существует только в `#[cfg(test)]` внутри crate-а.

use std::fmt;

/// Слой журнала.
///
/// Пока вариантов нет: слой добавляется в этот перечень вместе с первой записью своей сессии
/// (01a и далее), с именем для заголовка, индексом бита и строкой в списке настроек.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JournalLayer {
    /// Пробный слой для тестов механизма. В сборке продукта его нет.
    #[cfg(test)]
    Probe,
}

impl JournalLayer {
    /// Все слои, известные этой сборке (в тестах включая пробный).
    #[cfg(not(test))]
    pub const ALL: &'static [JournalLayer] = &[];
    /// Все слои, известные этой сборке (в тестах включая пробный).
    #[cfg(test)]
    pub const ALL: &'static [JournalLayer] = &[JournalLayer::Probe];

    /// Слои для раздела настроек. Всегда без пробного: механизм слоёв не показывается владельцу (FR17).
    pub const PRODUCT: &'static [JournalLayer] = &[];

    /// Имя слоя в заголовке журнала и в конфиге запуска.
    pub fn name(self) -> &'static str {
        match self {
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
            #[cfg(test)]
            JournalLayer::Probe => 0,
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

/// Желаемое состояние журнала: что владелец включил в настройках.
///
/// Во время записи изменение не действует до её конца (E14: набор слоёв фиксируется на старте записи).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JournalDesired {
    /// Общий тумблер журнала.
    pub enabled: bool,
    /// Включённые слои (основа пишется при `enabled` всегда).
    pub layers: LayerSet,
}

impl JournalDesired {
    /// Журнал выключен: ни потока, ни файлов.
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            layers: LayerSet::empty(),
        }
    }

    /// Журнал включён с заданным набором слоёв.
    pub const fn enabled(layers: LayerSet) -> Self {
        Self { enabled: true, layers }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_operations_round_trip() {
        let set = LayerSet::empty().with(JournalLayer::Probe);
        assert!(set.contains(JournalLayer::Probe));
        assert_eq!(set.names(), vec!["probe"]);
        assert!(!set.without(JournalLayer::Probe).contains(JournalLayer::Probe));
        assert!(set.without(JournalLayer::Probe).is_empty());
        assert_eq!(LayerSet::all(), set);
    }

    #[test]
    fn names_resolve_and_unknown_is_an_error() {
        assert_eq!(LayerSet::from_names(["probe"]), Ok(LayerSet::all()));
        assert_eq!(LayerSet::from_names(["nope"]), Err(UnknownLayer("nope".to_owned())));
        assert_eq!(LayerSet::from_names([]), Ok(LayerSet::empty()));
    }

    #[test]
    fn product_list_never_contains_the_probe_layer() {
        assert!(JournalLayer::PRODUCT.is_empty());
    }
}
