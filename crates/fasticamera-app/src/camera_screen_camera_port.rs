//! Порт намерений камере экрана (выделен из `camera_screen_effects`, сессия F1: разгрузка файла до мягкого предела).
//!
//! Граница та же, что была в исполнителе эффектов: исполнитель знает только узкий контракт [`CameraIntentPort`] и не
//! знает про `CameraHandle`. Здесь живут итог доставки, сам контракт, порт на настоящий движок ([`HandleCameraPort`]),
//! порт «движка нет» ([`AbsentCameraPort`]) и обратная проекция точки тап-фокуса через варп стабилизации. Поведения
//! это не меняет: `camera_screen_effects` реэкспортирует все публичные имена по прежним путям.

use camera_contract::auto_exposure::ExposureTrackingPause;
use camera_contract::three_a::SensorPoint;
use camera_contract::white::WhiteTransition;
use camera_core::white::WhiteFollowPause;
use camera_core::{CameraHandle, CommandId, CommandRejected};
use camera_screen::{ExposureTrackingHold, ScreenCameraIntent, WhiteTrackingHold};
use render_loop::viewfinder::{ActiveWarpGridSlot, ActiveWarpSnapshot};

/// Итог доставки намерения камере. Не `Result`: «движка нет» — не ошибка очереди.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraIntentOutcome {
    /// Команда принята очередью движка.
    Sent(CommandId),
    /// Очередь движка полна.
    QueueFull,
    /// Поток движка остановлен.
    EngineStopped,
    /// Движка камеры в приложении нет (не поднялся).
    NoEngine,
}

/// Куда экран шлёт намерения камере. Узкий контракт: исполнитель не знает про `CameraHandle`.
pub trait CameraIntentPort: Send {
    fn deliver(&self, intent: ScreenCameraIntent) -> CameraIntentOutcome;
}

/// Порт на ручку настоящего движка: имена намерений совпадают с методами `CameraHandle`.
pub struct HandleCameraPort {
    handle: CameraHandle,
    active_warp: Option<ActiveWarpGridSlot>,
}

impl HandleCameraPort {
    pub fn new(handle: CameraHandle) -> Self {
        Self {
            handle,
            active_warp: None,
        }
    }

    /// Подключает снимок активной 2D-сетки стабилизации для обратной проекции тап-фокуса.
    #[must_use]
    pub fn with_active_warp(mut self, active_warp: ActiveWarpGridSlot) -> Self {
        self.active_warp = Some(active_warp);
        self
    }

    fn resolve_tap_point(&self, point: SensorPoint) -> SensorPoint {
        match self.active_warp.as_ref().and_then(ActiveWarpGridSlot::snapshot) {
            Some(snapshot) => invert_sensor_point_through_warp(point, &snapshot),
            None => point,
        }
    }
}

/// Переводит точку тап-фокуса с «выпрямленного» стабилизированного кадра обратно в реальные
/// координаты активного сенсора через активную 2D-сетку варпа [`ActiveWarpSnapshot`] (сессия `07`).
pub fn invert_sensor_point_through_warp(point: SensorPoint, snapshot: &ActiveWarpSnapshot) -> SensorPoint {
    let active_w = f64::from(snapshot.active_array_size.width);
    let active_h = f64::from(snapshot.active_array_size.height);
    let crop_w = f64::from(snapshot.crop_rect.size.width);
    let crop_h = f64::from(snapshot.crop_rect.size.height);
    if active_w <= 0.0 || active_h <= 0.0 || crop_w <= 0.0 || crop_h <= 0.0 {
        return point;
    }
    let bx = f64::from(point.x()) * active_w;
    let by = f64::from(point.y()) * active_h;
    let u_out = ((bx - f64::from(snapshot.crop_rect.left)) / crop_w).clamp(0.0, 1.0);
    let v_out = ((by - f64::from(snapshot.crop_rect.top)) / crop_h).clamp(0.0, 1.0);
    let sensor_px = snapshot.grid.map_output_uv_to_buffer_px(u_out, v_out);
    SensorPoint::new(
        (sensor_px.x / active_w).clamp(0.0, 1.0) as f32,
        (sensor_px.y / active_h).clamp(0.0, 1.0) as f32,
    )
    .unwrap_or(point)
}

impl HandleCameraPort {
    fn map_send_result(sent: Result<CommandId, CommandRejected>) -> CameraIntentOutcome {
        match sent {
            Ok(command) => CameraIntentOutcome::Sent(command),
            Err(CommandRejected::QueueFull) => CameraIntentOutcome::QueueFull,
            Err(CommandRejected::EngineStopped) => CameraIntentOutcome::EngineStopped,
        }
    }
}

impl CameraIntentPort for HandleCameraPort {
    fn deliver(&self, intent: ScreenCameraIntent) -> CameraIntentOutcome {
        let sent = match intent {
            ScreenCameraIntent::FocusAndExposeAt(point) => {
                self.handle.focus_and_expose_at(self.resolve_tap_point(point))
            }
            ScreenCameraIntent::LockFocusAndExposureAt(point) => {
                self.handle.lock_focus_and_exposure_at(self.resolve_tap_point(point))
            }
            ScreenCameraIntent::ResetPointOfInterest => self.handle.reset_point_of_interest(),
            ScreenCameraIntent::SetExposureBias(bias) => self.handle.set_exposure_bias(bias),
            // Белое ручками панели всегда мгновенное: шкала должна идти за пальцем без плавного перехода (WB17).
            ScreenCameraIntent::SetWhite(setting) => self.handle.set_white(setting, WhiteTransition::Immediate),
            ScreenCameraIntent::AdjustWhite(adjustment) => {
                self.handle.adjust_white(adjustment, WhiteTransition::Immediate)
            }
            ScreenCameraIntent::TakeWhite(source) => self.handle.take_white(source, WhiteTransition::Immediate),
            ScreenCameraIntent::FollowWhite(source) => self.handle.follow_white(source),
            ScreenCameraIntent::HoldWhiteTracking(hold) => self.handle.set_white_follow_pause(match hold {
                WhiteTrackingHold::Running => WhiteFollowPause::Running,
                WhiteTrackingHold::PausedForCalibration => WhiteFollowPause::Paused,
            }),
            ScreenCameraIntent::HoldExposureTracking(hold) => self.handle.set_exposure_pause(match hold {
                ExposureTrackingHold::Running => ExposureTrackingPause::Running,
                ExposureTrackingHold::PausedForCalibration => ExposureTrackingPause::Paused,
            }),
            ScreenCameraIntent::AdjustExposure(adjustment) => self.handle.adjust_exposure(adjustment),
        };
        Self::map_send_result(sent)
    }
}

/// Порт, когда движка нет: каждое намерение — честное `NoEngine`.
pub struct AbsentCameraPort;

impl CameraIntentPort for AbsentCameraPort {
    fn deliver(&self, _intent: ScreenCameraIntent) -> CameraIntentOutcome {
        CameraIntentOutcome::NoEngine
    }
}
