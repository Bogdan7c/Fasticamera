//! Тесты раздела `stabilizer` шага записи `video-budget`: снимки счётчиков стабилизатора на нажатии `Record`, перед
//! `Stop` и на сохранении файла. Стенд (`Phone`, `step_with`, `settings`) общий с `video_budget_record_tests`.

use super::super::super::video_budget_stabilizer::{
    StabilizerCounters, StabilizerPresence, StabilizerReading, StabilizerReport,
};
use super::*;

/// Прогоняет запись до конца; `counters_at` по числу нажатий затвора и номеру тика отдаёт показание стабилизатора,
/// которое «телефон» кладёт в статус перед опросом шага.
fn run_with_stabilizer(
    step: &mut BudgetRecord,
    phone: &mut Phone,
    mut reading_at: impl FnMut(usize, u64) -> StabilizerReading,
) {
    for tick in 0..400_u64 {
        let reading = reading_at(phone.shutter_taps, tick);
        phone.measure().stabilizer = reading;
        let poll = phone.tick(step);
        if poll != Poll::Wait {
            assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
            return;
        }
    }
    panic!("шаг не завершился за 400 тиков");
}

#[test]
fn the_stabilizer_counters_are_snapshotted_at_the_press_before_stop_and_at_the_saved_file() {
    let (mut step, slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();
    let mut value_at_press = 0_u64;

    run_with_stabilizer(&mut step, &mut phone, |taps, tick| {
        let degraded = match taps {
            // До нажатия счётчик растёт: накопленное раньше в запись не попадает; последнее значение — на тике нажатия.
            0 => {
                value_at_press = 100 + tick;
                value_at_press
            }
            // Идёт запись: +5 кадров; значение перед остановкой.
            1 => value_at_press + 5,
            // Хвост стопа дописал ещё 3 кадра к моменту, когда файл сохранён.
            _ => value_at_press + 8,
        };
        StabilizerReading {
            active: true,
            counters: StabilizerCounters {
                degraded_frames: degraded,
                frames_at_bounds_limit: degraded * 2,
                ..StabilizerCounters::default()
            },
        }
    });

    let window = slot.take().expect("шаг положил итог").stabilizer;
    assert_eq!(
        window.before.counters.degraded_frames, value_at_press,
        "база взята в тик нажатия Record"
    );
    assert_eq!(
        window.at_stop.counters.degraded_frames,
        value_at_press + 5,
        "снимок перед остановкой"
    );
    assert_eq!(
        window.after.counters.degraded_frames,
        value_at_press + 8,
        "снимок на сохранении файла"
    );
    let report = StabilizerReport::of(&window);
    assert_eq!(report.presence, StabilizerPresence::Active);
    assert_eq!(report.delta.degraded_frames, 8, "в окно не вошло накопленное до Record");
    assert_eq!(report.delta_until_stop.degraded_frames, 5);
    assert_eq!(
        report.delta.frames_at_bounds_limit, 16,
        "другой счётчик считается независимо"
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
fn a_recording_without_a_stabilizer_finishes_and_reports_no_stabilizer() {
    // Режим Off: рендер отдаёт показание по умолчанию (стабилизатора нет, счётчики нулевые).
    let (mut step, slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();

    run_with_stabilizer(&mut step, &mut phone, |_, _| StabilizerReading::default());

    let report = StabilizerReport::of(&slot.take().expect("итог").stabilizer);
    assert_eq!(report.presence, StabilizerPresence::NoStabilizer);
    assert_eq!(report.delta, StabilizerCounters::default());
    assert!(!report.counters_restarted);
}
