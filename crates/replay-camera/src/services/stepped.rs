//! Службы под пошаговым водителем (`sim-10`): потоки датчиков сами ничего не отдают, отсчёты уходят приложению только по
//! [`ReplayServices::deliver_sensors`] и ровно до названной отметки.
//!
//! Отметка — на часах прогона и не убывает. Для кадра основной камеры это то, до какой метки гироскоп видел телефон
//! (`sensor_delivery.gyro_until_ns` журнала сцены, отметка стабилизатора): так стабилизатор получает на кадре те же
//! отсчёты, что на телефоне. Это не часть темпа: отметки действуют и при `even`.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use camera_source::NoticeKind;

use super::{Context, ReplayServices};
use crate::timeline::SceneName;

/// До какой отметки отдавать датчики.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SensorTarget {
    /// До «сейчас» по часам прогона.
    Now,
    /// Отметка не двигается.
    Unchanged,
    /// До отметки доставки кадра сцены `scene` с меткой `scene_ns`; `shift_ns` переводит время сцены в часы прогона.
    FrameMark {
        scene: SceneName,
        scene_ns: i64,
        shift_ns: i64,
    },
}

/// Часы датчиков: в живом режиме — часы прогона, под водителем — отметка последней отдачи.
#[derive(Debug)]
pub(super) struct SensorClock {
    driven: AtomicBool,
    until_ns: AtomicI64,
}

impl Default for SensorClock {
    fn default() -> Self {
        Self {
            driven: AtomicBool::new(false),
            until_ns: AtomicI64::new(i64::MIN),
        }
    }
}

impl Context {
    pub(super) fn is_driven(&self) -> bool {
        self.sensor_clock.driven.load(Ordering::Acquire)
    }

    /// Что для датчиков «наступило»: отсчёты с метками не позже этой можно отдавать.
    pub(super) fn sensor_now(&self) -> i64 {
        if self.is_driven() {
            self.sensor_clock.until_ns.load(Ordering::Acquire)
        } else {
            self.time.boottime_ns()
        }
    }

    /// Отметка доставки кадра на часах прогона; `None` — журнал сцены её не записал.
    fn frame_mark(&self, scene: &SceneName, scene_ns: i64, shift_ns: i64) -> Option<i64> {
        let marks = &self.scene(scene)?.gyro_marks;
        if marks.is_empty() {
            self.raise(
                "sensors.mark",
                NoticeKind::NotComparable,
                "в журнале сцены нет отметок доставки гироскопа: отсчёты идут до «сейчас», а не ровно как на телефоне",
            );
        }
        marks.get(&scene_ns).map(|mark| mark.saturating_add(shift_ns))
    }
}

impl ReplayServices {
    /// Датчиками управляет водитель. Зовётся до запуска приложения.
    pub(crate) fn take_control(&self) {
        self.context.sensor_clock.driven.store(true, Ordering::Release);
    }

    /// Отдаёт подписчикам всё до отметки `target` на вызывающем потоке.
    pub(crate) fn deliver_sensors(&self, target: &SensorTarget) {
        let now = self.context.time.boottime_ns();
        let until = match target {
            SensorTarget::Unchanged => None,
            SensorTarget::Now => Some(now),
            SensorTarget::FrameMark {
                scene,
                scene_ns,
                shift_ns,
            } => Some(self.context.frame_mark(scene, *scene_ns, *shift_ns).unwrap_or(now)),
        };
        if let Some(until) = until {
            self.context.sensor_clock.until_ns.fetch_max(until, Ordering::AcqRel);
        }
        // Гироскоп, гравитация и ориентация висят на шкале, нагрев — отдельно: у него нет подписки.
        self.context.timeline.pump_sensors();
        self.run_thermal_events();
    }
}
