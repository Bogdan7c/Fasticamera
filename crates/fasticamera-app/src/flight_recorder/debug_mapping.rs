//! Соответствие «настройки Debug ↔ журнал» (план `flight-recorder`, FR12, FR17, FR21).
//!
//! Словарь настроек (`settings-contract`) и журнал (`frame-journal`) намеренно не знают друг друга: оба — листья
//! графа. Связывает их только composition root, то есть этот модуль, и только он. Все соответствия — явные `match`
//! без `_`: новый слой журнала или настроек не соберётся, пока ему не дали пару. Тесты ниже дополнительно проверяют,
//! что каждый продуктовый слой журнала имеет строку в настройках и наоборот (FR17: слой без строки не появится тихо).

use frame_journal::{JournalDesired, JournalLayer, JournalSummaryGrid, LayerSet, SummaryGridError, SummaryGridSide};
use settings_contract::{DebugLayer, DebugLayerSelection, SummaryGridSetting};

/// Слой журнала, которому соответствует слой настроек.
pub(crate) const fn journal_layer_of(layer: DebugLayer) -> JournalLayer {
    match layer {
        DebugLayer::ProcessingZoom => JournalLayer::ProcessingZoom,
        DebugLayer::SpeedEncoder => JournalLayer::SpeedEncoder,
    }
}

/// Слой настроек, которому соответствует слой журнала. Обратное направление нужно только тесту полноты:
/// добавили слой журнала — без строки в настройках этот `match` не соберётся (в тестовой сборке).
#[cfg(test)]
pub(crate) const fn debug_layer_of(layer: JournalLayer) -> DebugLayer {
    match layer {
        JournalLayer::ProcessingZoom => DebugLayer::ProcessingZoom,
        JournalLayer::SpeedEncoder => DebugLayer::SpeedEncoder,
    }
}

/// Слои журнала, которые пишутся при данном выборе владельца. «All Layers» берёт ВСЕ слои журнала, включая
/// появившиеся позже; иначе — только выбранные.
pub(crate) fn journal_layers_of(selection: DebugLayerSelection) -> LayerSet {
    if selection.all_layers.is_on() {
        return LayerSet::all();
    }
    selection
        .chosen
        .iter()
        .fold(LayerSet::empty(), |set, layer| set.with(journal_layer_of(layer)))
}

/// Сетка зон журнала для стороны из настроек. Словарь настроек и журнал держат свои пределы (`1..=16`) каждый у себя;
/// расхождение пределов — ошибка, а не молчаливая подгонка (тест ниже следит, что сегодня они равны).
pub(crate) fn journal_grid_of(grid: SummaryGridSetting) -> Result<JournalSummaryGrid, SummaryGridError> {
    SummaryGridSide::new(u32::from(grid.side())).map(JournalSummaryGrid::square)
}

/// Желаемое состояние журнала по выбору слоёв и сетки. Сетка вне пределов журнала не роняет приложение: берётся
/// сетка по умолчанию с предупреждением в лог (молча терять выбор владельца нельзя).
pub(crate) fn desired_from(selection: DebugLayerSelection, grid: SummaryGridSetting) -> JournalDesired {
    let summary_grid = journal_grid_of(grid).unwrap_or_else(|error| {
        tracing::warn!(
            target: "fasticamera::flight_recorder",
            %error,
            "сетка из настроек не принята журналом: взята сетка по умолчанию"
        );
        JournalSummaryGrid::DEFAULT
    });
    JournalDesired::enabled(journal_layers_of(selection)).with_summary_grid(summary_grid)
}

#[cfg(test)]
mod tests {
    use settings_contract::{DEFAULT_SUMMARY_GRID_SIDE, LayerSwitch, MAX_SUMMARY_GRID_SIDE, MIN_SUMMARY_GRID_SIDE};

    use super::*;

    #[test]
    fn every_product_journal_layer_has_a_settings_layer_and_the_other_way_round() {
        // Слой журнала -> слой настроек -> тот же слой журнала, и все продуктовые слои покрыты.
        for journal_layer in JournalLayer::PRODUCT {
            let settings_layer = debug_layer_of(*journal_layer);
            assert!(
                DebugLayer::ALL.contains(&settings_layer),
                "слой журнала {journal_layer:?} без строки в настройках (FR17)"
            );
            assert_eq!(journal_layer_of(settings_layer), *journal_layer);
        }
        for settings_layer in DebugLayer::ALL {
            let journal_layer = journal_layer_of(settings_layer);
            assert!(
                JournalLayer::PRODUCT.contains(&journal_layer),
                "слой настроек {settings_layer:?} указывает на слой, которого нет в продукте журнала"
            );
        }
        assert_eq!(
            JournalLayer::PRODUCT.len(),
            DebugLayer::ALL.len(),
            "число продуктовых слоёв журнала и строк настроек должно совпадать"
        );
    }

    #[test]
    fn the_grid_vocabularies_of_settings_and_journal_agree() {
        assert_eq!(
            u32::from(DEFAULT_SUMMARY_GRID_SIDE),
            SummaryGridSide::DEFAULT.get(),
            "умолчание настроек и журнала разошлось"
        );
        assert_eq!(
            u32::from(MAX_SUMMARY_GRID_SIDE),
            SummaryGridSide::MAX.get(),
            "предел настроек и журнала разошёлся"
        );
        for side in MIN_SUMMARY_GRID_SIDE..=MAX_SUMMARY_GRID_SIDE {
            let setting = SummaryGridSetting::try_from(side).expect("сторона в пределах настроек");
            let grid = journal_grid_of(setting).expect("журнал принимает любую сторону настроек");
            assert_eq!(grid.columns().get(), u32::from(side));
            assert_eq!(grid.rows().get(), u32::from(side), "сетка квадратная");
        }
    }

    #[test]
    fn all_layers_takes_every_journal_layer_and_a_choice_takes_only_the_chosen() {
        let nothing = DebugLayerSelection::default();
        assert!(
            journal_layers_of(nothing).is_empty(),
            "умолчание: пишется только основа"
        );

        let chosen = nothing.with_layer(DebugLayer::ProcessingZoom, LayerSwitch::On);
        assert!(journal_layers_of(chosen).contains(JournalLayer::ProcessingZoom));
        assert!(
            !journal_layers_of(chosen).contains(JournalLayer::SpeedEncoder),
            "выбран один слой: соседний не включился"
        );
        let speed = nothing.with_layer(DebugLayer::SpeedEncoder, LayerSwitch::On);
        assert_eq!(
            journal_layers_of(speed),
            LayerSet::empty().with(JournalLayer::SpeedEncoder),
            "слой «Speed & Encoder» доходит до слоя журнала с тем же названием"
        );

        let all = nothing.with_all_layers(LayerSwitch::On);
        assert_eq!(
            journal_layers_of(all),
            LayerSet::all(),
            "All включает слой, которого не выбирали"
        );

        let restored = all.with_all_layers(LayerSwitch::Off);
        assert_eq!(
            journal_layers_of(restored),
            journal_layers_of(nothing),
            "выключили All — выбор как был"
        );
    }

    #[test]
    fn the_desired_state_carries_the_layers_and_the_grid_of_the_settings() {
        let selection = DebugLayerSelection::default().with_layer(DebugLayer::ProcessingZoom, LayerSwitch::On);
        let grid = SummaryGridSetting::try_from(8).expect("8 допустимо");

        let desired = desired_from(selection, grid);

        assert!(desired.enabled);
        assert!(desired.layers.contains(JournalLayer::ProcessingZoom));
        assert_eq!(desired.summary_grid.columns().get(), 8);
        assert_eq!(desired.summary_grid.rows().get(), 8);
    }
}
