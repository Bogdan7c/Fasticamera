//! Публичный список целей касаний ручной выдержки и ISO (сессия 08e) для стендов и тестов:
//! где нажимать кнопку-каплю у затвора в `PHOTO`, «×», кнопки `Auto` каждой оси и обе шкалы карточки.

use ui_core::geometry::{Point, Rect};

use super::CameraScreen;
use crate::state::{PanelState, ShutterVisibility};
use crate::tools::ToolId;
use crate::widget::geometry::ScreenGeometry;
use crate::widget::tool_card_content::open_card_tool;

/// Цели касаний ручной выдержки/ISO в `PHOTO`, pt экрана.
#[derive(Debug, Clone, PartialEq)]
pub struct ManualExposureTouchTargets {
    /// Зона касания кнопки-капли у затвора (с подъёмом, пока открыта карточка).
    pub button: Rect,
    /// Цели открытой карточки «Выдержка + ISO»; `None`, если карточка сейчас закрыта.
    pub card: Option<ManualExposureCardTargets>,
}

/// Цели открытой карточки «Выдержка + ISO».
#[derive(Debug, Clone, PartialEq)]
pub struct ManualExposureCardTargets {
    /// Центр кнопки закрытия «×».
    pub close: Point,
    /// Центр кнопки `Auto` выдержки.
    pub shutter_auto: Point,
    /// Центр кнопки `Auto` ISO.
    pub iso_auto: Point,
    /// Зона касания шкалы выдержки.
    pub shutter_ruler: Rect,
    /// Зона касания шкалы ISO.
    pub iso_ruler: Rect,
}

impl CameraScreen {
    /// Цели касаний ручной выдержки и ISO в `PHOTO`; `None` — размер surface ещё не приходил.
    pub fn manual_exposure_touch_targets(&self) -> Option<ManualExposureTouchTargets> {
        let layout = self.state.layout()?;
        let geometry = ScreenGeometry::new(layout, &self.config.widgets, &self.config.zoom, &self.tokens);
        let button = {
            let rest = geometry.manual_exposure_button(self.state.settings_view().white_button_side());
            let raise_pt = match self.state.shutter_visibility() {
                ShutterVisibility::RaisedAboveCard => geometry.raised_shutter_offset_pt(open_card_tool(&self.state)),
                ShutterVisibility::Visible | ShutterVisibility::HiddenUnderDrawer => 0.0,
            };
            Rect::from_xywh(rest.min_x(), rest.min_y() - raise_pt, rest.size.width, rest.size.height)
        };
        let card_open = self.state.panel() == PanelState::Submenu(ToolId::ManualExposure);
        let card = card_open.then(|| ManualExposureCardTargets {
            close: geometry.manual_exposure_close_button().center(),
            shutter_auto: geometry.manual_exposure_shutter_auto_touch().center(),
            iso_auto: geometry.manual_exposure_iso_auto_touch().center(),
            shutter_ruler: geometry.manual_exposure_shutter_ruler(),
            iso_ruler: geometry.manual_exposure_iso_ruler(),
        });
        Some(ManualExposureTouchTargets { button, card })
    }
}
