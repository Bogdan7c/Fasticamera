//! Тесты раздела `three_a` шага записи `video-budget`: снимки счётчиков автоматики 3A на нажатии `Record`, перед `Stop`
//! и на сохранении файла. Стенд (`Phone`, `step_with`, `settings`) общий с `video_budget_record_tests`.

use super::super::super::video_budget_three_a::{AutoExposureTotals, ThreeAPresence, ThreeAReading, ThreeAReport};
use super::*;

/// Прогоняет запись до конца; `reading_at` по числу нажатий затвора и номеру тика отдаёт показание 3A, которое
/// «телефон» кладёт в статус перед опросом шага.
fn run_with_three_a(
    step: &mut BudgetRecord,
    phone: &mut Phone,
    mut reading_at: impl FnMut(usize, u64) -> ThreeAReading,
) {
    for tick in 0..400_u64 {
        let reading = reading_at(phone.shutter_taps, tick);
        phone.measure().three_a = reading;
        let poll = phone.tick(step);
        if poll != Poll::Wait {
            assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
            return;
        }
    }
    panic!("шаг не завершился за 400 тиков");
}

/// Показание с заданным числом принятых замеров нашего AE и результатов движка.
fn reading(accepted: u64, results_observed: u64) -> ThreeAReading {
    let mut reading = ThreeAReading::default();
    reading.totals.auto_exposure = Some(AutoExposureTotals {
        accepted,
        ..AutoExposureTotals::default()
    });
    reading.totals.engine.results_observed = results_observed;
    reading
}

#[test]
fn the_three_a_counters_are_snapshotted_at_the_press_before_stop_and_at_the_saved_file() {
    let (mut step, slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();
    let mut accepted_at_press = 0_u64;

    run_with_three_a(&mut step, &mut phone, |taps, tick| {
        let accepted = match taps {
            // До нажатия счётчик растёт: накопленное раньше в запись не попадает; последнее значение — на тике нажатия.
            0 => {
                accepted_at_press = 100 + tick;
                accepted_at_press
            }
            // Идёт запись: +40 замеров; значение перед остановкой.
            1 => accepted_at_press + 40,
            // Хвост стопа дописал ещё 8 замеров к моменту, когда файл сохранён.
            _ => accepted_at_press + 48,
        };
        reading(accepted, accepted * 10)
    });

    let window = slot.take().expect("шаг положил итог").three_a;
    let accepted_of = |snapshot: &ThreeASnapshot| snapshot.totals.auto_exposure.expect("наш AE включён").accepted;
    assert_eq!(
        accepted_of(&window.before),
        accepted_at_press,
        "база взята в тик нажатия Record"
    );
    assert_eq!(
        accepted_of(&window.at_stop),
        accepted_at_press + 40,
        "снимок перед остановкой"
    );
    assert_eq!(
        accepted_of(&window.after),
        accepted_at_press + 48,
        "снимок на сохранении файла"
    );
    let report = ThreeAReport::of(&window);
    assert_eq!(report.presence, ThreeAPresence::OwnAutoExposure);
    assert_eq!(
        report.delta.auto_exposure.expect("есть").accepted,
        48,
        "в окно не вошло накопленное до Record"
    );
    assert_eq!(report.delta_until_stop.auto_exposure.expect("есть").accepted, 40);
    assert_eq!(
        report.delta.engine.results_observed, 480,
        "другой источник считается независимо"
    );
    let times: Vec<_> = [window.before, window.at_stop, window.after]
        .iter()
        .map(|snapshot| snapshot.boottime_ns.expect("часы телефона прочитались"))
        .collect();
    assert!(
        times.windows(2).all(|pair| pair[0] <= pair[1]),
        "время снимков не идёт назад: {times:?}"
    );
}

#[test]
fn a_recording_without_our_ae_finishes_and_reports_it() {
    // Вендорский AE в композиции: рендер диагностики нашего AE не отдаёт, показание по умолчанию.
    let (mut step, slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();

    run_with_three_a(&mut step, &mut phone, |_, _| ThreeAReading::default());

    let report = ThreeAReport::of(&slot.take().expect("итог").three_a);
    assert_eq!(report.presence, ThreeAPresence::NoOwnAutoExposure);
    assert_eq!(report.delta.auto_exposure, None);
    assert_eq!(report.delta.engine.results_observed, 0);
}
