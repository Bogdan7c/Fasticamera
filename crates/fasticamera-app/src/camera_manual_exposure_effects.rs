//! Исполнитель намерений ручной выдержки и ISO (сессия 08e): досылка при `QueueFull` по политике
//! «последнее побеждает» для каждой оси и сохранение хронологического порядка относительно `ResetToAuto`.

use camera_contract::control::{Control, ExposureTime, Iso, ManualExposureAdjustment};
use camera_screen::ScreenCameraIntent;

use crate::camera_screen_effects::{CameraIntentOutcome, CameraIntentPort};

const LOG_TARGET: &str = "fasticamera::camera_screen::manual_exposure";

/// Отложенные команды ручной экспозиции, которые движок ещё не принял из-за полной очереди.
/// Инвариант: `reset_all` идёт до новых правок осей, а сам `ResetToAuto` очищает более старые правки осей.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PendingManualExposure {
    reset_all: bool,
    shutter: Option<Control<ExposureTime>>,
    iso: Option<Control<Iso>>,
}

impl PendingManualExposure {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn reset_all(&self) -> bool {
        self.reset_all
    }

    pub fn shutter(&self) -> Option<Control<ExposureTime>> {
        self.shutter
    }

    pub fn iso(&self) -> Option<Control<Iso>> {
        self.iso
    }

    fn absorb(&mut self, adjustment: ManualExposureAdjustment) {
        match adjustment {
            ManualExposureAdjustment::ResetToAuto => {
                *self = Self {
                    reset_all: true,
                    shutter: None,
                    iso: None,
                };
            }
            ManualExposureAdjustment::Shutter { value } => {
                self.shutter = Some(value);
            }
            ManualExposureAdjustment::Iso { value } => {
                self.iso = Some(value);
            }
        }
    }

    fn front(&self) -> Option<ScreenCameraIntent> {
        if self.reset_all {
            return Some(ScreenCameraIntent::AdjustExposure(
                ManualExposureAdjustment::ResetToAuto,
            ));
        }
        if let Some(shutter) = self.shutter {
            return Some(ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Shutter {
                value: shutter,
            }));
        }
        self.iso
            .map(|iso| ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Iso { value: iso }))
    }

    fn pop_front(&mut self) {
        if self.reset_all {
            self.reset_all = false;
            return;
        }
        if self.shutter.take().is_some() {
            return;
        }
        self.iso = None;
    }
}

/// Счётчики намерений ручной выдержки и ISO.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ManualExposureIntentCounters {
    pub sent: u64,
    pub resends_accepted: u64,
    pub queue_full: u64,
    pub engine_stopped: u64,
    pub no_engine: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlushOrigin {
    NewEdit,
    Resend,
}

/// Очередь досылки ручной выдержки и ISO поверх `CameraIntentPort`.
#[derive(Debug, Default)]
pub(crate) struct ManualExposureEffects {
    pending: PendingManualExposure,
    counters: ManualExposureIntentCounters,
}

impl ManualExposureEffects {
    pub(crate) fn pending(&self) -> PendingManualExposure {
        self.pending
    }

    pub(crate) fn counters(&self) -> ManualExposureIntentCounters {
        self.counters
    }

    pub(crate) fn run_adjustment(&mut self, camera: &dyn CameraIntentPort, adjustment: ManualExposureAdjustment) {
        self.pending.absorb(adjustment);
        self.flush(camera, FlushOrigin::NewEdit);
    }

    pub(crate) fn resend_pending(&mut self, camera: &dyn CameraIntentPort) {
        self.flush(camera, FlushOrigin::Resend);
    }

    fn flush(&mut self, camera: &dyn CameraIntentPort, origin: FlushOrigin) {
        while let Some(intent) = self.pending.front() {
            match camera.deliver(intent) {
                CameraIntentOutcome::Sent(_) => {
                    self.counters.sent += 1;
                    if origin == FlushOrigin::Resend {
                        self.counters.resends_accepted += 1;
                    }
                    self.pending.pop_front();
                }
                CameraIntentOutcome::QueueFull => {
                    self.counters.queue_full += 1;
                    if origin == FlushOrigin::NewEdit {
                        tracing::warn!(target: LOG_TARGET, ?intent, "очередь движка полна: выдержка/ISO будут досылаться");
                    }
                    return;
                }
                CameraIntentOutcome::EngineStopped => {
                    self.counters.engine_stopped += 1;
                    self.pending = PendingManualExposure::default();
                    return;
                }
                CameraIntentOutcome::NoEngine => {
                    self.counters.no_engine += 1;
                    self.pending = PendingManualExposure::default();
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;
    use std::sync::{Arc, Mutex};

    use camera_core::CommandId;

    use super::*;

    struct ScriptedPort {
        outcomes: Mutex<Vec<CameraIntentOutcome>>,
        delivered: Arc<Mutex<Vec<ScreenCameraIntent>>>,
    }

    impl ScriptedPort {
        fn new(outcomes: Vec<CameraIntentOutcome>) -> (Self, Arc<Mutex<Vec<ScreenCameraIntent>>>) {
            let delivered = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    outcomes: Mutex::new(outcomes.into_iter().rev().collect()),
                    delivered: Arc::clone(&delivered),
                },
                delivered,
            )
        }
    }

    impl CameraIntentPort for ScriptedPort {
        fn deliver(&self, intent: ScreenCameraIntent) -> CameraIntentOutcome {
            let outcome = self
                .outcomes
                .lock()
                .expect("lock")
                .pop()
                .unwrap_or(CameraIntentOutcome::Sent(CommandId(1)));
            if matches!(outcome, CameraIntentOutcome::Sent(_)) {
                self.delivered.lock().expect("lock").push(intent);
            }
            outcome
        }
    }

    fn shutter(ns: u64) -> ExposureTime {
        ExposureTime::from_nonzero_nanos(NonZeroU64::new(ns).expect("nonzero"))
    }

    fn iso(value: u32) -> Iso {
        Iso::new(value).expect("nonzero")
    }

    #[test]
    fn queue_full_coalesces_axes_and_reset_preserves_order_until_resend() {
        let (port, delivered) = ScriptedPort::new(vec![
            CameraIntentOutcome::QueueFull,
            CameraIntentOutcome::QueueFull,
            CameraIntentOutcome::QueueFull,
            CameraIntentOutcome::QueueFull,
        ]);
        let mut effects = ManualExposureEffects::default();

        effects.run_adjustment(
            &port,
            ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(10_000_000)),
            },
        );
        // Более поздний ResetToAuto затирает более старую правку выдержки.
        effects.run_adjustment(&port, ManualExposureAdjustment::ResetToAuto);
        // Новая правка ISO после ResetToAuto ставится после сброса.
        effects.run_adjustment(
            &port,
            ManualExposureAdjustment::Iso {
                value: Control::Manual(iso(800)),
            },
        );
        effects.run_adjustment(
            &port,
            ManualExposureAdjustment::Iso {
                value: Control::Manual(iso(1600)),
            },
        );

        assert!(delivered.lock().expect("lock").is_empty());
        assert!(effects.pending().reset_all());
        assert_eq!(effects.pending().shutter(), None);
        assert_eq!(effects.pending().iso(), Some(Control::Manual(iso(1600))));

        effects.resend_pending(&port);
        assert!(effects.pending().is_empty());
        assert_eq!(
            *delivered.lock().expect("lock"),
            vec![
                ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::ResetToAuto),
                ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Iso {
                    value: Control::Manual(iso(1600)),
                }),
            ]
        );
        assert_eq!(effects.counters().resends_accepted, 2);
    }

    #[test]
    fn engine_stopped_clears_pending_adjustments() {
        let (port, _) = ScriptedPort::new(vec![CameraIntentOutcome::EngineStopped]);
        let mut effects = ManualExposureEffects::default();
        effects.run_adjustment(
            &port,
            ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(5_000_000)),
            },
        );
        assert!(effects.pending().is_empty());
        assert_eq!(effects.counters().engine_stopped, 1);
    }
}
