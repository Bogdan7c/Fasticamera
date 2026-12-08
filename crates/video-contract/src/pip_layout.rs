//! Чистая геометрия и физика доводки плавающего окошка PiP в нормированных координатах `[0..1]`.
//!
//! Работает одинаково в портрете, альбоме и при любом разрешении видеокадра (`720p`/`1080p`/`4K`):
//! окошко можно свободно поставить в любую точку безопасной зоны, а при отпускании рядом с краем
//! (или за его пределами) оно мягко подтягивается к безопасному отступу на критически демпфированной пружине.

use crate::dual_cam::{MAX_PIP_SCALE, MIN_PIP_SCALE, NormalizedCoord, PipGeometry, PipScale};

/// Безопасные отступы от краёв активного кадра и зона мягкого притягивания к отступу.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PipSafeMargins {
    /// Минимальный отступ от левого и правого краёв кадра (доля ширины кадра).
    pub margin_x: f32,
    /// Минимальный отступ от верхнего и нижнего краёв кадра (доля высоты кадра).
    pub margin_y: f32,
    /// Порог близости к безопасному отступу, при отпускании внутри которого окошко доводится точно до отступа.
    pub edge_pull_band: f32,
}

impl Default for PipSafeMargins {
    fn default() -> Self {
        Self {
            margin_x: 0.04,
            margin_y: 0.04,
            edge_pull_band: 0.05,
        }
    }
}

/// Прямоугольник окошка PiP в нормированных координатах активного кадра `[0..1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PipRectNormalized {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl PipRectNormalized {
    /// Правая граница в координатах `[0..1]`.
    pub fn right(self) -> f32 {
        self.left + self.width
    }

    /// Нижняя граница в координатах `[0..1]`.
    pub fn bottom(self) -> f32 {
        self.top + self.height
    }

    /// Центр по X.
    pub fn center_x(self) -> f32 {
        self.left + self.width * 0.5
    }

    /// Центр по Y.
    pub fn center_y(self) -> f32 {
        self.top + self.height * 0.5
    }

    /// Попадает ли нормированная точка `(x, y)` внутрь прямоугольника PiP.
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right() && y >= self.top && y <= self.bottom()
    }
}

/// Вычисляет нормированный размер `(width, height)` окошка PiP, гарантируя попадание внутрь безопасной зоны.
fn normalized_size(pip: &PipGeometry, frame_width: f32, frame_height: f32, margins: PipSafeMargins) -> (f32, f32) {
    let safe_w = if frame_width.is_finite() && frame_width > 0.0 {
        frame_width
    } else {
        1.0
    };
    let safe_h = if frame_height.is_finite() && frame_height > 0.0 {
        frame_height
    } else {
        1.0
    };
    let max_w = (1.0 - 2.0 * margins.margin_x).clamp(0.05, 1.0);
    let max_h = (1.0 - 2.0 * margins.margin_y).clamp(0.05, 1.0);
    let mut width = pip
        .width_fraction
        .value()
        .clamp(MIN_PIP_SCALE, MAX_PIP_SCALE)
        .min(max_w);
    let frame_aspect = safe_w / safe_h;
    let pip_aspect = pip.aspect.width_over_height(safe_w, safe_h);
    let mut height = (width * frame_aspect / pip_aspect).max(0.01);
    if height > max_h {
        let ratio = max_h / height;
        height = max_h;
        width = (width * ratio).max(0.05);
    }
    (width, height)
}

/// Вычисляет итоговый прямоугольник PiP в нормированных координатах кадра с зажимом в безопасную зону.
pub fn compute_pip_rect(
    pip: &PipGeometry,
    frame_width: f32,
    frame_height: f32,
    margins: PipSafeMargins,
) -> PipRectNormalized {
    let (width, height) = normalized_size(pip, frame_width, frame_height, margins);
    let half_w = width * 0.5;
    let half_h = height * 0.5;
    let min_cx = (margins.margin_x + half_w).min(0.5);
    let max_cx = (1.0 - margins.margin_x - half_w).max(min_cx);
    let min_cy = (margins.margin_y + half_h).min(0.5);
    let max_cy = (1.0 - margins.margin_y - half_h).max(min_cy);
    let cx = pip.center_x.value().clamp(min_cx, max_cx);
    let cy = pip.center_y.value().clamp(min_cy, max_cy);
    PipRectNormalized {
        left: cx - half_w,
        top: cy - half_h,
        width,
        height,
    }
}

/// Зажимает координаты [`PipGeometry`] внутрь безопасной зоны без притягивания к краю.
pub fn clamp_pip_geometry(
    mut pip: PipGeometry,
    frame_width: f32,
    frame_height: f32,
    margins: PipSafeMargins,
) -> PipGeometry {
    let rect = compute_pip_rect(&pip, frame_width, frame_height, margins);
    pip.center_x = NormalizedCoord::try_new(rect.center_x().clamp(0.0, 1.0)).unwrap_or(NormalizedCoord::CENTER);
    pip.center_y = NormalizedCoord::try_new(rect.center_y().clamp(0.0, 1.0)).unwrap_or(NormalizedCoord::CENTER);
    pip
}

/// Вычисляет целевое положение PiP при отпускании пальца: свободная позиция в безопасной зоне,
/// с мягким притягиванием к безопасному отступу, если окошко отпущено рядом с краем или за ним.
pub fn settle_pip_on_release(
    mut pip: PipGeometry,
    frame_width: f32,
    frame_height: f32,
    margins: PipSafeMargins,
) -> PipGeometry {
    let rect = compute_pip_rect(&pip, frame_width, frame_height, margins);
    let band = margins.edge_pull_band.max(0.0);

    let dist_left = (rect.left - margins.margin_x).max(0.0);
    let dist_right = ((1.0 - margins.margin_x) - rect.right()).max(0.0);
    let mut cx = rect.center_x();
    if dist_left <= band && dist_left <= dist_right {
        cx = margins.margin_x + rect.width * 0.5;
    } else if dist_right <= band {
        cx = 1.0 - margins.margin_x - rect.width * 0.5;
    }

    let dist_top = (rect.top - margins.margin_y).max(0.0);
    let dist_bottom = ((1.0 - margins.margin_y) - rect.bottom()).max(0.0);
    let mut cy = rect.center_y();
    if dist_top <= band && dist_top <= dist_bottom {
        cy = margins.margin_y + rect.height * 0.5;
    } else if dist_bottom <= band {
        cy = 1.0 - margins.margin_y - rect.height * 0.5;
    }

    pip.center_x = NormalizedCoord::try_new(cx.clamp(0.0, 1.0)).unwrap_or(NormalizedCoord::CENTER);
    pip.center_y = NormalizedCoord::try_new(cy.clamp(0.0, 1.0)).unwrap_or(NormalizedCoord::CENTER);
    pip
}

/// Критически демпфированная пружина доводки геометрии PiP.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PipSpringState {
    current_x: f32,
    current_y: f32,
    current_scale: f32,
    vel_x: f32,
    vel_y: f32,
    vel_scale: f32,
    target: PipGeometry,
}

impl PipSpringState {
    const STIFFNESS: f32 = 260.0;
    // Критическое демпфирование: 2 * sqrt(260) ≈ 32.249.
    const DAMPING: f32 = 32.25;
    const SETTLE_EPSILON: f32 = 0.0005;
    const VELOCITY_EPSILON: f32 = 0.002;

    /// Создаёт пружину в уже установившемся состоянии `initial`.
    pub fn new(initial: PipGeometry) -> Self {
        Self {
            current_x: initial.center_x.value(),
            current_y: initial.center_y.value(),
            current_scale: initial.width_fraction.value(),
            vel_x: 0.0,
            vel_y: 0.0,
            vel_scale: 0.0,
            target: initial,
        }
    }

    /// Мгновенно перемещает пружину в `geometry` (во время активного перетаскивания пальцем).
    pub fn snap_to(&mut self, geometry: PipGeometry) {
        self.current_x = geometry.center_x.value();
        self.current_y = geometry.center_y.value();
        self.current_scale = geometry.width_fraction.value();
        self.vel_x = 0.0;
        self.vel_y = 0.0;
        self.vel_scale = 0.0;
        self.target = geometry;
    }

    /// Задаёт новую цель доводки (например, после `settle_pip_on_release`).
    pub fn set_target(&mut self, target: PipGeometry) {
        self.target = target;
    }

    /// Текущая цель пружины.
    pub const fn target(&self) -> PipGeometry {
        self.target
    }

    /// Завершила ли пружина доводку.
    pub fn is_settled(&self) -> bool {
        (self.current_x - self.target.center_x.value()).abs() <= Self::SETTLE_EPSILON
            && (self.current_y - self.target.center_y.value()).abs() <= Self::SETTLE_EPSILON
            && (self.current_scale - self.target.width_fraction.value()).abs() <= Self::SETTLE_EPSILON
            && self.vel_x.abs() <= Self::VELOCITY_EPSILON
            && self.vel_y.abs() <= Self::VELOCITY_EPSILON
            && self.vel_scale.abs() <= Self::VELOCITY_EPSILON
    }

    /// Продвигает пружину на шаг времени `dt_s` (секунды) и возвращает текущую [`PipGeometry`].
    pub fn advance(&mut self, dt_s: f32) -> PipGeometry {
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return self.current_geometry();
        }
        // Дробим редкие большие шаги, чтобы полунеявный Эйлер оставался устойчивым.
        let clamped_dt = dt_s.min(0.1);
        let substeps = ((clamped_dt / (1.0 / 120.0)).ceil() as usize).max(1);
        let step_dt = clamped_dt / (substeps as f32);
        let tx = self.target.center_x.value();
        let ty = self.target.center_y.value();
        let ts = self.target.width_fraction.value();

        for _ in 0..substeps {
            let ax = Self::STIFFNESS * (tx - self.current_x) - Self::DAMPING * self.vel_x;
            let ay = Self::STIFFNESS * (ty - self.current_y) - Self::DAMPING * self.vel_y;
            let as_ = Self::STIFFNESS * (ts - self.current_scale) - Self::DAMPING * self.vel_scale;
            self.vel_x += ax * step_dt;
            self.vel_y += ay * step_dt;
            self.vel_scale += as_ * step_dt;
            self.current_x += self.vel_x * step_dt;
            self.current_y += self.vel_y * step_dt;
            self.current_scale += self.vel_scale * step_dt;
        }

        if self.is_settled() {
            self.snap_to(self.target);
        }
        self.current_geometry()
    }

    /// Текущая геометрия пружины (зажатая в допустимые инварианты типов).
    pub fn current_geometry(&self) -> PipGeometry {
        PipGeometry {
            center_x: NormalizedCoord::try_new(self.current_x.clamp(0.0, 1.0)).unwrap_or(self.target.center_x),
            center_y: NormalizedCoord::try_new(self.current_y.clamp(0.0, 1.0)).unwrap_or(self.target.center_y),
            width_fraction: PipScale::try_new(self.current_scale.clamp(MIN_PIP_SCALE, MAX_PIP_SCALE))
                .unwrap_or(self.target.width_fraction),
            aspect: self.target.aspect,
            window_source: self.target.window_source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dual_cam::PipAspectRatio;

    #[test]
    fn card_3x4_and_match_frame_orientations_respect_aspect_and_safe_margins() {
        let margins = PipSafeMargins::default();
        let mut pip = PipGeometry {
            width_fraction: PipScale::try_new(0.30).expect("0.30"),
            ..PipGeometry::default()
        };

        let portrait_card = compute_pip_rect(&pip, 1080.0, 1920.0, margins);
        let card_ratio = (portrait_card.width * 1080.0) / (portrait_card.height * 1920.0);
        assert!(
            (card_ratio - 0.75).abs() < 1e-4,
            "портретная карточка 3:4: {card_ratio}"
        );

        let landscape_card = compute_pip_rect(&pip, 1920.0, 1080.0, margins);
        let land_ratio = (landscape_card.width * 1920.0) / (landscape_card.height * 1080.0);
        assert!(
            (land_ratio - 4.0 / 3.0).abs() < 1e-4,
            "альбомная карточка 4:3: {land_ratio}"
        );

        pip.aspect = PipAspectRatio::MatchFrame;
        let match_rect = compute_pip_rect(&pip, 1080.0, 1920.0, margins);
        assert!((match_rect.width - match_rect.height).abs() < 1e-4);
    }

    #[test]
    fn release_keeps_center_free_and_pulls_only_near_edges() {
        let margins = PipSafeMargins::default();
        let free = PipGeometry {
            center_x: NormalizedCoord::try_new(0.50).expect("0.5"),
            center_y: NormalizedCoord::try_new(0.50).expect("0.5"),
            ..PipGeometry::default()
        };
        let settled_free = settle_pip_on_release(free, 1080.0, 1920.0, margins);
        assert!((settled_free.center_x.value() - 0.50).abs() < 1e-5);
        assert!((settled_free.center_y.value() - 0.50).abs() < 1e-5);

        // Отпущено слишком близко к левому и верхнему краям → мягкое притягивание к безопасному отступу.
        let near_corner = PipGeometry {
            center_x: NormalizedCoord::try_new(0.01).expect("0.01"),
            center_y: NormalizedCoord::try_new(0.01).expect("0.01"),
            ..PipGeometry::default()
        };
        let settled_corner = settle_pip_on_release(near_corner, 1080.0, 1920.0, margins);
        let rect = compute_pip_rect(&settled_corner, 1080.0, 1920.0, margins);
        assert!((rect.left - margins.margin_x).abs() < 1e-5);
        assert!((rect.top - margins.margin_y).abs() < 1e-5);
    }

    #[test]
    fn spring_converges_without_overshoot() {
        let start = PipGeometry::default();
        let target = PipGeometry {
            center_x: NormalizedCoord::try_new(0.22).expect("0.22"),
            center_y: NormalizedCoord::try_new(0.75).expect("0.75"),
            width_fraction: PipScale::try_new(0.42).expect("0.42"),
            ..start
        };
        let mut spring = PipSpringState::new(start);
        spring.set_target(target);
        for _ in 0..90 {
            let cur = spring.advance(1.0 / 60.0);
            assert!(cur.center_x.value() >= 0.219, "без перехлёста по X");
            assert!(cur.center_y.value() <= 0.751, "без перехлёста по Y");
        }
        assert!(spring.is_settled());
        assert_eq!(spring.current_geometry(), target);
    }
}
