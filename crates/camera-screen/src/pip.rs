//! Состояние плавающего окошка `Dual-Cam` PiP на экране камеры (сессия 09).
//!
//! Хранит текущую и целевую геометрию окошка (`PipGeometry`), состояние активного
//! жеста (перетаскивание / щипок) и физику критически демпфированной пружины (`PipSpringState`)
//! для мягкой доводки к безопасным отступам кадра.

use shell_contract::clock::MonotonicNanos;
use ui_core::geometry::{Point, Rect};
use video_contract::{DualCamToggle, PipGeometry, PipSafeMargins, PipSpringState, compute_pip_rect};

use crate::effect::DualCamRenderIntent;

/// Запасной размер кадра (pt), если `ScreenLayout` ещё не построен в безголовых тестах редьюсера.
pub(crate) const FALLBACK_FRAME_WIDTH_PT: f32 = 390.0;
pub(crate) const FALLBACK_FRAME_HEIGHT_PT: f32 = 520.0;

/// Состояние плавающей карточки `Dual-Cam` PiP внутри [`crate::ScreenState`].
#[derive(Debug, Clone, PartialEq)]
pub struct DualCamPipState {
    pub(crate) enabled: bool,
    pub(crate) mirror_front_in_output: bool,
    pub(crate) current: PipGeometry,
    pub(crate) spring: PipSpringState,
    pub(crate) settling: bool,
    pub(crate) active_drag: bool,
    pub(crate) active_pinch: bool,
    pub(crate) pinch_base_scale: Option<f32>,
    pub(crate) last_tick: Option<MonotonicNanos>,
    /// Последнее значение геометрии из `SettingsSnapshot`, чтобы повторные снимки без правки PiP
    /// не сбрасывали живую позицию во время перетаскивания или после локального жеста.
    pub(crate) last_snapshot_pip: Option<PipGeometry>,
}

impl Default for DualCamPipState {
    fn default() -> Self {
        Self::new()
    }
}

impl DualCamPipState {
    /// Создаёт состояние с умолчанием iOS (`Card3x4`, правый верх, масштаб 30%, выключен).
    pub fn new() -> Self {
        let initial = PipGeometry::default();
        Self {
            enabled: false,
            mirror_front_in_output: false,
            current: initial,
            spring: PipSpringState::new(initial),
            settling: false,
            active_drag: false,
            active_pinch: false,
            pinch_base_scale: None,
            last_tick: None,
            last_snapshot_pip: None,
        }
    }

    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    /// Положение тумблера `Dual-Cam` после нажатия кнопки-переключателя (верхняя панель, значок ряда).
    pub const fn toggle_after_tap(&self) -> DualCamToggle {
        if self.enabled {
            DualCamToggle::Off
        } else {
            DualCamToggle::On
        }
    }

    pub const fn geometry(&self) -> PipGeometry {
        self.current
    }

    pub const fn target_geometry(&self) -> PipGeometry {
        self.spring.target()
    }

    pub const fn mirror_front_in_output(&self) -> bool {
        self.mirror_front_in_output
    }

    pub const fn is_settling(&self) -> bool {
        self.settling
    }

    pub const fn is_interacting(&self) -> bool {
        self.active_drag || self.active_pinch
    }

    /// Команда рендеру для текущего состояния `Dual-Cam`.
    pub const fn render_intent(&self) -> DualCamRenderIntent {
        DualCamRenderIntent {
            enabled: self.enabled,
            pip: self.current,
            mirror_front_in_output: self.mirror_front_in_output,
        }
    }

    /// Прямоугольник карточки PiP (pt) внутри видимого кадра видоискателя `frame_rect`.
    /// Возвращает `None`, если `Dual-Cam` выключен или кадр вырожден.
    pub fn rect_in_frame(&self, frame_rect: Rect) -> Option<Rect> {
        if !self.enabled || frame_rect.size.width <= 0.0 || frame_rect.size.height <= 0.0 {
            return None;
        }
        let norm = compute_pip_rect(
            &self.current,
            frame_rect.size.width as f32,
            frame_rect.size.height as f32,
            PipSafeMargins::default(),
        );
        Some(Rect::from_xywh(
            frame_rect.origin.x + f64::from(norm.left) * frame_rect.size.width,
            frame_rect.origin.y + f64::from(norm.top) * frame_rect.size.height,
            f64::from(norm.width) * frame_rect.size.width,
            f64::from(norm.height) * frame_rect.size.height,
        ))
    }

    /// Попадает ли точка поверхности `point` (pt) внутрь видимой карточки PiP.
    pub fn contains_frame_point(&self, frame_rect: Rect, point: Point) -> bool {
        self.rect_in_frame(frame_rect)
            .is_some_and(|rect| point_in_rect(rect, point))
    }
}

/// Проверка попадания точки в прямоугольник с включением границ.
pub(crate) fn point_in_rect(rect: Rect, point: Point) -> bool {
    point.x >= rect.origin.x
        && point.x <= rect.origin.x + rect.size.width
        && point.y >= rect.origin.y
        && point.y <= rect.origin.y + rect.size.height
}
