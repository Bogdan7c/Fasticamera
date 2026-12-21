//! Размер окна экрана телефона: стартовый размер по монитору, шаги Ctrl+= / Ctrl+- / Ctrl+0 и удержание
//! пропорций телефона при растягивании мышью (FR114, E153).
//!
//! Математику вписывания даёт `desktop_platform::window_fit`; здесь — состояние окна поверх неё и решения «когда
//! просить у оконной системы новый размер». Чистые функции без winit-окна: их проверяют юнит-тесты.

use desktop_platform::screen_profile::PhoneScreenProfile;
use desktop_platform::window_fit::{
    LogicalSize, PhysicalSize, WindowGeometryError, WindowScale, snap_to_phone_proportions,
};

/// Сколько логических пикселей высоты монитора занимают панели рабочего стола и заголовок окна. winit рабочую
/// область монитора не сообщает (только полный размер), поэтому вычитаем запас: панель задач KDE (~44 px) +
/// заголовок окна (~32 px) + зазор. Окно, вписанное в остаток, целиком помещается на монитор 1080 px.
pub const RESERVED_VERTICAL_LOGICAL_PX: f64 = 96.0;
/// Высота рабочей области, если монитор не определился (монитор владельца 1080 px минус запас).
pub const FALLBACK_WORK_AREA_HEIGHT_LOGICAL_PX: f64 = 984.0;
/// Что известно о мониторе.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorMetrics {
    /// Высота монитора в логических пикселях.
    pub logical_height: f64,
    /// Частота обновления, миллигерц, если оконная система её сообщила.
    pub refresh_millihertz: Option<u32>,
}

/// Высота рабочей области: монитор за вычетом запаса; монитора нет — умолчание.
pub fn work_area_height(monitor: Option<MonitorMetrics>) -> f64 {
    monitor
        .map(|monitor| monitor.logical_height - RESERVED_VERTICAL_LOGICAL_PX)
        .filter(|height| height.is_finite() && *height > 0.0)
        .unwrap_or(FALLBACK_WORK_AREA_HEIGHT_LOGICAL_PX)
}

/// Масштаб окна и его шаги.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaleController {
    /// Масштаб «по высоте рабочей области» — к нему возвращает Ctrl+0.
    fit: WindowScale,
    /// Текущий масштаб (следует за размером окна, в том числе заданным мышью).
    current: WindowScale,
}

impl ScaleController {
    /// Контроллер для рабочей области высотой `work_area_height` (логические пиксели): окно начинается вписанным.
    pub fn new(profile: &PhoneScreenProfile, work_area_height: f64) -> Result<Self, WindowGeometryError> {
        let fit = WindowScale::fitting_height(profile, work_area_height)?;
        Ok(Self { fit, current: fit })
    }

    /// Размер окна при текущем масштабе.
    pub fn current_size(&self, profile: &PhoneScreenProfile) -> LogicalSize {
        profile.window_size_at(self.current)
    }

    /// Шаг «крупнее»: возвращает размер, который нужно запросить.
    pub fn step_larger(&mut self, profile: &PhoneScreenProfile) -> LogicalSize {
        self.current = self.current.larger();
        self.current_size(profile)
    }

    /// Шаг «мельче».
    pub fn step_smaller(&mut self, profile: &PhoneScreenProfile) -> LogicalSize {
        self.current = self.current.smaller();
        self.current_size(profile)
    }

    /// «Вписать по высоте».
    pub fn step_fit(&mut self, profile: &PhoneScreenProfile) -> LogicalSize {
        self.current = self.fit;
        self.current_size(profile)
    }

    /// Окно получило размер (мышью или командой): шаги `larger`/`smaller` отсчитываются от него.
    /// `scale_factor` — масштаб экрана оконной системы (физические пиксели на логический).
    pub fn observe_window_width(&mut self, profile: &PhoneScreenProfile, window: PhysicalSize, scale_factor: f64) {
        let logical_width = f64::from(window.width_px) / scale_factor;
        let surface_width = f64::from(profile.surface_size().width_px);
        // Негодное число (нулевой масштаб экрана) масштаб не меняет: прежний остаётся верным до следующего события.
        if let Ok(observed) = WindowScale::new(logical_width / surface_width) {
            self.current = observed;
        }
    }
}

/// Совпадают ли пропорции окна с пропорциями экрана телефона с точностью до округления до целых пикселей.
///
/// Допуск — относительная ошибка отношения сторон не больше `1/ширина + 1/высота`: так ошибка в один пиксель по
/// каждой стороне не считается нарушением. Он нужен и при идемпотентной `snap_to_phone_proportions` (она
/// возвращает размер как есть, только если одна из сторон ТОЧНО совпала с округлением от другой): композитор
/// может отдать окно на пиксель в сторону, и просить подгонку из-за одного пикселя незачем.
pub fn has_phone_proportions(profile: &PhoneScreenProfile, window: PhysicalSize) -> bool {
    if window.width_px == 0 || window.height_px == 0 {
        return false;
    }
    let surface = profile.surface_size();
    let ideal_ratio = f64::from(surface.width_px) / f64::from(surface.height_px);
    let (width, height) = (f64::from(window.width_px), f64::from(window.height_px));
    let relative_error = (width / height / ideal_ratio - 1.0).abs();
    relative_error <= 1.0 / width + 1.0 / height
}

/// Удерживает пропорции телефона при растягивании окна мышью.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProportionKeeper {
    /// Размер, который мы уже просили; повторять тот же запрос бессмысленно: композитор его не принял
    /// (окно развёрнуто или привязано к краю), и повтор дал бы бесконечный обмен просьбами.
    last_requested: Option<PhysicalSize>,
}

impl ProportionKeeper {
    /// Окно стало размера `actual`. Возвращает размер, который надо запросить, чтобы вернуть пропорции телефона;
    /// `None` — пропорции в допуске или композитор уже отказал на такой запрос.
    pub fn correction(&mut self, profile: &PhoneScreenProfile, actual: PhysicalSize) -> Option<PhysicalSize> {
        if has_phone_proportions(profile, actual) {
            // Размер хороший: прежний отказ композитора больше не действует, следующее растягивание обработаем.
            self.last_requested = None;
            return None;
        }
        let snapped = snap_to_phone_proportions(actual, profile).ok()?;
        if self.last_requested == Some(snapped) {
            return None;
        }
        self.last_requested = Some(snapped);
        Some(snapped)
    }
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;
