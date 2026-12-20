//! Затвор (K10): стеклянное кольцо и белый диск. Вид — по `ShutterState`; при открытом меню Controls затвор
//! растворяется под шторкой и **не нажимается** (решение 94). Пока открыта нижняя карточка, ряд затвора поднят
//! над ней: затвор виден и снимает на поднятом месте (решение 103).
//!
//! # Подъём
//! Видимость и подъём ведёт [`ShutterRowPose`] (`shutter_row.rs`): ту же позу, тем же кадром и той же пружиной
//! получает кнопка белого. Рамка трекера нажатия (`PressTracker`) хранится в абсолютных pt отдельно от сцены,
//! поэтому на каждом `sync` её надо переставлять вслед за сдвигом, иначе нажатие на поднятом месте не дойдёт до
//! `Activated`.

use ui_core::geometry::Rect;
use ui_core::gesture::{GestureEvent, LongPressSpec, PressSpec, RecognizerId, RecognizerSpec, TapSpec};
use ui_core::id::NodeId;
use ui_kit::button::PressOutcome;
use ui_kit::pan::PanUpdate;
use ui_kit::shutter::{ShutterButton, ShutterLook};
use ui_kit::view::shutter_items;

use super::error::{WidgetError, element};
use super::intent::{ButtonId, ScreenGesture};
use super::kit::SceneKit;
use super::layers::{DrawLayers, Layer, VisualIndex};
use super::shutter_row::ShutterRowPose;
use super::{Ctx, Outputs};
use crate::action::ScreenAction;
use crate::mode_behaviour::ShutterRole;
use crate::shutter::ShutterState;
use crate::video::QuickTakePhase;

/// Ниже этой прозрачности затвор в список не попадает (полностью ушёл под шторку).
const INVISIBLE_BELOW: f32 = 0.004;

pub(crate) struct ShutterWidget {
    node: NodeId,
    button: ShutterButton,
    /// Распознаватель QuickTake (живёт в режиме `PHOTO`, в `VIDEO` снимается).
    quicktake_recognizer: Option<RecognizerId>,
    /// Видимость и подъём: общие с кнопкой белого (`shutter_row.rs`).
    pose: ShutterRowPose,
    /// Рамка раскладки (без сдвига): от неё считается рамка трекера нажатия.
    base_frame: Rect,
}

impl ShutterWidget {
    pub(crate) fn build(kit: &mut SceneKit, ctx: &Ctx<'_>, parent: NodeId) -> Result<Self, WidgetError> {
        let frame: Rect = ctx.geometry.shutter();
        let node = kit.add_node(parent, "shutter", frame, ctx.geometry.screen())?;
        kit.add_recognizer(
            node,
            RecognizerSpec::Tap(TapSpec::default()),
            ScreenGesture::ButtonTapGuard(ButtonId::Shutter),
        )?;
        kit.add_recognizer(
            node,
            RecognizerSpec::Press(PressSpec::default()),
            ScreenGesture::Press(ButtonId::Shutter),
        )?;
        let quicktake_recognizer = if ctx.state.mode_behaviour().shutter_role == ShutterRole::Photo {
            Some(Self::attach_quicktake(kit, ctx, node)?)
        } else {
            None
        };
        let environment = ctx.environment(frame.size.height);
        let button = ShutterButton::new(frame, ShutterLook::Ready, &environment, ctx.now).map_err(element("затвор"))?;
        Ok(Self {
            node,
            button,
            quicktake_recognizer,
            pose: ShutterRowPose::default(),
            base_frame: frame,
        })
    }

    fn attach_quicktake(kit: &mut SceneKit, ctx: &Ctx<'_>, node: NodeId) -> Result<RecognizerId, WidgetError> {
        let video = &ctx.geometry.config().video;
        kit.add_recognizer(
            node,
            RecognizerSpec::LongPress(LongPressSpec {
                min_duration_ms: video.quicktake_hold_duration_ms,
                allowable_movement_pt: video.quicktake_allowable_movement_pt,
                ..LongPressSpec::default()
            }),
            ScreenGesture::ShutterQuickTake,
        )
    }

    pub(crate) fn handle_gesture(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        match event.intent {
            ScreenGesture::Press(ButtonId::Shutter) => {
                let outcome = self
                    .button
                    .handle_press(event.state, event.data, event.time)
                    .map_err(element("затвор"))?;
                if outcome == PressOutcome::Activated {
                    out.actions.push(ScreenAction::ShutterTapped { at: event.time });
                }
                Ok(true)
            }
            ScreenGesture::ShutterQuickTake => {
                let Some(update) = PanUpdate::from_long_press(event.state, event.data).map_err(element("QuickTake"))?
                else {
                    return Ok(true);
                };
                match update {
                    PanUpdate::Began { translation } => {
                        out.actions.push(ScreenAction::QuickTakeBegan { at: event.time });
                        let dx = translation.from_recognition.dx;
                        if dx > 0.0 {
                            out.actions.push(ScreenAction::QuickTakeDragged {
                                delta_x_pt: dx,
                                at: event.time,
                            });
                        }
                    }
                    PanUpdate::Changed { translation } => {
                        out.actions.push(ScreenAction::QuickTakeDragged {
                            delta_x_pt: translation.from_recognition.dx,
                            at: event.time,
                        });
                    }
                    PanUpdate::Ended { .. } => {
                        out.actions.push(ScreenAction::QuickTakeEnded { at: event.time });
                    }
                    PanUpdate::Cancelled => {
                        out.actions.push(ScreenAction::QuickTakeCancelled);
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn look_for(ctx: &Ctx<'_>) -> ShutterLook {
        // Камеры нет или она на паузе ради раздачи сцен: нажатие ничего не снимет, затвор выглядит недоступным.
        if ctx.state.is_camera_unavailable() || ctx.state.is_preview_paused_for_sharing() {
            return ShutterLook::Disabled;
        }
        if matches!(ctx.state.video().quicktake(), QuickTakePhase::HoldingTouch { .. }) {
            return ShutterLook::QuickTakeHolding;
        }
        match ctx.state.shutter() {
            ShutterState::Idle | ShutterState::Countdown { .. } => {
                if ctx.state.mode_behaviour().shutter_role == ShutterRole::Video {
                    ShutterLook::VideoReady
                } else {
                    ShutterLook::Ready
                }
            }
            ShutterState::Paused { .. } => ShutterLook::Paused,
            // Старт ждёт подтверждения рекордера: квадрат «Стоп» уже есть (морф начался), но приглушён, как на
            // паузе — запись ещё не идёт. Настоящий красный появится с подтверждением (`Accepted`).
            ShutterState::Recording { .. } | ShutterState::RecordingLocked { .. }
                if ctx.state.video().is_start_pending() =>
            {
                ShutterLook::Paused
            }
            ShutterState::Recording { .. } | ShutterState::RecordingLocked { .. } => ShutterLook::Recording,
            ShutterState::Capturing { .. } | ShutterState::CapturingLong { .. } | ShutterState::Burst { .. } => {
                ShutterLook::Busy
            }
        }
    }

    pub(crate) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        let want_quicktake =
            ctx.state.mode_behaviour().shutter_role == ShutterRole::Photo || ctx.state.video().quicktake().is_active();
        match (want_quicktake, self.quicktake_recognizer) {
            (true, None) => {
                self.quicktake_recognizer = Some(Self::attach_quicktake(kit, ctx, self.node)?);
            }
            (false, Some(id)) => {
                kit.remove_recognizer(id)?;
                self.quicktake_recognizer = None;
            }
            _ => {}
        }
        self.button
            .set_look(Self::look_for(ctx), ctx.now)
            .map_err(element("затвор"))?;
        let offset_pt = self.pose.sync(kit, ctx, self.node)?;
        self.button
            .set_frame(Rect::from_xywh(
                self.base_frame.min_x(),
                self.base_frame.min_y() + offset_pt,
                self.base_frame.size.width,
                self.base_frame.size.height,
            ))
            .map_err(element("затвор"))?;
        Ok(())
    }

    pub(crate) fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
    ) -> Result<(), WidgetError> {
        let Some(placement) = visuals.placement(self.node) else {
            return Ok(());
        };
        if placement.opacity < INVISIBLE_BELOW {
            return Ok(());
        }
        let snapshot = self.button.snapshot(ctx.now);
        // Затвор без подложки (решение 300): кольцо и диск — содержимое, стекла под ними нет. Кольцо при
        // нажатии растёт на прирост кнопок — как раньше росло стеклянное кольцо.
        let items = shutter_items(
            &placement,
            &snapshot,
            &ctx.tokens.glass.button.press,
            ctx.px,
            &ctx.tokens.shutter,
            &ctx.tokens.colors,
        )?;
        layers.extend(Layer::Content, items);
        Ok(())
    }
}
