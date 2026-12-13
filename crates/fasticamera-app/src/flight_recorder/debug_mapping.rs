//! Соответствие «настройки Debug ↔ журнал» (план `flight-recorder`, FR12, FR17, FR21, FR32, FR34).
//!
//! Словарь настроек (`settings-contract`) и журнал (`frame-journal`) намеренно не знают друг друга: оба — листья
//! графа. Связывает их только composition root, то есть этот модуль, и только он. Все соответствия — явные `match`
//! без `_`: новый слой журнала или настроек не соберётся, пока ему не дали пару. Тесты ниже дополнительно проверяют,
//! что каждый продуктовый слой журнала имеет строку в настройках и наоборот (FR17: слой без строки не появится тихо).

use frame_journal::{
    JournalDesired, JournalLayer, JournalSummaryGrid, LayerSet, SummaryGridError, SummaryGridSide, WarpGridDetail,
};
use settings_contract::{DebugLayer, DebugLayerSelection, DebugSettings, SummaryGridSetting, WarpGridSetting};

/// Слой журнала, которому соответствует слой настроек.
pub(crate) const fn journal_layer_of(layer: DebugLayer) -> JournalLayer {
    match layer {
        DebugLayer::ProcessingZoom => JournalLayer::ProcessingZoom,
        DebugLayer::SpeedEncoder => JournalLayer::SpeedEncoder,
        DebugLayer::Stabilization => JournalLayer::Stabilization,
        DebugLayer::Denoise => JournalLayer::Denoise,
        DebugLayer::Exposure => JournalLayer::Exposure,
        DebugLayer::WhiteBalance => JournalLayer::White,
        DebugLayer::Focus => JournalLayer::Focus,
    }
}

/// Слой настроек, которому соответствует слой журнала. Обратное направление нужно только тесту полноты:
/// добавили слой журнала — без строки в настройках этот `match` не соберётся (в тестовой сборке).
#[cfg(test)]
pub(crate) const fn debug_layer_of(layer: JournalLayer) -> DebugLayer {
    match layer {
        JournalLayer::ProcessingZoom => DebugLayer::ProcessingZoom,
        JournalLayer::SpeedEncoder => DebugLayer::SpeedEncoder,
        JournalLayer::Stabilization => DebugLayer::Stabilization,
        JournalLayer::Denoise => DebugLayer::Denoise,
        JournalLayer::Exposure => DebugLayer::Exposure,
        JournalLayer::White => DebugLayer::WhiteBalance,
        JournalLayer::Focus => DebugLayer::Focus,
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

/// Сетка зон журнала для стороны из настроек. Словарь настроек и журнал держат свои пределы (`1..=32`) каждый у себя;
/// расхождение пределов — ошибка, а не молчаливая подгонка (тест ниже следит, что сегодня они равны).
pub(crate) fn journal_grid_of(grid: SummaryGridSetting) -> Result<JournalSummaryGrid, SummaryGridError> {
    SummaryGridSide::new(u32::from(grid.side())).map(JournalSummaryGrid::square)
}

/// Подробность сетки искажения журнала для значения из настроек (FR30). Явный `match` без `_`: новое значение
/// настроек не соберётся, пока ему не дали пару в журнале.
pub(crate) const fn journal_warp_grid_of(setting: WarpGridSetting) -> WarpGridDetail {
    match setting {
        WarpGridSetting::SummaryOnly => WarpGridDetail::SummaryOnly,
        WarpGridSetting::Full => WarpGridDetail::Full,
    }
}

/// Желаемое состояние журнала по настройкам Debug: слои, сетка зон и подробность сетки искажения. Сетка зон вне
/// пределов журнала не роняет приложение: берётся сетка по умолчанию с предупреждением в лог (молча терять выбор
/// владельца нельзя). Подробность сетки искажения от слоёв не зависит: без слоя `stabilization` журнал сам её
/// игнорирует (E13), а слой полная сетка сама не включает.
pub(crate) fn desired_from(settings: DebugSettings) -> JournalDesired {
    let DebugSettings {
        layers: selection,
        summary_grid: grid,
        warp_grid,
        ..
    } = settings;
    let summary_grid = journal_grid_of(grid).unwrap_or_else(|error| {
        tracing::warn!(
            target: "fasticamera::flight_recorder",
            %error,
            "сетка из настроек не принята журналом: взята сетка по умолчанию"
        );
        JournalSummaryGrid::DEFAULT
    });
    JournalDesired::enabled(journal_layers_of(selection))
        .with_summary_grid(summary_grid)
        .with_warp_grid(journal_warp_grid_of(warp_grid))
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

        let settings = DebugSettings {
            layers: selection,
            summary_grid: grid,
            ..DebugSettings::default()
        };
        let desired = desired_from(settings);

        assert!(desired.enabled);
        assert!(desired.layers.contains(JournalLayer::ProcessingZoom));
        assert_eq!(desired.summary_grid.columns().get(), 8);
        assert_eq!(desired.summary_grid.rows().get(), 8);
    }

    #[test]
    fn the_warp_grid_setting_reaches_the_journal_without_touching_the_layers() {
        // Умолчание — сводка.
        assert_eq!(
            desired_from(DebugSettings::default()).warp_grid,
            WarpGridDetail::SummaryOnly
        );

        // Полная сетка включена, слоёв не выбрано: подробность дошла, слой сам не включился.
        let settings = DebugSettings {
            warp_grid: WarpGridSetting::Full,
            ..DebugSettings::default()
        };
        let desired = desired_from(settings);
        assert_eq!(desired.warp_grid, WarpGridDetail::Full);
        assert!(
            desired.layers.is_empty(),
            "полная сетка не включает слой «Stabilization & Gyro» сама"
        );

        // Слой выбран, а сетка нет: слой включён, подробность осталась сводкой.
        let mut layer_only = DebugSettings::default();
        layer_only.layers = layer_only.layers.with_layer(DebugLayer::Stabilization, LayerSwitch::On);
        let desired = desired_from(layer_only);
        assert!(desired.layers.contains(JournalLayer::Stabilization));
        assert_eq!(desired.warp_grid, WarpGridDetail::SummaryOnly);
    }

    #[test]
    fn the_denoise_settings_layer_is_the_denoise_journal_layer_and_the_grid_32_reaches_the_journal() {
        assert_eq!(journal_layer_of(DebugLayer::Denoise), JournalLayer::Denoise);
        assert_eq!(debug_layer_of(JournalLayer::Denoise), DebugLayer::Denoise);
        let chosen = DebugLayerSelection::default().with_layer(DebugLayer::Denoise, LayerSwitch::On);
        assert_eq!(
            journal_layers_of(chosen),
            LayerSet::empty().with(JournalLayer::Denoise),
            "выбран один слой: соседние не включились"
        );
        let settings = DebugSettings {
            layers: chosen,
            summary_grid: SummaryGridSetting::try_from(32).expect("32 допустимо"),
            ..DebugSettings::default()
        };
        let desired = desired_from(settings);
        assert!(desired.layers.contains(JournalLayer::Denoise));
        assert_eq!(
            (desired.summary_grid.columns().get(), desired.summary_grid.rows().get()),
            (32, 32),
            "сетка 32×32 дошла до журнала, а не заменена умолчанием"
        );
    }

    #[test]
    fn the_stabilization_settings_layer_is_the_stabilization_journal_layer() {
        assert_eq!(journal_layer_of(DebugLayer::Stabilization), JournalLayer::Stabilization);
        let chosen = DebugLayerSelection::default().with_layer(DebugLayer::Stabilization, LayerSwitch::On);
        assert_eq!(
            journal_layers_of(chosen),
            LayerSet::empty().with(JournalLayer::Stabilization),
            "выбран один слой: соседние не включились"
        );
    }

    #[test]
    fn each_three_a_settings_layer_picks_exactly_its_own_journal_layer() {
        // «White Balance» в настройках — слой `white` в журнале (имена разные, слой один).
        for (settings_layer, journal_layer) in [
            (DebugLayer::Exposure, JournalLayer::Exposure),
            (DebugLayer::WhiteBalance, JournalLayer::White),
            (DebugLayer::Focus, JournalLayer::Focus),
        ] {
            assert_eq!(journal_layer_of(settings_layer), journal_layer);
            assert_eq!(debug_layer_of(journal_layer), settings_layer);
            let chosen = DebugLayerSelection::default().with_layer(settings_layer, LayerSwitch::On);
            assert_eq!(
                journal_layers_of(chosen),
                LayerSet::empty().with(journal_layer),
                "выбран один слой {settings_layer:?}: соседние не включились"
            );
            let settings = DebugSettings {
                layers: chosen,
                ..DebugSettings::default()
            };
            assert!(desired_from(settings).layers.contains(journal_layer));
        }
    }
}
