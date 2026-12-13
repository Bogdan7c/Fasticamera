//! Тесты раздела `denoiser` шага записи `video-budget`: снимки счётчиков шумодава на нажатии `Record`, перед `Stop` и
//! на сохранении файла. Стенд (`Phone`, `step_with`, `settings`) общий с `video_budget_record_tests`.

use super::super::super::video_budget_denoiser::{DenoiserPresence, DenoiserReading, DenoiserReport};
use super::super::super::video_budget_test_support::denoiser_reading;
use super::*;

/// Прогоняет запись до конца; `reading_at` по числу нажатий затвора и номеру тика отдаёт показание шумодава, которое
/// «телефон» кладёт в статус перед опросом шага.
fn run_with_denoiser(
    step: &mut BudgetRecord,
    phone: &mut Phone,
    mut reading_at: impl FnMut(usize, u64) -> DenoiserReading,
) {
    for tick in 0..400_u64 {
        let reading = reading_at(phone.shutter_taps, tick);
        phone.measure().denoiser = reading;
        let poll = phone.tick(step);
        if poll != Poll::Wait {
            assert!(matches!(poll, Poll::Done(_)), "{poll:?}");
            return;
        }
    }
    panic!("шаг не завершился за 400 тиков");
}

#[test]
fn the_denoiser_counters_are_snapshotted_at_the_press_before_stop_and_at_the_saved_file() {
    let (mut step, slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();
    let mut folded_at_press = 0_u64;

    run_with_denoiser(&mut step, &mut phone, |taps, tick| {
        let folded = match taps {
            // До нажатия счётчик растёт: накопленное раньше в запись не попадает; последнее значение — на тике нажатия.
            0 => {
                folded_at_press = 1_000 + tick;
                folded_at_press
            }
            // Идёт запись: +50 кадров; значение перед остановкой.
            1 => folded_at_press + 50,
            // Хвост стопа дописал ещё 4 кадра к моменту, когда файл сохранён.
            _ => folded_at_press + 54,
        };
        let mut counters = [0_u64; 10];
        counters[0] = folded; // сложенные кадры
        counters[8] = folded / 100; // переключения плана зума живут своей жизнью
        denoiser_reading(counters)
    });

    let window = slot.take().expect("шаг положил итог").denoiser;
    assert_eq!(
        window.before.counters.frames_folded, folded_at_press,
        "база взята в тик нажатия Record"
    );
    assert_eq!(
        window.at_stop.counters.frames_folded,
        folded_at_press + 50,
        "снимок перед остановкой"
    );
    assert_eq!(
        window.after.counters.frames_folded,
        folded_at_press + 54,
        "снимок на сохранении файла"
    );
    let report = DenoiserReport::of(&window);
    assert_eq!(report.presence, DenoiserPresence::Active);
    assert_eq!(report.delta.frames_folded, 54, "в окно не вошло накопленное до Record");
    assert_eq!(report.delta_until_stop.frames_folded, 50);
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
fn a_recording_without_a_denoiser_finishes_and_reports_no_denoiser() {
    // Шумодав выключен: рендер отдаёт показание «по умолчанию» (режим Off, счётчики нулевые, пробы плана зума нет).
    let (mut step, slot) = step_with(settings(1_000, &[], &[]));
    let mut phone = Phone::new();

    run_with_denoiser(&mut step, &mut phone, |_, _| DenoiserReading::default());

    let report = DenoiserReport::of(&slot.take().expect("итог").denoiser);
    assert_eq!(report.presence, DenoiserPresence::NoDenoiser);
    assert!(!report.before.zoom_plan_present, "честно: плана зума не было");
    assert!(!report.counters_restarted);
}
