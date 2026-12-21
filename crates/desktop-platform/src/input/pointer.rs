//! Мышь как палец (FR116).
//!
//! * левая кнопка — палец 0: нажатие, перетаскивание, удержание (само удержание ничего не шлёт:
//!   время долгого нажатия ведут кадры экрана, а касание просто остаётся нажатым);
//! * колесо — щипок двумя пальцами (указатели 1 и 2) симметрично вокруг курсора: вверх разводит, вниз
//!   сводит. У колеса нет «конца», поэтому щипок заканчивается по простою [`WHEEL_IDLE`] (метод
//!   [`PointerTranslator::on_frame`]);
//! * Ctrl + перетаскивание — медленный точный щипок вокруг точки нажатия: расстояние между пальцами
//!   меняется на столько же, на сколько курсор уходит по горизонтали;
//! * курсор ушёл из окна или потерян фокус посреди жеста — активным указателям `Cancelled`.
//!
//! Почему указатели щипка 1 и 2, а не 0 и 1: указатель 0 принадлежит кнопке мыши; так пара щипка
//! никогда не делит номер с пальцем кнопки, и распознаватель не может спутать жесты.
//!
//! Распознавателю щипка нужно изменение расстояния между пальцами не меньше 10 pt
//! (`ui-core::gesture::spec::PinchSpec`), 1 pt = ширина экрана / 440 px (≈ 2,45 px на экране 1080 px).

use std::time::Duration;

use shell_contract::clock::MonotonicNanos;
use shell_contract::surface::SurfaceSize;
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};

use crate::window_fit::{CursorMapping, CursorPlacement};

/// Палец левой кнопки мыши.
pub const PRIMARY_POINTER: PointerId = PointerId::new(0);
/// Левый палец щипка (колесо и Ctrl+перетаскивание).
pub const PINCH_LEFT_POINTER: PointerId = PointerId::new(1);
/// Правый палец щипка.
pub const PINCH_RIGHT_POINTER: PointerId = PointerId::new(2);

/// Простой колеса, после которого щипок считается законченным.
pub const WHEEL_IDLE: Duration = Duration::from_millis(150);
/// Начальный полуразвод пальцев щипка, px (≈ 49 pt). Должен быть ненулевым: распознавателю нужна
/// ненулевая начальная дистанция, а потом изменение не меньше порога.
pub const INITIAL_HALF_SEPARATION_PX: f32 = 120.0;
/// На сколько px меняется полуразвод за одну «строку» колеса: расстояние между пальцами меняется на
/// 40 px (≈ 16 pt) — один щелчок колеса уже превышает порог начала щипка в 10 pt.
pub const WHEEL_HALF_SEPARATION_PER_LINE_PX: f32 = 20.0;
/// На сколько px меняется полуразвод на каждый пиксель сдвига курсора при Ctrl+перетаскивании:
/// 0,5 — расстояние между пальцами меняется ровно на сдвиг курсора. Это «медленно и точно» рядом с
/// колесом (там 40 px расстояния за щелчок).
pub const CTRL_DRAG_HALF_SEPARATION_PER_CURSOR_PX: f32 = 0.5;
/// Нижняя граница полуразвода, px: пальцы не должны совпасть.
pub const MIN_HALF_SEPARATION_PX: f32 = 8.0;

/// Нажата или отпущена кнопка (мыши или Ctrl).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonState {
    Pressed,
    Released,
}

/// Событие мыши в нейтральном виде. Положение уже переведено в пиксели экрана телефона
/// ([`crate::screen_profile::PhoneScreenProfile::window_to_surface`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerInput {
    /// Курсор сдвинулся.
    Moved(CursorMapping),
    /// Левая кнопка.
    LeftButton(ButtonState),
    /// Колесо; `lines` > 0 — вверх (развести пальцы).
    Wheel { lines: f32 },
    /// Клавиша Ctrl.
    Ctrl(ButtonState),
    /// Курсор ушёл из окна.
    CursorLeft,
    /// Окно потеряло фокус (отпускание Ctrl мог «съесть» другой клиент, поэтому Ctrl сбрасывается).
    FocusLost,
}

/// Что сейчас делает мышь.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Gesture {
    Idle,
    /// Левая кнопка нажата: палец 0 идёт за курсором.
    Finger,
    /// Ctrl + перетаскивание: пальцы вокруг `anchor`.
    CtrlPinch {
        anchor: SurfacePoint,
        half_separation: f32,
    },
    /// Колесо: пальцы вокруг `anchor`, последняя прокрутка в `last_wheel`.
    WheelPinch {
        anchor: SurfacePoint,
        half_separation: f32,
        last_wheel: MonotonicNanos,
    },
}

/// Преобразователь «мышь → касания телефона».
#[derive(Debug)]
pub struct PointerTranslator {
    surface: SurfaceSize,
    cursor: SurfacePoint,
    placement: CursorPlacement,
    ctrl: ButtonState,
    gesture: Gesture,
}

impl PointerTranslator {
    /// `surface` — размер экрана телефона: пальцы щипка не выходят за его края.
    pub fn new(surface: SurfaceSize) -> Self {
        Self {
            surface,
            cursor: SurfacePoint { x_px: 0.0, y_px: 0.0 },
            // До первого движения курсор считается вне окна: касание без положения начинать нельзя.
            placement: CursorPlacement::Outside,
            ctrl: ButtonState::Released,
            gesture: Gesture::Idle,
        }
    }

    /// Идёт ли какой-нибудь жест.
    pub fn is_gesture_active(&self) -> bool {
        self.gesture != Gesture::Idle
    }

    /// Обрабатывает событие мыши в момент `now`; возвращает касания по порядку.
    pub fn handle(&mut self, input: PointerInput, now: MonotonicNanos) -> Vec<TouchSample> {
        match input {
            PointerInput::Ctrl(state) => {
                self.ctrl = state;
                Vec::new()
            }
            PointerInput::Moved(mapping) => {
                self.cursor = mapping.point;
                self.placement = mapping.placement;
                self.on_move(now)
            }
            PointerInput::LeftButton(ButtonState::Pressed) => self.on_press(now),
            PointerInput::LeftButton(ButtonState::Released) => self.on_release(now),
            PointerInput::Wheel { lines } => self.on_wheel(lines, now),
            PointerInput::CursorLeft => self.cancel_gesture(now),
            PointerInput::FocusLost => {
                self.ctrl = ButtonState::Released;
                self.cancel_gesture(now)
            }
        }
    }

    /// Вызывается на каждом кадре: заканчивает щипок колеса по простою.
    pub fn on_frame(&mut self, now: MonotonicNanos) -> Vec<TouchSample> {
        if let Gesture::WheelPinch {
            anchor,
            half_separation,
            last_wheel,
        } = self.gesture
        {
            let idle_nanos = i64::try_from(WHEEL_IDLE.as_nanos()).unwrap_or(i64::MAX);
            if now.as_nanos().saturating_sub(last_wheel.as_nanos()) >= idle_nanos {
                self.gesture = Gesture::Idle;
                return self.pinch_pair(TouchPhase::Ended, anchor, half_separation, now);
            }
        }
        Vec::new()
    }

    fn on_press(&mut self, now: MonotonicNanos) -> Vec<TouchSample> {
        let mut touches = Vec::new();
        match self.gesture {
            // Нажатие посреди щипка колеса: колесо заканчивается, новый жест начинается с нуля.
            Gesture::WheelPinch {
                anchor,
                half_separation,
                ..
            } => {
                touches.extend(self.pinch_pair(TouchPhase::Ended, anchor, half_separation, now));
                self.gesture = Gesture::Idle;
            }
            // Повторное нажатие при идущем жесте — дубль события окна.
            Gesture::Finger | Gesture::CtrlPinch { .. } => return touches,
            Gesture::Idle => {}
        }
        // Касание можно начать только на экране: клик мимо окна жестом не становится.
        if self.placement == CursorPlacement::Outside {
            return touches;
        }
        if self.ctrl == ButtonState::Pressed {
            self.gesture = Gesture::CtrlPinch {
                anchor: self.cursor,
                half_separation: INITIAL_HALF_SEPARATION_PX,
            };
            touches.extend(self.pinch_pair(TouchPhase::Began, self.cursor, INITIAL_HALF_SEPARATION_PX, now));
        } else {
            self.gesture = Gesture::Finger;
            touches.push(touch(PRIMARY_POINTER, TouchPhase::Began, self.cursor, now));
        }
        touches
    }

    fn on_move(&mut self, now: MonotonicNanos) -> Vec<TouchSample> {
        match self.gesture {
            Gesture::Finger => vec![touch(PRIMARY_POINTER, TouchPhase::Moved, self.cursor, now)],
            Gesture::CtrlPinch { anchor, .. } => {
                let cursor_shift = self.cursor.x_px - anchor.x_px;
                let half_separation = self.clamp_half_separation(
                    INITIAL_HALF_SEPARATION_PX + cursor_shift * CTRL_DRAG_HALF_SEPARATION_PER_CURSOR_PX,
                );
                self.gesture = Gesture::CtrlPinch {
                    anchor,
                    half_separation,
                };
                self.pinch_pair(TouchPhase::Moved, anchor, half_separation, now)
            }
            // Курсор во время щипка колеса или без жеста ничего не двигает.
            Gesture::WheelPinch { .. } | Gesture::Idle => Vec::new(),
        }
    }

    fn on_release(&mut self, now: MonotonicNanos) -> Vec<TouchSample> {
        match self.gesture {
            Gesture::Finger => {
                self.gesture = Gesture::Idle;
                vec![touch(PRIMARY_POINTER, TouchPhase::Ended, self.cursor, now)]
            }
            Gesture::CtrlPinch {
                anchor,
                half_separation,
            } => {
                self.gesture = Gesture::Idle;
                self.pinch_pair(TouchPhase::Ended, anchor, half_separation, now)
            }
            // Отпускание кнопки не относится к колесу; без жеста — это отпускание отвергнутого нажатия.
            Gesture::WheelPinch { .. } | Gesture::Idle => Vec::new(),
        }
    }

    fn on_wheel(&mut self, lines: f32, now: MonotonicNanos) -> Vec<TouchSample> {
        if !lines.is_finite() || lines == 0.0 {
            return Vec::new();
        }
        let delta = lines * WHEEL_HALF_SEPARATION_PER_LINE_PX;
        match self.gesture {
            Gesture::Idle => {
                if self.placement == CursorPlacement::Outside {
                    return Vec::new();
                }
                let anchor = self.cursor;
                let mut touches = self.pinch_pair(TouchPhase::Began, anchor, INITIAL_HALF_SEPARATION_PX, now);
                // Первая прокрутка сразу двигает пальцы, иначе щипок «начался, но ничего не изменил».
                let half_separation = self.clamp_half_separation(INITIAL_HALF_SEPARATION_PX + delta);
                self.gesture = Gesture::WheelPinch {
                    anchor,
                    half_separation,
                    last_wheel: now,
                };
                touches.extend(self.pinch_pair(TouchPhase::Moved, anchor, half_separation, now));
                touches
            }
            Gesture::WheelPinch {
                anchor,
                half_separation: previous,
                ..
            } => {
                let half_separation = self.clamp_half_separation(previous + delta);
                self.gesture = Gesture::WheelPinch {
                    anchor,
                    half_separation,
                    // Прокрутка продлевает жест, даже если пальцы упёрлись в границу.
                    last_wheel: now,
                };
                if half_separation == previous {
                    Vec::new()
                } else {
                    self.pinch_pair(TouchPhase::Moved, anchor, half_separation, now)
                }
            }
            // Идёт перетаскивание: колесо в это время ничего не делает.
            Gesture::Finger | Gesture::CtrlPinch { .. } => Vec::new(),
        }
    }

    /// Курсор ушёл или фокус потерян: активные указатели получают `Cancelled`, жест сброшен.
    fn cancel_gesture(&mut self, now: MonotonicNanos) -> Vec<TouchSample> {
        let cancelled = match self.gesture {
            Gesture::Idle => Vec::new(),
            Gesture::Finger => vec![touch(PRIMARY_POINTER, TouchPhase::Cancelled, self.cursor, now)],
            Gesture::CtrlPinch {
                anchor,
                half_separation,
            }
            | Gesture::WheelPinch {
                anchor,
                half_separation,
                ..
            } => self.pinch_pair(TouchPhase::Cancelled, anchor, half_separation, now),
        };
        self.gesture = Gesture::Idle;
        cancelled
    }

    /// Полуразвод в пределах `[MIN, половина ширины экрана]`: дальше пальцы упёрлись бы в края.
    fn clamp_half_separation(&self, value: f32) -> f32 {
        let maximum = (self.surface.width_px as f32 / 2.0).max(MIN_HALF_SEPARATION_PX);
        value.clamp(MIN_HALF_SEPARATION_PX, maximum)
    }

    /// Два пальца симметрично от `anchor` по горизонтали (левый — указатель 1, правый — 2),
    /// каждый зажат в пределах экрана телефона.
    fn pinch_pair(
        &self,
        phase: TouchPhase,
        anchor: SurfacePoint,
        half_separation: f32,
        time: MonotonicNanos,
    ) -> Vec<TouchSample> {
        let on_screen = |x_px: f32| SurfacePoint {
            x_px: x_px.clamp(0.0, self.surface.width_px.saturating_sub(1) as f32),
            y_px: anchor.y_px,
        };
        vec![
            touch(
                PINCH_LEFT_POINTER,
                phase,
                on_screen(anchor.x_px - half_separation),
                time,
            ),
            touch(
                PINCH_RIGHT_POINTER,
                phase,
                on_screen(anchor.x_px + half_separation),
                time,
            ),
        ]
    }
}

fn touch(pointer: PointerId, phase: TouchPhase, position: SurfacePoint, time: MonotonicNanos) -> TouchSample {
    TouchSample {
        pointer,
        phase,
        position,
        time,
    }
}

#[cfg(test)]
#[path = "pointer_tests.rs"]
mod tests;
