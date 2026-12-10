//! Предел шагов видео за одно пробуждение потока рендера.
//!
//! Цикл шагов «пока есть кадр в очереди и свободный слот» сам по себе не обязан заканчиваться: пока GPU освобождает
//! слоты быстрее, чем камера присылает кадры (или кадры приходят, пока цикл крутится), он не возвращает управление.
//! Поток рендера в это время не доходит ни до команд (пауза, стоп), ни до тика показа, ни до сбора итогов. Предел —
//! один оборот кольца шагов: остальные кадры ждут в очереди видоискателя до следующего пробуждения (переполнение
//! очереди считается как потеря кадров камеры, молча ничего не теряется).

/// Что делать циклу шагов после очередной итерации.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum StepLoop {
    /// Итерация отправила шаг (или пропустила негодный кадр): можно брать следующий.
    Next,
    /// Брать больше нечего (нет кадра или свободного слота) либо надо вернуться к потоку.
    Done,
}

/// Крутит `iteration`, пока она отвечает [`StepLoop::Next`], но не больше `budget` раз. Возвращает, сколько итераций
/// выполнено.
pub(in crate::vulkan_backend::camera) fn run_within_budget(
    budget: usize,
    mut iteration: impl FnMut() -> StepLoop,
) -> usize {
    let mut executed = 0;
    while executed < budget {
        executed += 1;
        if iteration() == StepLoop::Done {
            break;
        }
    }
    executed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_that_never_runs_dry_is_cut_at_the_budget() {
        let mut calls = 0;
        let executed = run_within_budget(3, || {
            calls += 1;
            StepLoop::Next
        });
        assert_eq!(
            (executed, calls),
            (3, 3),
            "четвёртой итерации нет: поток возвращается к командам и тику"
        );
    }

    #[test]
    fn a_dry_source_ends_the_loop_early_and_the_last_iteration_counts() {
        let mut calls = 0;
        let executed = run_within_budget(3, || {
            calls += 1;
            if calls == 2 { StepLoop::Done } else { StepLoop::Next }
        });
        assert_eq!((executed, calls), (2, 2));
    }

    #[test]
    fn a_zero_budget_runs_nothing() {
        let executed = run_within_budget(0, || panic!("шаг при нулевом пределе"));
        assert_eq!(executed, 0);
    }
}
