//! Окно показывает экран телефона вписанным (FR114, E153): буфер всегда 1080×2412, а размер окна
//! подбирается под монитор с пропорциями телефона. Уменьшение делает оконная система (вьюпорт
//! Wayland размером с окно), поэтому здесь только чистая математика:
//!
//! * [`fit_window`] — наибольшее окно с пропорциями телефона внутри доступной области;
//! * [`WindowScale`] — масштаб окна и его шаги «крупнее / мельче / по высоте монитора»;
//! * [`snap_to_phone_proportions`] — подгонка размера, который задал мышью пользователь;
//! * [`PhoneScreenProfile::window_to_surface`] — перевод курсора из пикселей окна в пиксели экрана телефона.
//!
//! Масштаб — доля «логические пиксели окна на пиксель экрана телефона». Верхняя граница
//! [`WindowScale::MAX`] = 1: окно крупнее натурального размера не растягиваем (лупа 1:1 — задача
//! панели, `sim-15`).

use shell_contract::touch::SurfacePoint;

use crate::screen_profile::PhoneScreenProfile;

/// Размер в логических пикселях (так winit считает размер окна, не зависящий от плотности).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalSize {
    pub width: f64,
    pub height: f64,
}

/// Размер в физических пикселях (так приходят размер окна и положение курсора).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalSize {
    pub width_px: u32,
    pub height_px: u32,
}

/// Положение курсора в физических пикселях окна от его левого верхнего угла.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowPoint {
    pub x_px: f64,
    pub y_px: f64,
}

/// Исходные числа геометрии окна негодны.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum WindowGeometryError {
    #[error("область или окно пустые: {width} x {height} (нужны конечные числа больше нуля)")]
    EmptyArea { width: f64, height: f64 },
    #[error("масштаб окна {0} негоден (нужно конечное число больше нуля)")]
    InvalidScale(f64),
    #[error("положение курсора не число: ({x_px}, {y_px})")]
    NonFinitePoint { x_px: f64, y_px: f64 },
}

/// Масштаб окна: логических пикселей окна на один пиксель экрана телефона.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowScale(f64);

impl WindowScale {
    /// Наименьший масштаб: окно 1080 px → 54 px. Меньше экран уже не разобрать.
    pub const MIN: WindowScale = WindowScale(0.05);
    /// Наибольший масштаб: окно не крупнее натурального размера телефона.
    pub const MAX: WindowScale = WindowScale(1.0);
    /// Во сколько раз один шаг «крупнее» увеличивает масштаб (и «мельче» уменьшает).
    pub const STEP_FACTOR: f64 = 1.25;

    /// Масштаб из числа; зажимается в `[MIN, MAX]`.
    pub fn new(value: f64) -> Result<Self, WindowGeometryError> {
        if !value.is_finite() || value <= 0.0 {
            return Err(WindowGeometryError::InvalidScale(value));
        }
        Ok(Self(value.clamp(Self::MIN.0, Self::MAX.0)))
    }

    /// Масштаб, при котором экран телефона занимает всю высоту `height` (высота монитора за вычетом панелей).
    pub fn fitting_height(profile: &PhoneScreenProfile, height: f64) -> Result<Self, WindowGeometryError> {
        if !height.is_finite() || height <= 0.0 {
            return Err(WindowGeometryError::EmptyArea { width: 0.0, height });
        }
        Self::new(height / f64::from(profile.surface_size().height_px))
    }

    /// Следующий шаг крупнее (не выше [`Self::MAX`]).
    #[must_use]
    pub fn larger(self) -> Self {
        Self((self.0 * Self::STEP_FACTOR).min(Self::MAX.0))
    }

    /// Следующий шаг мельче (не ниже [`Self::MIN`]).
    #[must_use]
    pub fn smaller(self) -> Self {
        Self((self.0 / Self::STEP_FACTOR).max(Self::MIN.0))
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

/// Окно, подобранное под область: масштаб и размер с пропорциями телефона.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FittedWindow {
    pub scale: WindowScale,
    pub size: LogicalSize,
}

/// Куда попал курсор относительно окна.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorPlacement {
    /// Курсор над окном.
    Inside,
    /// Курсор за окном (при перетаскивании с зажатой кнопкой; точка зажата краем экрана).
    Outside,
}

/// Курсор в пикселях экрана телефона.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorMapping {
    /// Точка внутри экрана телефона `[0, ширина − 1] × [0, высота − 1]`; вне окна зажата краем.
    pub point: SurfacePoint,
    pub placement: CursorPlacement,
}

impl PhoneScreenProfile {
    /// Размер окна при масштабе `scale`.
    pub fn window_size_at(&self, scale: WindowScale) -> LogicalSize {
        let surface = self.surface_size();
        LogicalSize {
            width: f64::from(surface.width_px) * scale.get(),
            height: f64::from(surface.height_px) * scale.get(),
        }
    }

    /// Переводит курсор из пикселей окна в пиксели экрана телефона.
    ///
    /// Окно показывает буфер, растянутый на всё окно (вьюпорт Wayland), поэтому масштаб по каждой оси
    /// считается отдельно: так перевод точен, даже если композитор округлил размер окна.
    ///
    /// Вне окна: касание НАЧИНАТЬ там нельзя (пользователь промахнулся мимо экрана), а перетаскивание с
    /// зажатой кнопкой продолжать нужно (палец «съехал за край»). Поэтому точка не отбрасывается, а
    /// зажимается краем экрана, и вызывающий смотрит на [`CursorPlacement`].
    pub fn window_to_surface(
        &self,
        point: WindowPoint,
        window: PhysicalSize,
    ) -> Result<CursorMapping, WindowGeometryError> {
        if window.width_px == 0 || window.height_px == 0 {
            return Err(WindowGeometryError::EmptyArea {
                width: f64::from(window.width_px),
                height: f64::from(window.height_px),
            });
        }
        if !point.x_px.is_finite() || !point.y_px.is_finite() {
            return Err(WindowGeometryError::NonFinitePoint {
                x_px: point.x_px,
                y_px: point.y_px,
            });
        }
        let surface = self.surface_size();
        let (window_width, window_height) = (f64::from(window.width_px), f64::from(window.height_px));
        let inside = point.x_px >= 0.0 && point.x_px < window_width && point.y_px >= 0.0 && point.y_px < window_height;
        let to_surface = |window_coordinate: f64, window_extent: f64, surface_extent: u32| {
            let scaled = window_coordinate / window_extent * f64::from(surface_extent);
            // Последний пиксель экрана — extent − 1: точка «на самом краю» остаётся на экране.
            scaled.clamp(0.0, f64::from(surface_extent.saturating_sub(1)))
        };
        Ok(CursorMapping {
            // Экранные координаты уместно хранить в f32: так их понимает шов касаний.
            point: SurfacePoint {
                x_px: to_surface(point.x_px, window_width, surface.width_px) as f32,
                y_px: to_surface(point.y_px, window_height, surface.height_px) as f32,
            },
            placement: if inside {
                CursorPlacement::Inside
            } else {
                CursorPlacement::Outside
            },
        })
    }
}

/// Наибольшее окно с пропорциями телефона внутри `available` (логические пиксели).
///
/// Масштаб зажимается в `[WindowScale::MIN, WindowScale::MAX]`: на крошечной области окно получится
/// минимального масштаба и может не поместиться; на огромной — натурального размера и не растянется.
pub fn fit_window(available: LogicalSize, profile: &PhoneScreenProfile) -> Result<FittedWindow, WindowGeometryError> {
    if !available.width.is_finite()
        || !available.height.is_finite()
        || available.width <= 0.0
        || available.height <= 0.0
    {
        return Err(WindowGeometryError::EmptyArea {
            width: available.width,
            height: available.height,
        });
    }
    let surface = profile.surface_size();
    let by_width = available.width / f64::from(surface.width_px);
    let by_height = available.height / f64::from(surface.height_px);
    let scale = WindowScale::new(by_width.min(by_height))?;
    Ok(FittedWindow {
        scale,
        size: profile.window_size_at(scale),
    })
}

/// Подгоняет размер, который выбрал пользователь, мышью под пропорции телефона: ближайший размер с пропорциями
/// телефона, целиком помещающийся в `requested` (физические пиксели, не меньше 1×1).
///
/// Подгонка устойчива к повторному применению: размер, который уже с пропорциями телефона (с точностью до
/// округления в целый пиксель), возвращается как есть. Иначе окно, подогнанное раз, на каждом следующем
/// `Resized` уменьшалось бы на пиксель («ползло»): так работало округление вниз обеих сторон.
pub fn snap_to_phone_proportions(
    requested: PhysicalSize,
    profile: &PhoneScreenProfile,
) -> Result<PhysicalSize, WindowGeometryError> {
    if requested.width_px == 0 || requested.height_px == 0 {
        return Err(WindowGeometryError::EmptyArea {
            width: f64::from(requested.width_px),
            height: f64::from(requested.height_px),
        });
    }
    let surface = profile.surface_size();
    // Отношение высоты к ширине экрана телефона (у владельца 2412 / 1080 ≈ 2,233).
    let height_per_width = f64::from(surface.height_px) / f64::from(surface.width_px);
    let height_for_width = ((f64::from(requested.width_px) * height_per_width).round() as u32).max(1);
    let width_for_height = ((f64::from(requested.height_px) / height_per_width).round() as u32).max(1);
    // Уже с пропорциями телефона по любой из сторон (с точностью до округления) — как есть: так повторная
    // подгонка ничего не меняет, какой бы стороной ни ограничили размер в прошлый раз.
    if height_for_width == requested.height_px || width_for_height == requested.width_px {
        return Ok(requested);
    }
    // Сначала ширина остаётся, высота — ближайшая к пропорции. Помещается — это ответ.
    if height_for_width <= requested.height_px {
        return Ok(PhysicalSize {
            width_px: requested.width_px,
            height_px: height_for_width,
        });
    }
    // Не помещается — ограничивает высота: она остаётся, ширина ближайшая. Ширина ≤ запрошенной: раз
    // ширина × пропорция больше высоты, то высота / пропорция меньше ширины, и округление её не превысит.
    Ok(PhysicalSize {
        width_px: width_for_height.min(requested.width_px),
        height_px: requested.height_px,
    })
}

#[cfg(test)]
#[path = "window_fit_tests.rs"]
mod tests;
