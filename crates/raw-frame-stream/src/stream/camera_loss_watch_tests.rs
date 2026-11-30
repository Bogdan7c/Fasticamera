//! Тесты опоры темпа: какие вердикты получает кадр и какие строки лога решаются под замком.

use super::*;

const STEP: i64 = 33_333_333;
const EPOCH: StreamEpoch = StreamEpoch(1);

fn at(nanos: i64) -> SensorTimestamp {
    SensorTimestamp::from_nanos(nanos)
}

/// Наблюдает кадры с метками `timestamps` подряд и возвращает их вердикты.
fn verdicts(watch: &mut CameraLossWatch, epoch: StreamEpoch, timestamps: &[i64]) -> Vec<CadenceVerdict> {
    observations(watch, epoch, timestamps)
        .into_iter()
        .map(|observation| observation.verdict)
        .collect()
}

fn observations(watch: &mut CameraLossWatch, epoch: StreamEpoch, timestamps: &[i64]) -> Vec<Observation> {
    timestamps
        .iter()
        .map(|&timestamp| watch.observe(epoch, at(timestamp)))
        .collect()
}

/// `count` меток ровным шагом `STEP`, начиная с `from`.
fn steady(from: i64, count: i64) -> Vec<i64> {
    (0..count).map(|index| from + index * STEP).collect()
}

#[test]
fn the_pace_is_learned_before_frames_are_judged() {
    let mut watch = CameraLossWatch::default();
    let seen = verdicts(&mut watch, EPOCH, &[0, STEP, 2 * STEP, 3 * STEP, 4 * STEP]);
    assert_eq!(
        seen,
        vec![
            CadenceVerdict::PaceRestarted,
            CadenceVerdict::LearningPace,
            CadenceVerdict::LearningPace,
            CadenceVerdict::LearningPace,
            CadenceVerdict::OnPace,
        ]
    );
}

#[test]
fn a_gap_names_the_missing_frames_and_a_single_gap_does_not_move_the_reference() {
    let mut watch = CameraLossWatch::default();
    verdicts(&mut watch, EPOCH, &[0, STEP, 2 * STEP, 3 * STEP]);
    // Дыра в 4 шага (3 кадра не пришли), затем снова ровно: медиана окна осталась прежней.
    let seen = verdicts(&mut watch, EPOCH, &[7 * STEP, 8 * STEP, 10 * STEP]);
    assert_eq!(
        seen,
        vec![
            CadenceVerdict::Gap { missing_frames: 3 },
            CadenceVerdict::OnPace,
            CadenceVerdict::Gap { missing_frames: 1 },
        ]
    );
}

#[test]
fn verdicts_map_to_what_the_frame_tells_its_consumer() {
    assert_eq!(
        CadenceVerdict::Gap { missing_frames: 3 }.loss_before_frame(),
        CameraLossBeforeFrame::Lost { frames: 3 }
    );
    assert_eq!(
        CadenceVerdict::OnPace.loss_before_frame(),
        CameraLossBeforeFrame::OnPace
    );
    for not_judged in [
        CadenceVerdict::PaceRestarted,
        CadenceVerdict::LearningPace,
        CadenceVerdict::NotAfterPrevious,
        CadenceVerdict::RepeatingStopped,
    ] {
        assert_eq!(not_judged.loss_before_frame(), CameraLossBeforeFrame::NotJudged);
        assert_eq!(not_judged.loss_before_frame().lost_frames(), 0);
    }
}

#[test]
fn another_epoch_restarts_the_pace() {
    let mut watch = CameraLossWatch::default();
    verdicts(&mut watch, EPOCH, &[0, STEP, 2 * STEP, 3 * STEP]);
    // Кадр новой эпохи сильно позже: это не дыра, а начало новой опоры.
    assert_eq!(
        watch.observe(StreamEpoch(2), at(100 * STEP)).verdict,
        CadenceVerdict::PaceRestarted
    );
    assert_eq!(
        watch.observe(StreamEpoch(2), at(102 * STEP)).verdict,
        CadenceVerdict::LearningPace,
        "старое окно не судит новую эпоху"
    );
}

#[test]
fn a_timestamp_not_after_the_previous_restarts_the_pace_without_counting() {
    let mut watch = CameraLossWatch::default();
    verdicts(&mut watch, EPOCH, &[0, STEP, 2 * STEP, 3 * STEP]);
    assert_eq!(
        watch.observe(EPOCH, at(3 * STEP)).verdict,
        CadenceVerdict::NotAfterPrevious
    );
    assert_eq!(watch.observe(EPOCH, at(STEP)).verdict, CadenceVerdict::NotAfterPrevious);
    // Опора начата заново с последнего кадра: следующий интервал только учится.
    assert_eq!(watch.observe(EPOCH, at(2 * STEP)).verdict, CadenceVerdict::LearningPace);
}

#[test]
fn a_pause_with_a_tail_of_frames_in_flight_is_not_judged_and_the_pace_restarts_on_resume() {
    let mut watch = CameraLossWatch::default();
    verdicts(&mut watch, EPOCH, &steady(0, 8));
    // Запрос остановлен; камера ещё отдаёт 5 кадров, что были в пути (больше, чем нужно для опоры).
    assert_eq!(watch.repeating_request_stopped(EPOCH), None, "дыр не было — итога нет");
    let tail = verdicts(&mut watch, EPOCH, &steady(8 * STEP, 5));
    assert!(tail.iter().all(|verdict| *verdict == CadenceVerdict::RepeatingStopped));
    // Пауза 10 с, запрос снова пошёл: первый кадр — начало новой опоры, а не дыра в 300 кадров.
    assert_eq!(watch.repeating_request_resumed(EPOCH), None);
    let resumed = 13 * STEP + 10_000_000_000;
    let after_resume = verdicts(&mut watch, EPOCH, &steady(resumed, 5));
    assert_eq!(
        after_resume,
        vec![
            CadenceVerdict::PaceRestarted,
            CadenceVerdict::LearningPace,
            CadenceVerdict::LearningPace,
            CadenceVerdict::LearningPace,
            CadenceVerdict::OnPace,
        ]
    );
    // Настоящая дыра после набора новой опоры — считается.
    assert_eq!(
        watch.observe(EPOCH, at(resumed + 6 * STEP)).verdict,
        CadenceVerdict::Gap { missing_frames: 1 }
    );
}

#[test]
fn a_tail_frame_arriving_after_resume_is_absorbed_by_learning() {
    let mut watch = CameraLossWatch::default();
    verdicts(&mut watch, EPOCH, &steady(0, 8));
    watch.repeating_request_stopped(EPOCH);
    // Короткая пауза: последний кадр в пути пришёл уже после возобновления, потом — кадры нового запроса
    // через 2 с. Интервал «длиной в паузу» попадает в набор опоры и не судится; медиана трёх его не видит.
    watch.repeating_request_resumed(EPOCH);
    let resumed = 2_000_000_000;
    let mut timestamps = vec![8 * STEP];
    timestamps.extend(steady(resumed, 6));
    let seen = verdicts(&mut watch, EPOCH, &timestamps);
    assert!(
        !seen.iter().any(|verdict| matches!(verdict, CadenceVerdict::Gap { .. })),
        "{seen:?}"
    );
    assert_eq!(seen.last(), Some(&CadenceVerdict::OnPace));
}

#[test]
fn only_the_first_gap_of_a_run_is_logged_and_the_run_ends_with_a_summary() {
    let mut watch = CameraLossWatch::default();
    verdicts(&mut watch, EPOCH, &steady(0, 8));
    // Три дыры подряд по одному кадру: строка лога — только на первую.
    let gaps = observations(&mut watch, EPOCH, &[9 * STEP, 11 * STEP, 13 * STEP]);
    let logs: Vec<_> = gaps.iter().map(|observation| observation.log).collect();
    assert_eq!(
        logs,
        vec![
            Some(CameraLossLogEvent::FirstGap {
                missing_frames: 1,
                timestamp: at(9 * STEP)
            }),
            None,
            None,
        ]
    );
    // Конец отрезка (остановка запроса) — итог всех дыр отрезка.
    assert_eq!(
        watch.repeating_request_stopped(EPOCH),
        Some(CameraLossLogEvent::RunSummary {
            gaps: 3,
            lost_frames: 3
        })
    );
    // Новый отрезок начинается без долгов: следующая дыра снова «первая».
    watch.repeating_request_resumed(EPOCH);
    verdicts(&mut watch, EPOCH, &steady(100 * STEP, 5));
    assert_eq!(
        watch.observe(EPOCH, at(106 * STEP)).log,
        Some(CameraLossLogEvent::FirstGap {
            missing_frames: 1,
            timestamp: at(106 * STEP)
        })
    );
}

#[test]
fn a_new_epoch_closes_the_previous_run_with_a_summary() {
    let mut watch = CameraLossWatch::default();
    verdicts(&mut watch, EPOCH, &steady(0, 6));
    watch.observe(EPOCH, at(9 * STEP));
    assert_eq!(
        watch.observe(StreamEpoch(2), at(0)).log,
        Some(CameraLossLogEvent::RunSummary {
            gaps: 1,
            lost_frames: 3
        })
    );
}
