//! Расписание эталонов: настал ли срок на кадре с такой меткой сенсора. Без видеокарты и ввода-вывода.

use super::ReferenceSelection;
use super::exchange::{ScheduleMemory, SchedulePoint};

/// Состояние расписания одной открытой заявки.
#[derive(Debug)]
pub(crate) struct ReferenceSchedule {
    selection: ReferenceSelection,
    /// Метка сенсора начала сцены (только для расписания по периоду).
    scene_start_ns: Option<i64>,
    /// Ближайший неизрасходованный срок.
    next_due_ns: i64,
    /// Заявку вела прежняя сессия, а начала сцены она не узнала: счёт пойдёт с первого же кадра.
    start_on_next_frame: bool,
}

impl ReferenceSchedule {
    pub(crate) fn new(selection: ReferenceSelection) -> Self {
        Self {
            selection,
            scene_start_ns: None,
            next_due_ns: 0,
            start_on_next_frame: false,
        }
    }

    /// Продолжает расписание с того, что помнит обмен: пересозданная сессия не теряет сцену молча.
    pub(crate) fn resume(&mut self, memory: ScheduleMemory) {
        match memory {
            ScheduleMemory::Fresh => {}
            ScheduleMemory::Adopted => self.start_on_next_frame = true,
            ScheduleMemory::Counting(point) => {
                self.scene_start_ns = Some(point.scene_start_ns);
                self.next_due_ns = point.next_due_ns;
            }
        }
    }

    /// Начинает счёт с кадра `sensor_ns`, если начало унаследованной заявки так и не было названо.
    pub(crate) fn begin_if_inherited(&mut self, sensor_ns: i64) {
        let periodic = matches!(self.selection, ReferenceSelection::EveryPeriodFromSceneStart { .. });
        if periodic && self.start_on_next_frame && self.scene_start_ns.is_none() {
            self.note_scene_start(sensor_ns);
        }
    }

    /// Где расписание по периоду остановилось; `None` — начала ещё нет (или выбор не по периоду).
    pub(crate) fn point(&self) -> Option<SchedulePoint> {
        self.scene_start_ns.map(|scene_start_ns| SchedulePoint {
            scene_start_ns,
            next_due_ns: self.next_due_ns,
        })
    }

    /// Граница сцены: с этого кадра считаются сроки. Повторная граница начинает счёт заново.
    pub(crate) fn note_scene_start(&mut self, sensor_ns: i64) {
        self.scene_start_ns = Some(sensor_ns);
        self.next_due_ns = sensor_ns;
        self.start_on_next_frame = false;
    }

    /// Настал ли срок на кадре `sensor_ns`. Расписание не меняется: срок тратит [`Self::consume`].
    pub(crate) fn is_due(&self, sensor_ns: i64) -> bool {
        match &self.selection {
            ReferenceSelection::EveryPeriodFromSceneStart { .. } => {
                self.scene_start_ns.is_some() && sensor_ns >= self.next_due_ns
            }
            ReferenceSelection::Chosen(chooser) => chooser.wants(sensor_ns),
        }
    }

    /// Срок кадра `sensor_ns` израсходован (эталон снят или пропущен): следующий — первый срок позже кадра.
    /// Сроки, которые кадр проскочил целиком (провал темпа), не догоняются.
    pub(crate) fn consume(&mut self, sensor_ns: i64) {
        let ReferenceSelection::EveryPeriodFromSceneStart { period } = &self.selection else {
            return;
        };
        let Some(start) = self.scene_start_ns else {
            return;
        };
        // Нулевой период конфиг не пропускает; `max(1)` здесь только чтобы не делить на ноль.
        let period_ns = i64::try_from(period.as_nanos()).unwrap_or(i64::MAX).max(1);
        let passed = sensor_ns.saturating_sub(start).max(0) / period_ns;
        self.next_due_ns = start.saturating_add(passed.saturating_add(1).saturating_mul(period_ns));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::reference_frames::ReferenceChooser;

    const SECOND: i64 = 1_000_000_000;
    const FRAME: i64 = SECOND / 60;

    fn taken(schedule: &mut ReferenceSchedule, frames: impl Iterator<Item = i64>) -> Vec<i64> {
        let mut taken = Vec::new();
        for sensor_ns in frames {
            if schedule.is_due(sensor_ns) {
                schedule.consume(sensor_ns);
                taken.push(sensor_ns);
            }
        }
        taken
    }

    fn every_second() -> ReferenceSchedule {
        ReferenceSchedule::new(ReferenceSelection::EveryPeriodFromSceneStart {
            period: Duration::from_secs(1),
        })
    }

    #[test]
    fn periodic_schedule_takes_the_first_frame_not_earlier_than_each_due_time() {
        let mut schedule = every_second();
        assert!(!schedule.is_due(5 * SECOND), "до границы сцены сроков нет");
        let start = 7 * SECOND + 3;
        schedule.note_scene_start(start);
        let frames = (0..200).map(|index| start + index * FRAME);
        let picked = taken(&mut schedule, frames);
        let expected: Vec<i64> = [0, 1, 2, 3]
            .iter()
            .map(|second| {
                // Первый кадр не раньше `start + second`.
                let index = (second * SECOND + FRAME - 1) / FRAME;
                start + index * FRAME
            })
            .collect();
        assert_eq!(picked, expected);
    }

    #[test]
    fn a_frame_rate_gap_does_not_produce_a_burst_of_catch_up_references() {
        let mut schedule = every_second();
        schedule.note_scene_start(0);
        let picked = taken(
            &mut schedule,
            [0, 3 * SECOND + 500, 3 * SECOND + 500 + FRAME, 4 * SECOND].into_iter(),
        );
        assert_eq!(picked, vec![0, 3 * SECOND + 500, 4 * SECOND]);
    }

    #[test]
    fn chosen_frames_are_taken_exactly_without_a_scene_boundary() {
        struct Two;
        impl ReferenceChooser for Two {
            fn wants(&self, sensor_ns: i64) -> bool {
                sensor_ns == 20 || sensor_ns == 50
            }
        }
        let mut schedule = ReferenceSchedule::new(ReferenceSelection::Chosen(Arc::new(Two)));
        assert_eq!(taken(&mut schedule, (0..10).map(|step| step * 10)), vec![20, 50]);
    }

    #[test]
    fn a_recreated_session_continues_the_periods_or_starts_on_its_first_frame() {
        let mut first = every_second();
        first.note_scene_start(5);
        assert_eq!(taken(&mut first, [5].into_iter()), vec![5]);
        let mut second = every_second();
        second.resume(ScheduleMemory::Counting(first.point().expect("начало названо")));
        assert!(
            !second.is_due(SECOND),
            "срок, уже отданный прежней сессией, не повторяется"
        );
        assert!(second.is_due(SECOND + 5));

        let mut without_start = every_second();
        without_start.resume(ScheduleMemory::Adopted);
        without_start.begin_if_inherited(42);
        assert!(without_start.is_due(42), "начала не узнать: первый кадр");
        let mut fresh = every_second();
        fresh.resume(ScheduleMemory::Fresh);
        fresh.begin_if_inherited(42);
        assert!(!fresh.is_due(42), "новая заявка ждёт границы сцены");
    }
}
