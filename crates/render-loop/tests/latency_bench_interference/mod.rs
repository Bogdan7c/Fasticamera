//! Распознавание окон замера, искажённых чужой нагрузкой на машину (стенд `latency_profiles_bench`).
//!
//! Стенд меряет, что политика линии кадра делает с дрожанием камеры, а не как чужие процессы делят с ним GPU и
//! процессор. Помеху видно по СОБСТВЕННЫМ счётчикам продукта в этом же окне (ничего, кроме них, стенд не придумывает):
//! * откат на предпочитаемую линию и отказ ждать защёлку: планировщик признал оценки непригодными;
//! * оценка стоимости кадра выросла против самой низкой за прогон: GPU делили с кем-то ещё, ближняя линия
//!   невыполнима, сход невозможен, очередь переполняется. На ПК без нагрузки оценка 4-6 мс.
//!
//! Окно с помехой не засчитывается, а перемеряется (с печатью причины); если чистого окна не выходит за
//! [`MAX_REMEASURES_PER_WINDOW`] перемеров, стенд сообщает «недостоверно» и ничего не утверждает.

/// Во сколько раз оценка стоимости кадра окна может превышать самую низкую за прогон, прежде чем окно сочтено
/// искажённым чужой нагрузкой на GPU (выбрано ДО прогона по картине «чистое окно 3,7-6,2 мс, искажённое 8-14 мс»).
const COST_INFLATION_FACTOR: f64 = 1.5;
/// Прибавка к порогу в миллисекундах: оценка шумит на доли миллисекунды и у самого дна.
const COST_INFLATION_SLACK_MS: f64 = 1.0;
/// Сколько раз стенд перемеряет одно окно, прежде чем сообщить «машина слишком занята для замера».
pub const MAX_REMEASURES_PER_WINDOW: u32 = 4;

/// Чем чужая нагрузка исказила окно замера.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Interference {
    /// Планировщик линии кадра откатывался на предпочитаемую линию.
    PlannerFellBack { fallbacks: u64 },
    /// Поздний захват отказался ждать.
    LatchRefused { refusals: u64 },
    /// Оценка стоимости кадра выше порога чистого окна.
    GpuCostInflated { cost_ms: f64, limit_ms: f64 },
}

/// Показания продукта за окно, по которым судят о помехе.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowReadings {
    /// Сколько раз планировщик откатывался на предпочитаемую линию.
    pub fallbacks: u64,
    /// Сколько раз поздний захват отказался ждать.
    pub latch_refusals: u64,
    /// Оценка стоимости кадра GPU в конце окна, мс.
    pub estimated_cost_ms: f64,
}

impl WindowReadings {
    /// Помеха, из-за которой окно нельзя засчитывать (`None` — окно чистое). `quiet_cost_ms` — самая низкая оценка
    /// стоимости кадра среди всех окон прогона: так выглядит GPU без чужой нагрузки.
    pub fn interference(&self, quiet_cost_ms: f64) -> Option<Interference> {
        if self.fallbacks > 0 {
            return Some(Interference::PlannerFellBack {
                fallbacks: self.fallbacks,
            });
        }
        if self.latch_refusals > 0 {
            return Some(Interference::LatchRefused {
                refusals: self.latch_refusals,
            });
        }
        let limit_ms = quiet_cost_ms * COST_INFLATION_FACTOR + COST_INFLATION_SLACK_MS;
        (self.estimated_cost_ms > limit_ms).then_some(Interference::GpuCostInflated {
            cost_ms: self.estimated_cost_ms,
            limit_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_window(estimated_cost_ms: f64) -> WindowReadings {
        WindowReadings {
            fallbacks: 0,
            latch_refusals: 0,
            estimated_cost_ms,
        }
    }

    #[test]
    fn a_window_at_the_quiet_cost_is_clean() {
        assert_eq!(clean_window(4.0).interference(4.0), None);
        // Шум у дна в пределах допуска окном помехи не считается.
        assert_eq!(clean_window(6.9).interference(4.0), None);
    }

    #[test]
    fn a_cost_above_the_quiet_limit_is_reported_with_the_limit() {
        // Порог при дне 4 мс: 4 * 1,5 + 1 = 7 мс.
        assert_eq!(
            clean_window(9.0).interference(4.0),
            Some(Interference::GpuCostInflated {
                cost_ms: 9.0,
                limit_ms: 7.0
            })
        );
    }

    #[test]
    fn planner_fallbacks_and_latch_refusals_are_interference_even_at_a_quiet_cost() {
        let fell_back = WindowReadings {
            fallbacks: 3,
            ..clean_window(4.0)
        };
        assert_eq!(
            fell_back.interference(4.0),
            Some(Interference::PlannerFellBack { fallbacks: 3 })
        );
        let refused = WindowReadings {
            latch_refusals: 31,
            ..clean_window(4.0)
        };
        assert_eq!(
            refused.interference(4.0),
            Some(Interference::LatchRefused { refusals: 31 })
        );
    }
}
