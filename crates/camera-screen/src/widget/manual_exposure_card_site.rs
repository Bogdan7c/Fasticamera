//! Дом карточки «Выдержка + ISO» (сессия 08e): единая карточка для `PHOTO` и раздела калибровки.
//!
//! Зеркалит [`super::white_card_site::WhiteCardSite`], разводя геометрию, номера кнопок и оси
//! свайпов/ползунков между поверхностью `PHOTO` и повёрнутым корнем `CALIBRATE`.

use std::sync::Arc;

use ui_core::gesture::{GestureData, PanDirection};
use ui_core::id::NodeId;
use ui_draw::transform::Affine2;
use ui_kit::pan::PanUpdate;

use super::calibration::space::{EyeAxis, SectionSpace};
use super::error::WidgetError;
use super::geometry::ScreenGeometry;
use super::intent::{ButtonId, ScreenGesture};
use super::kit::SceneKit;
use crate::calibration::SectionCard;
use crate::state::{PanelState, ScreenState};
use crate::tools::ToolId;

/// Кнопки внутри карточки «Выдержка + ISO», не зависящие от дома.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManualExposureCardButton {
    Close,
    ShutterAuto,
    IsoAuto,
}

#[derive(Debug, Clone)]
enum Home {
    Photo,
    Section(Arc<SectionSpace>),
}

/// Дом карточки «Выдержка + ISO».
#[derive(Debug, Clone)]
pub(crate) struct ManualExposureCardSite {
    geometry: Arc<ScreenGeometry>,
    home: Home,
}

impl ManualExposureCardSite {
    pub(crate) fn photo(geometry: &ScreenGeometry) -> Self {
        Self {
            geometry: Arc::new(geometry.clone()),
            home: Home::Photo,
        }
    }

    pub(crate) fn section(eye: &ScreenGeometry, space: &SectionSpace) -> Self {
        Self {
            geometry: Arc::new(eye.clone()),
            home: Home::Section(Arc::new(*space)),
        }
    }

    pub(crate) fn geometry(&self) -> &ScreenGeometry {
        &self.geometry
    }

    pub(crate) fn is_open(&self, state: &ScreenState) -> bool {
        match &self.home {
            Home::Photo => state.panel() == PanelState::Submenu(ToolId::ManualExposure),
            Home::Section(_) => state.calibration().card() == SectionCard::ManualExposure,
        }
    }

    /// Показывать ли в этой карточке ряд из 4 быстрых пресетов выдержки под FPS (`A3`).
    pub(crate) fn variant_for(
        &self,
        state: &ScreenState,
    ) -> super::manual_exposure_geometry::ManualExposureCardVariant {
        match &self.home {
            Home::Photo
                if state.mode_behaviour().shutter_role == crate::mode_behaviour::ShutterRole::Video
                    || state.shutter().is_video_active() =>
            {
                super::manual_exposure_geometry::ManualExposureCardVariant::VideoWithPresets
            }
            Home::Photo | Home::Section(_) => super::manual_exposure_geometry::ManualExposureCardVariant::Photo,
        }
    }

    pub(crate) fn button_id(&self, button: ManualExposureCardButton) -> ButtonId {
        match &self.home {
            Home::Section(_) => ButtonId::SectionManualExposure(button),
            Home::Photo => match button {
                ManualExposureCardButton::Close => ButtonId::ManualExposureClose,
                ManualExposureCardButton::ShutterAuto => ButtonId::ManualExposureShutterAuto,
                ManualExposureCardButton::IsoAuto => ButtonId::ManualExposureIsoAuto,
            },
        }
    }

    pub(crate) fn button_of(&self, id: ButtonId) -> Option<ManualExposureCardButton> {
        match (&self.home, id) {
            (Home::Section(_), ButtonId::SectionManualExposure(button)) => Some(button),
            (Home::Section(_), _) => None,
            (Home::Photo, ButtonId::ManualExposureClose) => Some(ManualExposureCardButton::Close),
            (Home::Photo, ButtonId::ManualExposureShutterAuto) => Some(ManualExposureCardButton::ShutterAuto),
            (Home::Photo, ButtonId::ManualExposureIsoAuto) => Some(ManualExposureCardButton::IsoAuto),
            (Home::Photo, _) => None,
        }
    }

    pub(crate) fn shutter_ruler_pan(&self) -> (PanDirection, ScreenGesture) {
        match &self.home {
            Home::Photo => (PanDirection::Horizontal, ScreenGesture::ManualShutterRulerPan),
            Home::Section(space) => (
                space.pan_direction(EyeAxis::Horizontal),
                ScreenGesture::SectionManualShutterRulerPan,
            ),
        }
    }

    pub(crate) fn iso_ruler_pan(&self) -> (PanDirection, ScreenGesture) {
        match &self.home {
            Home::Photo => (PanDirection::Horizontal, ScreenGesture::ManualIsoRulerPan),
            Home::Section(space) => (
                space.pan_direction(EyeAxis::Horizontal),
                ScreenGesture::SectionManualIsoRulerPan,
            ),
        }
    }

    pub(crate) fn close_pan(&self) -> (PanDirection, ScreenGesture) {
        match &self.home {
            Home::Photo => (PanDirection::Down, ScreenGesture::DrawerClosePan),
            Home::Section(space) => (
                space.pan_direction(EyeAxis::Vertical),
                ScreenGesture::CalibrationMenuClosePan,
            ),
        }
    }

    pub(crate) fn scale_pan(&self, update: PanUpdate) -> PanUpdate {
        match &self.home {
            Home::Photo => update,
            Home::Section(space) => space.eye_pan(update),
        }
    }

    pub(crate) fn press_data(&self, kit: &SceneKit, node: NodeId, data: GestureData) -> GestureData {
        match &self.home {
            Home::Photo => data,
            Home::Section(_) => kit.gesture_data_in_node(node, data),
        }
    }

    pub(crate) fn icon_node(
        &self,
        kit: &mut SceneKit,
        host: NodeId,
        label: &'static str,
    ) -> Result<NodeId, WidgetError> {
        match &self.home {
            Home::Photo => kit.add_rotating_content(host, label),
            Home::Section(_) => kit.add_fixed_content(host, label),
        }
    }

    pub(crate) fn icon_turn(&self) -> super::side_button::IconTurn {
        match &self.home {
            Home::Photo => super::side_button::IconTurn::FollowsPhone,
            Home::Section(_) => super::side_button::IconTurn::Fixed,
        }
    }

    pub(crate) fn offset_placed(&self, placed: Affine2, offset: Affine2) -> Affine2 {
        match &self.home {
            Home::Photo => placed.then(offset),
            Home::Section(_) => offset.then(placed),
        }
    }
}
