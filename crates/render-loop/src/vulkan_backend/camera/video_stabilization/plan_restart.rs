//! Когда стабилизатор начинает план траектории заново без остановки потока (sim-04d, пункт 2).
//!
//! `VideoStabilizer::push_frame` при смене направления камеры (`lens_facing` кадра не равен предыдущему) вызывает
//! `planner.reset()`: кадры, ждавшие выхода в окне «взгляда вперёд», выбрасываются из плана и больше не выйдут, а
//! лизинги этих кадров остаются в нашей очереди. Раньше они позже отпускались молча (осиротевшие записи), а при
//! нехватке места — вытеснялись под видом переполнения. Ядро узнаёт этот момент само, по тому же условию, и отпускает
//! и называет такие кадры СРАЗУ, в момент сброса.
//!
//! Связь с правилом стабилизатора намеренная и узкая: условие здесь повторяет одну строку `stabilizer.rs`. Если правило
//! изменится, кадры станут сиротами на выходе (`report_orphaned_frames`), и тест `discard_tests` увидит расхождение.

use camera_contract::ids::LensFacing;

/// Направление камеры последнего кадра, поданного стабилизатору.
#[derive(Debug, Default)]
pub(super) struct PlanRestartTracker {
    last_facing: Option<LensFacing>,
}

impl PlanRestartTracker {
    /// Кадр с направлением `facing` подаётся стабилизатору. `true` — направление сменилось, план начнётся заново.
    pub(super) fn observe(&mut self, facing: LensFacing) -> bool {
        let restarts = self.last_facing.is_some_and(|previous| previous != facing);
        self.last_facing = Some(facing);
        restarts
    }

    /// Стабилизатор сброшен целиком (поток ушёл): он забыл направление, и мы тоже.
    pub(super) fn forget(&mut self) {
        self.last_facing = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_changed_facing_restarts_the_plan_and_a_reset_forgets_it() {
        let mut tracker = PlanRestartTracker::default();
        let observed = [
            LensFacing::Back,
            LensFacing::Back,
            LensFacing::Front,
            LensFacing::Front,
            LensFacing::Back,
        ]
        .map(|facing| tracker.observe(facing));
        assert_eq!(observed, [false, false, true, false, true]);
        tracker.forget();
        assert!(!tracker.observe(LensFacing::Front), "после сброса сравнивать не с чем");
    }
}
