//! Действия над камерой: те же команды движка, что шлёт экран, и тот же канал намерений объектива.

use camera_contract::control::{Control, ExposureTime, FocusDistance, Iso, ManualControl, ManualExposureAdjustment};
use camera_contract::three_a::SensorPoint;
use camera_contract::white::WhiteSourceId;
use camera_core::handle::CameraHandle;
use camera_core::{CameraStatus, CommandRejected};
use frame_journal::record::{LockState, NormalizedRect};

use super::action::{ActionOutcome, HumanAction};

/// Насколько близко к краю кадра считаем сторону прямоугольника обрезанной.
const EDGE: f32 = 1.0e-4;

/// Команда или команды движка для действия над камерой. Возвращает, сколько команд отдано (по числу записей журнала,
/// которые движок на них напишет), либо отказ. `before_send` зовётся перед каждой командой.
pub(super) fn apply_to_camera(
    camera: &CameraHandle,
    action: &HumanAction,
    mut before_send: impl FnMut(),
) -> Option<ActionOutcome> {
    let mut send = |command: &dyn Fn() -> Result<(), CommandRejected>| {
        before_send();
        command()
    };
    let sent = match action {
        HumanAction::MeteringPoint { rect, lock } => {
            let point = match tap_point(*rect, &camera.status()) {
                Ok(point) => point,
                Err(reason) => return Some(ActionOutcome::refused(reason)),
            };
            send(&|| match lock {
                LockState::Unlocked => camera.focus_and_expose_at(point).map(drop),
                LockState::Locked => camera.lock_focus_and_exposure_at(point).map(drop),
            })
        }
        HumanAction::MeteringPointReset => send(&|| camera.reset_point_of_interest().map(drop)),
        HumanAction::ExposureBias { bias } => send(&|| camera.set_exposure_bias(*bias).map(drop)),
        HumanAction::ManualExposure { iso, shutter, focus } => {
            return Some(manual_exposure(camera, *iso, *shutter, *focus, before_send));
        }
        HumanAction::WhiteManual { setting, transition } => send(&|| camera.set_white(*setting, *transition).map(drop)),
        HumanAction::WhiteAdjust { adjustment, transition } => {
            send(&|| camera.adjust_white(*adjustment, *transition).map(drop))
        }
        HumanAction::WhiteTake { source, transition } => {
            let source = match white_source(source) {
                Ok(source) => source,
                Err(outcome) => return Some(outcome),
            };
            send(&|| camera.take_white(source, *transition).map(drop))
        }
        HumanAction::WhiteFollow { source } => {
            let source = match white_source(source) {
                Ok(source) => source,
                Err(outcome) => return Some(outcome),
            };
            send(&|| camera.follow_white(source).map(drop))
        }
        HumanAction::WhiteFollowPause { pause } => send(&|| camera.set_white_follow_pause(*pause).map(drop)),
        HumanAction::ExposureTrackingPause { pause } => send(&|| camera.set_exposure_pause(*pause).map(drop)),
        HumanAction::Torch { mode } => send(&|| camera.set_video_torch_mode(*mode).map(drop)),
        _ => return None,
    };
    Some(outcome_of(sent))
}

fn outcome_of(sent: Result<(), CommandRejected>) -> ActionOutcome {
    match sent {
        Ok(()) => ActionOutcome::Applied,
        Err(rejected) => ActionOutcome::refused(format!("движок камеры не принял команду: {rejected}")),
    }
}

fn white_source(name: &str) -> Result<WhiteSourceId, ActionOutcome> {
    if name == WhiteSourceId::PHONE.name() {
        Ok(WhiteSourceId::PHONE)
    } else {
        Err(ActionOutcome::NotRepeatable {
            reason: format!("источника белого `{name}` в приложении нет"),
        })
    }
}

/// Точка тапа по прямоугольнику записи. Прямоугольник — квадрат в пикселях вокруг точки, обрезанный краями кадра,
/// поэтому у края центр прямоугольника не равен точке: сторона восстанавливается по необрезанной оси и размеру потока.
/// В самом углу (обрезаны обе оси) точка получается ближе к центру кадра, чем была.
pub(super) fn tap_point(rect: NormalizedRect, status: &CameraStatus) -> Result<SensorPoint, String> {
    let frame = status
        .configured
        .as_ref()
        .map(|configured| configured.stream.buffer_size)
        .ok_or_else(|| "поток камеры не настроен: тап поставить некуда".to_owned())?;
    let (x, y) = tap_side_center(rect, (frame.width, frame.height));
    SensorPoint::new(x, y).map_err(|error| error.to_string())
}

/// Точка, вокруг которой построен обрезанный краями квадрат, для кадра размером `(ширина, высота)` пикселей.
pub(super) fn tap_side_center(rect: NormalizedRect, frame: (u32, u32)) -> (f32, f32) {
    let [left, top, width, height] = rect;
    let (frame_width, frame_height) = (frame.0.max(1) as f32, frame.1.max(1) as f32);
    let side = (width * frame_width).max(height * frame_height);
    let center = |start: f32, length: f32, full: f32| {
        let end = start + length;
        if start <= EDGE && end < 1.0 - EDGE {
            end - side / full / 2.0
        } else if end >= 1.0 - EDGE && start > EDGE {
            start + side / full / 2.0
        } else {
            start + length / 2.0
        }
    };
    (
        center(left, width, frame_width).clamp(0.0, 1.0),
        center(top, height, frame_height).clamp(0.0, 1.0),
    )
}

/// Ручная экспозиция. Экран шлёт по одной оси, поэтому шлём только то, что отличается от действующего; с фокусом —
/// весь набор одной командой.
fn manual_exposure(
    camera: &CameraHandle,
    iso: Control<Iso>,
    shutter: Control<ExposureTime>,
    focus: Option<Control<FocusDistance>>,
    mut before_send: impl FnMut(),
) -> ActionOutcome {
    let held = camera.status().three_a.controls;
    if let Some(focus) = focus {
        before_send();
        let controls = ManualControl {
            iso,
            shutter,
            focus,
            exposure_bias: held.exposure_bias,
        };
        return outcome_of(camera.apply_controls(controls).map(drop));
    }
    let both_auto = iso.is_auto() && shutter.is_auto();
    let mut adjustments = Vec::new();
    if both_auto && !held.iso.is_auto() && !held.shutter.is_auto() {
        adjustments.push(ManualExposureAdjustment::ResetToAuto);
    } else {
        if shutter != held.shutter {
            adjustments.push(ManualExposureAdjustment::Shutter { value: shutter });
        }
        if iso != held.iso {
            adjustments.push(ManualExposureAdjustment::Iso { value: iso });
        }
    }
    for adjustment in adjustments {
        before_send();
        if let Err(rejected) = camera.adjust_exposure(adjustment) {
            return outcome_of(Err(rejected));
        }
    }
    ActionOutcome::Applied
}
