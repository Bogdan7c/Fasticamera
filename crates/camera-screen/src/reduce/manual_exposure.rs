//! Редьюсер ручной выдержки и ISO (сессия 08e): капля/капсула, карточка «Выдержка + ISO»,
//! переходы `AUTO / S / ISO / M` и мгновенный сброс долгим нажатием.

use camera_contract::control::{Control, ExposureTime, Iso, ManualExposureAdjustment};
use shell_contract::haptics::HapticPattern;

use super::Ctx;
use super::menu::open_card_from_strip;
use crate::effect::{Effect, ScreenCameraIntent};
use crate::mode_behaviour::ShutterRole;
use crate::outcome::{ActionOutcome, Rejection};
use crate::state::PanelState;
use crate::tools::ToolId;
use crate::video::ShutterPreset;

/// Открыта ли карточка «Выдержка + ISO» в текущем режиме (`PHOTO` или `CALIBRATE`).
fn card_is_open(ctx: &Ctx<'_>) -> bool {
    ctx.state.is_manual_exposure_card_open()
}

/// Действия ползунков и кнопок `Auto` допустимы только при открытой карточке.
fn require_open_card(ctx: &Ctx<'_>) -> Result<(), ActionOutcome> {
    if card_is_open(ctx) {
        Ok(())
    } else {
        Err(ActionOutcome::Rejected(Rejection::OptionNotInSubmenu))
    }
}

/// Тап по капле выдержки (в `PHOTO`) или по капсуле выдержки (в `CALIBRATE`).
pub(super) fn on_button_tapped(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if ctx.state.mode_behaviour().has_calibration_surface() {
        return super::calibration::toggle_manual_exposure_card(ctx);
    }
    if ctx.state.panel == PanelState::ControlsMenu {
        return ActionOutcome::Rejected(Rejection::PanelBlocksAction);
    }
    open_card_from_strip(ctx, PanelState::Submenu(ToolId::ManualExposure));
    ActionOutcome::Applied
}

/// Долгое нажатие на каплю или капсулу выдержки: мгновенный сброс обеих осей в `AUTO`.
/// Карточка при этом не открывается и не закрывается.
pub(super) fn on_button_long_pressed(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if ctx.state.panel == PanelState::ControlsMenu {
        return ActionOutcome::Rejected(Rejection::PanelBlocksAction);
    }
    if ctx.state.mode_behaviour().has_calibration_surface()
        && ctx.state.calibration.card() != crate::calibration::SectionCard::Closed
    {
        return ActionOutcome::Rejected(Rejection::PanelBlocksAction);
    }
    ctx.state.video.shutter_preset_180_locked = false;
    ctx.emit(Effect::Camera(ScreenCameraIntent::AdjustExposure(
        ManualExposureAdjustment::ResetToAuto,
    )));
    ctx.emit(Effect::Haptic(HapticPattern::MediumImpact));
    ActionOutcome::Applied
}

/// Пальцем сдвинули шкалу выдержки: переводим ось выдержки в ручную (в пределах активной камеры),
/// вторая ось остаётся прежней у движка. Пока камера не сообщила диапазоны (`Unavailable`), ручная правка
/// отвергается честно, не придумывая пределы.
pub(super) fn on_shutter_dragged(ctx: &mut Ctx<'_>, requested: ExposureTime) -> ActionOutcome {
    if let Err(rejected) = require_open_card(ctx) {
        return rejected;
    }
    let Some(ranges) = ctx.state.facts.manual_exposure.supported_ranges() else {
        return ActionOutcome::Rejected(Rejection::ExposureUnsupported);
    };
    ctx.state.video.shutter_preset_180_locked = false;
    let clamped = ranges.clamp_shutter(requested);
    ctx.emit(Effect::Camera(ScreenCameraIntent::AdjustExposure(
        ManualExposureAdjustment::Shutter {
            value: Control::Manual(clamped),
        },
    )));
    ActionOutcome::Applied
}

/// Выбор быстрого чипа выдержки под текущий FPS в режиме `VIDEO` (`VD14`, решение `A3`).
pub(super) fn on_preset_selected(ctx: &mut Ctx<'_>, preset: ShutterPreset) -> ActionOutcome {
    if let Err(rejected) = require_open_card(ctx) {
        return rejected;
    }
    if ctx.state.mode_behaviour().shutter_role != ShutterRole::Video && !ctx.state.shutter.is_video_active() {
        return ActionOutcome::Rejected(Rejection::NotAvailableInMode);
    }
    let Some(ranges) = ctx.state.facts.manual_exposure.supported_ranges() else {
        return ActionOutcome::Rejected(Rejection::ExposureUnsupported);
    };
    ctx.state.video.shutter_preset_180_locked = preset.is_180_degree;
    let clamped = ranges.clamp_shutter(preset.exposure);
    ctx.emit(Effect::Camera(ScreenCameraIntent::AdjustExposure(
        ManualExposureAdjustment::Shutter {
            value: Control::Manual(clamped),
        },
    )));
    ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
    ActionOutcome::Applied
}

/// Пальцем сдвинули шкалу ISO: переводим ось ISO в ручную (в пределах активной камеры),
/// ось выдержки остаётся у движка.
pub(super) fn on_iso_dragged(ctx: &mut Ctx<'_>, requested: Iso) -> ActionOutcome {
    if let Err(rejected) = require_open_card(ctx) {
        return rejected;
    }
    let Some(ranges) = ctx.state.facts.manual_exposure.supported_ranges() else {
        return ActionOutcome::Rejected(Rejection::ExposureUnsupported);
    };
    let clamped = ranges.clamp_iso(requested);
    ctx.emit(Effect::Camera(ScreenCameraIntent::AdjustExposure(
        ManualExposureAdjustment::Iso {
            value: Control::Manual(clamped),
        },
    )));
    ActionOutcome::Applied
}

/// Кнопка `Auto` на шкале выдержки: возвращает только выдержку в автомат, не трогая ISO.
pub(super) fn on_shutter_auto_tapped(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if let Err(rejected) = require_open_card(ctx) {
        return rejected;
    }
    ctx.state.video.shutter_preset_180_locked = false;
    ctx.emit(Effect::Camera(ScreenCameraIntent::AdjustExposure(
        ManualExposureAdjustment::Shutter { value: Control::Auto },
    )));
    ActionOutcome::Applied
}

/// Кнопка `Auto` на шкале ISO: возвращает только ISO в автомат, не трогая выдержку.
pub(super) fn on_iso_auto_tapped(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if let Err(rejected) = require_open_card(ctx) {
        return rejected;
    }
    ctx.emit(Effect::Camera(ScreenCameraIntent::AdjustExposure(
        ManualExposureAdjustment::Iso { value: Control::Auto },
    )));
    ActionOutcome::Applied
}
