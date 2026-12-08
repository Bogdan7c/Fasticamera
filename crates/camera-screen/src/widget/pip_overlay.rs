//! Прозрачный оверлей жестов карточки `Dual-Cam` PiP в сцене `Stage` (сессия 09).
//!
//! Узел располагается ровно по вычисленному [`ScreenState::pip_rect_in_surface`] поверх видоискателя
//! и под элементами управления (`PHOTO`): ловит перетаскивание во все стороны, щипок (`18%..45%`) и
//! двойной тап (свап камер), а одиночный тап поглощает `PipTapGuard`, не проваливая его в тап-фокус.

use ui_core::gesture::{GestureData, GestureEvent, GestureState, RecognizerSpec};
use ui_core::gesture::{LongPressSpec, PanDirection, PanSpec, PinchSpec, TapCount, TapSpec};
use ui_core::id::NodeId;

use super::error::WidgetError;
use super::intent::ScreenGesture;
use super::kit::SceneKit;
use super::{Ctx, Outputs};
use crate::action::ScreenAction;
use ui_core::geometry::{Rect, Vector};

pub(crate) struct PipTouchWidget {
    node: NodeId,
    placed: Option<Rect>,
    shown: bool,
    interactive: bool,
    last_pan_translation: Vector,
}

impl PipTouchWidget {
    /// Создаёт узел и распознаватели жестов PiP (сначала скрыт до включения `Dual-Cam`).
    pub(crate) fn build(kit: &mut SceneKit, ctx: &Ctx<'_>, parent: NodeId) -> Result<Self, WidgetError> {
        let initial = Rect::from_xywh(0.0, 0.0, 1.0, 1.0);
        let node = kit.add_node(parent, "dual_cam_pip_overlay", initial, ctx.geometry.screen())?;

        // Порядок: двойной тап побеждает/не конфликтует с одиночным, щипок разрешён одновременно с любым 1-пальцевым.
        let double_tap = kit.add_recognizer(
            node,
            RecognizerSpec::Tap(TapSpec {
                taps: TapCount::Double,
                ..TapSpec::default()
            }),
            ScreenGesture::PipDoubleTap,
        )?;
        let tap_guard = kit.add_recognizer(
            node,
            RecognizerSpec::Tap(TapSpec::default()),
            ScreenGesture::PipTapGuard,
        )?;
        let drag = kit.add_recognizer(
            node,
            RecognizerSpec::Pan(PanSpec {
                direction: PanDirection::Any,
                ..PanSpec::default()
            }),
            ScreenGesture::PipDrag,
        )?;
        // Долгий тап не должен проваливаться в AE/AF Lock фона.
        let long_press_guard = kit.add_recognizer(
            node,
            RecognizerSpec::LongPress(LongPressSpec::default()),
            ScreenGesture::PipTapGuard,
        )?;
        let pinch = kit.add_recognizer(
            node,
            RecognizerSpec::Pinch(PinchSpec::default()),
            ScreenGesture::PipPinch,
        )?;
        for single in [double_tap, tap_guard, drag, long_press_guard] {
            kit.scene_mut()
                .allow_simultaneous(pinch, single)
                .map_err(|error| WidgetError::Inconsistent(format!("щипок PiP и однопальцевый жест: {error}")))?;
        }
        // Одиночный страж обязан ждать провала двойного тапа, иначе убьёт его на первом касании.
        kit.scene_mut()
            .require_to_fail(tap_guard, double_tap)
            .map_err(|error| WidgetError::Inconsistent(format!("ожидание двойного тапа PiP: {error}")))?;
        kit.set_shown(node, false)?;
        kit.set_interactive(node, false)?;
        Ok(Self {
            node,
            placed: None,
            shown: false,
            interactive: false,
            last_pan_translation: Vector::ZERO,
        })
    }

    /// Синхронизирует прямоугольник узла и его активность с текущим `DualCamPipState`.
    pub(crate) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        let calibrating = ctx.state.mode_behaviour().has_calibration_surface();
        let rect = (!calibrating).then(|| ctx.state.pip_rect_in_surface()).flatten();
        let should_show = rect.is_some();
        let should_interact = should_show && !ctx.state.is_any_panel_open();

        if let Some(target_rect) = rect
            && self.placed != Some(target_rect)
        {
            kit.move_node(self.node, target_rect, ctx.geometry.screen())?;
            self.placed = Some(target_rect);
        }
        if self.shown != should_show {
            kit.set_shown(self.node, should_show)?;
            self.shown = should_show;
        }
        if self.interactive != should_interact {
            kit.set_interactive(self.node, should_interact)?;
            self.interactive = should_interact;
        }
        Ok(())
    }

    /// Переводит события жестов узла PiP в `ScreenAction`.
    pub(crate) fn handle_gesture(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        match event.intent {
            ScreenGesture::PipTapGuard => Ok(true),
            ScreenGesture::PipDoubleTap => {
                if let (GestureState::Ended, GestureData::Tap { position, .. }) = (event.state, event.data) {
                    out.actions.push(ScreenAction::PipDoubleTapped {
                        point: position,
                        at: event.time,
                    });
                }
                Ok(true)
            }
            ScreenGesture::PipDrag => {
                self.handle_drag(event, out);
                Ok(true)
            }
            ScreenGesture::PipPinch => {
                Self::handle_pinch(event, out);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn handle_drag(&mut self, event: &GestureEvent<ScreenGesture>, out: &mut Outputs) {
        let at = event.time;
        match (event.state, event.data) {
            (
                GestureState::Began,
                GestureData::Pan {
                    position, translation, ..
                },
            ) => {
                self.last_pan_translation = translation.from_recognition;
                out.actions.push(ScreenAction::PipDragBegan { point: position, at });
                let dx = translation.from_recognition.dx as f32;
                let dy = translation.from_recognition.dy as f32;
                if dx != 0.0 || dy != 0.0 {
                    out.actions.push(ScreenAction::PipDragged {
                        delta_x_pt: dx,
                        delta_y_pt: dy,
                        at,
                    });
                }
            }
            (GestureState::Changed, GestureData::Pan { translation, .. }) => {
                let delta_x_pt = (translation.from_recognition.dx - self.last_pan_translation.dx) as f32;
                let delta_y_pt = (translation.from_recognition.dy - self.last_pan_translation.dy) as f32;
                self.last_pan_translation = translation.from_recognition;
                if delta_x_pt != 0.0 || delta_y_pt != 0.0 {
                    out.actions.push(ScreenAction::PipDragged {
                        delta_x_pt,
                        delta_y_pt,
                        at,
                    });
                }
            }
            (GestureState::Ended | GestureState::Cancelled, _) => {
                self.last_pan_translation = Vector::ZERO;
                out.actions.push(ScreenAction::PipDragEnded { at });
            }
            _ => {}
        }
    }

    fn handle_pinch(event: &GestureEvent<ScreenGesture>, out: &mut Outputs) {
        let at = event.time;
        let scale = match event.data {
            GestureData::Pinch { scale, .. } => Some(scale),
            _ => None,
        };
        match (event.state, scale) {
            (GestureState::Began, Some(scale)) => {
                out.actions.push(ScreenAction::PipPinchBegan { at });
                out.actions.push(ScreenAction::PipPinchChanged { scale, at });
            }
            (GestureState::Changed, Some(scale)) => {
                out.actions.push(ScreenAction::PipPinchChanged { scale, at });
            }
            (GestureState::Ended, scale) => {
                if let Some(scale) = scale {
                    out.actions.push(ScreenAction::PipPinchChanged { scale, at });
                }
                out.actions.push(ScreenAction::PipPinchEnded { at });
            }
            (GestureState::Cancelled, _) => out.actions.push(ScreenAction::PipPinchEnded { at }),
            _ => {}
        }
    }
}
