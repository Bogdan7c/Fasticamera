//! Два плана видеоцепочки по зуму: широкий (пока зум меняется и на `1.0×`) и «чёткий» (когда зум устоялся) —
//! сессия `11a`, пакет `P1b`.
//!
//! # Зачем
//! Поле обработки ([`VideoProcessingArea`]) не зависит от зума: окно зума лежит внутри поля режима. В `1080p` и
//! `720p` поле уменьшено до шумодава так, чтобы окно `1.0×` легло на файл 1:1; при зуме `2×` то же окно покрывает
//! лишь половину файла и растягивается вдвое, картинка мылится. Чёткий план читает вокруг приближенного окна
//! (поле уже, шаг чтения мельче) и возвращает резкость при той же цене кадра: ячеек не больше, чем у широкого
//! плана, ёмкость картинок шумодава та же (буферы не пересоздаются).
//!
//! # Когда какой план действует
//! Решает [`ZoomPlanSelector`] по наблюдению за зумом каждого кадра (время — метки сенсора):
//! * зум `1.0×` или меняется (сдвиг больше допуска от якоря) — [`PlanKind::Wide`] сразу, в тот же кадр;
//! * зум не менялся [`ZoomPlanConfig::settle`] — [`PlanKind::Sharp`], если чёткий план чем-то лучше широкого;
//! * чёткий план держится, пока зум в допуске; джиттер внутри допуска планов не переключает.
//!
//! Если чёткий план не лучше широкого (`4K`: широкий уже читается 1:1) — переключений нет вовсе.
//!
//! # Цена
//! Чёткий план не шире широкого по ячейкам, поэтому запас хода окна стабилизатора (в пикселях сенсора) тот же, а
//! шаг чтения может оказаться чуть крупнее `1.0` (окно чуть мягче файла на несколько процентов): компромисс между
//! резкостью и неизменной ценой кадра. Таблицу «зум → шаг» печатает тест `sharp_scale_table_by_file_mode_and_zoom`.

use std::time::Duration;

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use isp_vulkan::viewfinder::{
    PreviewGridPlan, PreviewResolutionPolicy, PreviewSamplingMode, ReadStep, ViewfinderError,
};

use crate::video_processing_area::VideoProcessingArea;

/// Номер версии выбора плана по зуму. Пишется в сцену; сверка при несовпадении отказывает.
///
/// Когда растить: правка, после которой на той же истории зума выбирается другой план, другой момент смены или другая
/// сетка плана (здесь и в области обработки видео).
pub const ALGORITHM_VERSION: u32 = 1;

/// Кроме шага чтения, чёткий план «лучше» широкого, если шаг мельче хотя бы на столько (доля шага широкого плана).
const MIN_STEP_GAIN: f64 = 0.03;

/// Какой план действует.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlanKind {
    /// Широкий план режима: поле при `1.0×` (действует на `1.0×` и пока зум меняется).
    #[default]
    Wide,
    /// Чёткий план устоявшегося зума: поле вокруг приближенного окна.
    Sharp,
}

/// Включены ли планы по зуму для цепочки (поле `VideoChainSpec`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ZoomPlanning {
    /// Только широкий план: зум — окно внутри поля (QuickTake из `PHOTO`: кадр фото, зум не про файл).
    #[default]
    WideOnly,
    /// Широкий план в движении, чёткий — на покое зума ([`ZoomPlanSelector`], [`ZoomPlanConfig::PRODUCT`]).
    SharpOnSettle,
}

/// Вид кадра по зуму: на сколько приближено окно и где его центр.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomView {
    /// Цифровой зум относительно окна `1.0×` режима (`1.0` — без зума).
    pub zoom: f64,
    /// Центр окна зума в пикселях буфера камеры.
    pub window_center: (f64, f64),
}

impl ZoomView {
    /// Окно без зума по центру области: широкий план.
    pub const UNIT: Self = Self {
        zoom: 1.0,
        window_center: (0.0, 0.0),
    };
}

/// Настройки переключения планов.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomPlanConfig {
    /// Сколько зум должен простоять неизменным, чтобы включился чёткий план (`250–400 мс`).
    pub settle: Duration,
    /// Допуск зума от якоря (доля): меньший сдвиг — не движение (джиттер пальцев).
    pub zoom_tolerance: f64,
    /// Допуск центра окна от якоря, пикселей буфера.
    pub center_tolerance_px: f64,
}

impl ZoomPlanConfig {
    /// Продуктовые значения: `300 мс` покоя, допуск зума `1.5%` (на `2×` — окно ±15 px), центра — `8` px.
    pub const PRODUCT: Self = Self {
        settle: Duration::from_millis(300),
        zoom_tolerance: 0.015,
        center_tolerance_px: 8.0,
    };

    fn is_same_view(self, anchor: ZoomView, view: ZoomView) -> bool {
        (view.zoom - anchor.zoom).abs() <= self.zoom_tolerance * anchor.zoom
            && (view.window_center.0 - anchor.window_center.0).abs() <= self.center_tolerance_px
            && (view.window_center.1 - anchor.window_center.1).abs() <= self.center_tolerance_px
    }
}

impl VideoProcessingArea {
    /// Чёткий план для приближенного окна `view` или `None`, если он не лучше широкого плана (в `4K` широкий уже
    /// читается 1:1; на `1.0×` планы совпадают).
    ///
    /// Шаг чтения — наименьший, при котором: окно легло на файл не мельче 1:1 (`окно / файл`), а ячеек не больше,
    /// чем у широкого плана (ёмкость остаётся его ёмкостью); не грубее шага широкого плана.
    ///
    /// # Errors
    /// Ошибка геометрии, если поле не помещается в область (дефект входов).
    pub fn sharp_plan(
        self,
        valid_area: PixelRect,
        sensor_orientation: SensorOrientation,
        view: ZoomView,
    ) -> Result<Option<PreviewGridPlan>, ViewfinderError> {
        let wide = self.plan(valid_area, sensor_orientation)?;
        if wide.sampling == PreviewSamplingMode::Native1x1 || view.zoom <= 1.0 + 1e-6 {
            return Ok(None);
        }
        let chain = PixelSize::new(self.chain_extent.width, self.chain_extent.height);
        let wide_step = wide.sensor_px_per_preview_cell.0 / 2.0;
        let zoomed = self
            .request
            .resolve_zoomed(valid_area.size, chain, view.zoom)
            .map(|field| field.grown_by_cells(self.extra_margin_cells, valid_area.size))
            .map_err(|error| ViewfinderError::InvalidGeometry {
                what: format!("поле чёткого зума не разрешено: {error}"),
            })?;
        let window_step = (f64::from(zoomed.window_width_px()) / f64::from(chain.width.max(1))).max(1.0);
        let capacity = wide.capacity_cells;
        let capacity_step = (f64::from(zoomed.size().width) / (2.0 * f64::from(capacity.width)))
            .max(f64::from(zoomed.size().height) / (2.0 * f64::from(capacity.height)));
        let step = window_step.max(capacity_step).min(wide_step);
        if wide_step - step < MIN_STEP_GAIN * wide_step {
            return Ok(None);
        }
        let Some(read_step) = ReadStep::from_sensor_px_per_file_px(step) else {
            return Ok(None);
        };
        let field = centered_on(zoomed.size(), view.window_center, valid_area);
        let plan = PreviewGridPlan::resolve(
            valid_area,
            &ViewfinderCrop::FULL_SENSOR,
            sensor_orientation,
            PreviewResolutionPolicy::VideoFieldZoomed {
                target_extent: self.chain_extent,
                field,
                step: read_step,
                capacity_cells: capacity,
            },
        )?;
        Ok(Some(plan))
    }
}

/// Прямоугольник `size` с центром у `center`, сдвинутый внутрь `valid_area`, края по ячейке `2×2`.
fn centered_on(size: PixelSize, center: (f64, f64), valid_area: PixelRect) -> PixelRect {
    let origin = |center: f64, start: u32, len: u32, area_len: u32| -> u32 {
        let wanted = center - f64::from(len) / 2.0 - f64::from(start);
        let max = f64::from(area_len - len);
        start + ((wanted.clamp(0.0, max).round() as u32) & !1)
    };
    PixelRect {
        left: origin(center.0, valid_area.left, size.width, valid_area.size.width),
        top: origin(center.1, valid_area.top, size.height, valid_area.size.height),
        size,
    }
}

/// Выбранный план кадра и сведения для диагностики.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectedPlan {
    /// План сетки переднего прохода и шумодава кадра.
    pub plan: PreviewGridPlan,
    /// Какой план действует.
    pub kind: PlanKind,
}

impl SelectedPlan {
    /// Шаг чтения плана: пикселей сенсора на пиксель файла (`1.0` — 1:1).
    #[must_use]
    pub fn downscale_step(&self) -> f64 {
        self.plan.sensor_px_per_preview_cell.0 / 2.0
    }
}

/// Якорь покоя: вид, от которого считается «зум не менялся», и момент его начала.
#[derive(Debug, Clone, Copy)]
struct RestAnchor {
    view: ZoomView,
    since_ns: u64,
    /// Чёткий план для этого вида уже посчитан и оказался не лучше широкого — повторно не считаем.
    sharp_is_pointless: bool,
}

/// Автомат выбора плана (состояния явные: покой/движение и действующий план).
#[derive(Debug)]
pub struct ZoomPlanSelector {
    area: VideoProcessingArea,
    config: ZoomPlanConfig,
    /// Для какой камеры (область, ориентация) посчитаны якорь и действующий план.
    camera_key: Option<(PixelRect, SensorOrientation)>,
    anchor: Option<RestAnchor>,
    sharp: Option<PreviewGridPlan>,
    last_kind: PlanKind,
    switches: u64,
}

impl ZoomPlanSelector {
    /// Автомат для области обработки `area`.
    #[must_use]
    pub fn new(area: VideoProcessingArea, config: ZoomPlanConfig) -> Self {
        Self {
            area,
            config,
            camera_key: None,
            anchor: None,
            sharp: None,
            last_kind: PlanKind::Wide,
            switches: 0,
        }
    }

    /// Начало RAW-сцены (E99): гистерезис покоя забывается так, как будто автомат создан заново, — первый кадр сцены
    /// идёт широким планом, покой отсчитывается с нуля. Область, настройки и счётчик смен (диагностика) остаются.
    pub fn restart_rest_memory(&mut self) {
        self.camera_key = None;
        self.anchor = None;
        self.sharp = None;
        // У свежего автомата прежний план — широкий: возврат к нему после сброса не считается сменой плана.
        self.last_kind = PlanKind::Wide;
    }

    /// Область обработки, для которой собран автомат.
    #[must_use]
    pub fn area(&self) -> VideoProcessingArea {
        self.area
    }

    /// Сколько раз действующий план менялся (широкий ↔ чёткий).
    #[must_use]
    pub fn switches(&self) -> u64 {
        self.switches
    }

    /// План кадра с меткой сенсора `timestamp_ns` и видом по зуму `view`. Вызывать ОДИН раз на кадр, при приёме
    /// (до очереди `look-ahead`): выбранный план едет с кадром, а не пересчитывается на выдаче.
    ///
    /// # Errors
    /// Ошибка геометрии плана (дефект входов); автомат остаётся на широком плане.
    pub fn select(
        &mut self,
        timestamp_ns: u64,
        view: ZoomView,
        valid_area: PixelRect,
        sensor_orientation: SensorOrientation,
    ) -> Result<SelectedPlan, ViewfinderError> {
        let wide = self.area.plan(valid_area, sensor_orientation)?;
        if self.camera_key != Some((valid_area, sensor_orientation)) {
            // Другая камера или ориентация: покой отсчитывается заново, прежний чёткий план не годится.
            self.camera_key = Some((valid_area, sensor_orientation));
            self.anchor = None;
            self.sharp = None;
        }
        let kind_plan = self.advance(timestamp_ns, view, valid_area, sensor_orientation);
        let selected = match kind_plan {
            Some(plan) => SelectedPlan {
                plan,
                kind: PlanKind::Sharp,
            },
            None => SelectedPlan {
                plan: wide,
                kind: PlanKind::Wide,
            },
        };
        if selected.kind != self.last_kind {
            self.last_kind = selected.kind;
            self.switches += 1;
        }
        Ok(selected)
    }

    /// Двигает автомат; возвращает чёткий план, если он действует.
    fn advance(
        &mut self,
        timestamp_ns: u64,
        view: ZoomView,
        valid_area: PixelRect,
        sensor_orientation: SensorOrientation,
    ) -> Option<PreviewGridPlan> {
        if view.zoom <= 1.0 + self.config.zoom_tolerance {
            // 1.0× (с допуском): всегда широкий план, якорь сбрасывается.
            self.anchor = None;
            self.sharp = None;
            return None;
        }
        match self.anchor {
            Some(anchor) if self.config.is_same_view(anchor.view, view) => {}
            _ => {
                // Зум сдвинулся от якоря (или якоря нет): движение — широкий план сразу, покой отсчитывается заново.
                self.anchor = Some(RestAnchor {
                    view,
                    since_ns: timestamp_ns,
                    sharp_is_pointless: false,
                });
                self.sharp = None;
                return None;
            }
        }
        if self.sharp.is_some() {
            return self.sharp;
        }
        let anchor = self.anchor.as_mut()?;
        let rested = Duration::from_nanos(timestamp_ns.saturating_sub(anchor.since_ns));
        if rested < self.config.settle || anchor.sharp_is_pointless {
            return None;
        }
        match self.area.sharp_plan(valid_area, sensor_orientation, anchor.view) {
            Ok(Some(plan)) => {
                self.sharp = Some(plan);
                self.sharp
            }
            Ok(None) => {
                anchor.sharp_is_pointless = true;
                None
            }
            Err(error) => {
                tracing::warn!(target: "render_loop::video_zoom_plan", %error, "чёткий план не построен: остаётся широкий");
                anchor.sharp_is_pointless = true;
                None
            }
        }
    }
}

#[cfg(test)]
#[path = "video_zoom_plan_tests.rs"]
mod tests;
