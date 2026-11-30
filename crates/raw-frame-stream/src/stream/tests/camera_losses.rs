//! Потери камеры (дыры в метках сенсора) против исчерпаний пула — через публичный API потока.

use std::sync::Arc;

use camera_contract::geometry::PixelSize;
use camera_contract::raw_format::RawFormat;

use super::support::{Rig, latest_wins_config, passport};
use crate::stream::{StandbyBegin, StandbyPromotion, StreamEpoch, ViewfinderPoll};

/// Шаг 30 к/с, нс.
const STEP: i64 = 33_333_333;
/// Метка первого кадра в тестах.
const FIRST: i64 = 1_000_000_000;

/// Кадр с результатом (сразу спаривается) на эпохе `epoch`, затем видоискатель забирает и отпускает
/// его. Возвращает (номер потока, метка) кадра, дошедшего до потребителя.
fn deliver(rig: &Rig, epoch: StreamEpoch, timestamp: i64, millis: u64) -> (u64, i64) {
    rig.producer
        .offer_capture_result(epoch, super::support::result_for(timestamp), rig.at(millis));
    rig.producer.offer_frame(epoch, rig.frame(timestamp), rig.at(millis));
    match rig.stream.viewfinder().poll_for_vsync(rig.at(millis)) {
        ViewfinderPoll::NewFrame(lease) => {
            let seen = (
                lease.passport().sequence.0,
                lease.passport().sensor_timestamp.as_nanos(),
            );
            lease.release_unused();
            seen
        }
        other => panic!("кадр {timestamp} не дошёл до видоискателя: {other:?}"),
    }
}

/// Отдаёт кадры с метками `timestamps` по порядку на эпохе `epoch`.
fn deliver_all(rig: &Rig, epoch: StreamEpoch, timestamps: &[i64]) -> Vec<(u64, i64)> {
    timestamps
        .iter()
        .enumerate()
        .map(|(position, &timestamp)| deliver(rig, epoch, timestamp, position as u64))
        .collect()
}

/// `count` меток ровным шагом `step`, начиная с `from`.
fn steady(from: i64, step: i64, count: i64) -> Vec<i64> {
    (0..count).map(|index| from + index * step).collect()
}

#[test]
fn pool_exhaustion_with_a_delayed_frame_is_not_a_camera_loss() {
    let rig = Rig::new(latest_wins_config());
    // Пять кадров (опора темпа набрана), потом reader упёрся в предел пула (кадр 5 ждёт в очереди
    // reader-а), кадр вернули, и следующий проход отдал отложенный кадр 5 и кадр 6 — со своими метками.
    // Оба судятся по опоре: будь кадр 5 потерян, дыра была бы видна (см. тест ниже).
    let mut delivered = deliver_all(&rig, rig.epoch, &steady(FIRST, STEP, 5));
    rig.producer.note_pool_exhausted(rig.epoch);
    delivered.push(deliver(&rig, rig.epoch, FIRST + 5 * STEP, 40));
    delivered.push(deliver(&rig, rig.epoch, FIRST + 6 * STEP, 41));

    assert_eq!(rig.stream.counters().dropped_pool_exhausted, 1, "исчерпание посчитано");
    assert_eq!(rig.stream.camera_losses().lost_frames, 0, "но это не потеря кадра");
    assert_eq!(rig.stream.camera_losses().gaps, 0);
    // Все семь меток дошли до потребителя, номера потока без дыр.
    let expected: Vec<(u64, i64)> = (0..7).map(|index| (index, FIRST + index as i64 * STEP)).collect();
    assert_eq!(delivered, expected);
}

#[test]
fn the_same_script_with_the_delayed_frame_really_lost_counts_one_camera_loss() {
    let rig = Rig::new(latest_wins_config());
    // Как в тесте выше, но кадр 5 камера так и не отдала: после исчерпания пришёл сразу кадр 6.
    deliver_all(&rig, rig.epoch, &steady(FIRST, STEP, 5));
    rig.producer.note_pool_exhausted(rig.epoch);
    deliver(&rig, rig.epoch, FIRST + 6 * STEP, 41);
    assert_eq!(rig.stream.counters().dropped_pool_exhausted, 1);
    assert_eq!(rig.stream.camera_losses().lost_frames, 1, "настоящая потеря видна");
}

#[test]
fn a_hole_in_sensor_timestamps_counts_every_missing_frame() {
    let rig = Rig::new(latest_wins_config());
    // 6 кадров ровно, потом камера не донесла 2 кадра (дыра в 3 шага), потом ещё 4 ровно.
    let mut timestamps = steady(FIRST, STEP, 6);
    timestamps.extend(steady(FIRST + 8 * STEP, STEP, 4));
    deliver_all(&rig, rig.epoch, &timestamps);

    let losses = rig.stream.camera_losses();
    assert_eq!(losses.lost_frames, 2, "пропущены кадры 6 и 7");
    assert_eq!(losses.gaps, 1);
    // Исчерпаний пула не было — счётчики не смешиваются.
    assert_eq!(rig.stream.counters().dropped_pool_exhausted, 0);
}

#[test]
fn a_smooth_auto_exposure_slowdown_is_not_a_loss() {
    let rig = Rig::new(latest_wins_config());
    // AE плавно удлиняет шаг с 33 до 66 мс (+3 % за кадр): каждый интервал близок к прошлым.
    let mut timestamps = vec![FIRST];
    let mut step = STEP as f64;
    for _ in 0..40 {
        let last = *timestamps.last().expect("есть кадр");
        timestamps.push(last + step as i64);
        step = (step * 1.03).min(2.0 * STEP as f64);
    }
    deliver_all(&rig, rig.epoch, &timestamps);
    assert_eq!(rig.stream.camera_losses().lost_frames, 0);
}

#[test]
fn known_limitation_a_sustained_pace_halving_stops_being_counted_once_the_median_catches_up() {
    // ИЗВЕСТНОЕ ОГРАНИЧЕНИЕ, а не норма (см. док `camera_loss_watch`): счётчик ловит разовые дыры, а не
    // устойчивое падение темпа. 10 кадров при 30 к/с, потом кадры идут вдвое реже на 20 кадров — будь то
    // AE, сменивший темп, или камера, стабильно теряющая каждый второй кадр, поток их не различает.
    let rig = Rig::new(latest_wins_config());
    let mut timestamps = steady(FIRST, STEP, 10);
    let switch_at = *timestamps.last().expect("есть кадр");
    timestamps.extend(steady(switch_at + 2 * STEP, 2 * STEP, 20));
    deliver_all(&rig, rig.epoch, &timestamps[..14]);
    let during_switch = rig.stream.camera_losses().lost_frames;
    deliver_all(&rig, rig.epoch, &timestamps[14..]);
    let total = rig.stream.camera_losses().lost_frames;

    // Пока медиана окна (7) не перешла на новый шаг, посчитано 4 «потери»; дальше — ни одной, хотя темп
    // так и остался вдвое ниже. Падение темпа видно только по самим меткам.
    assert_eq!(during_switch, 4, "до перехода медианы: 4 дыры по одному кадру");
    assert_eq!(
        total, during_switch,
        "после перехода медианы падение темпа больше не считается"
    );
}

#[test]
fn a_pause_of_the_repeating_request_in_the_same_epoch_is_not_a_camera_loss() {
    let rig = Rig::new(latest_wins_config());
    deliver_all(&rig, rig.epoch, &steady(FIRST, STEP, 8));
    // Пауза потока (вход в настройки): запрос остановлен, хвост из двух кадров ещё пришёл, через 30 с
    // запрос снова пошёл — та же сессия, тот же reader, та же эпоха.
    rig.producer.note_repeating_request_stopped(rig.epoch);
    deliver_all(&rig, rig.epoch, &steady(FIRST + 8 * STEP, STEP, 2));
    rig.producer.note_repeating_request_resumed(rig.epoch);
    let resumed = FIRST + 30_000_000_000;
    deliver_all(&rig, rig.epoch, &steady(resumed, STEP, 6));
    assert_eq!(rig.stream.camera_losses().lost_frames, 0, "пауза — не потеря");
    assert_eq!(rig.stream.camera_losses().gaps, 0);

    // Настоящая дыра после возобновления (опора уже набрана) — считается.
    deliver(&rig, rig.epoch, resumed + 7 * STEP, 50);
    assert_eq!(rig.stream.camera_losses().lost_frames, 1);
}

#[test]
fn without_the_pause_signal_the_same_pause_would_count_hundreds_of_losses() {
    // Контроль к тесту выше: без сигнала владельца запроса пауза в 30 с — это «дыра» в ~900 кадров.
    let rig = Rig::new(latest_wins_config());
    deliver_all(&rig, rig.epoch, &steady(FIRST, STEP, 8));
    deliver_all(&rig, rig.epoch, &steady(FIRST + 30_000_000_000, STEP, 2));
    assert!(rig.stream.camera_losses().lost_frames > 800);
}

#[test]
fn a_pause_signal_for_a_standby_epoch_does_not_touch_the_shown_pace() {
    let rig = Rig::new(latest_wins_config());
    deliver_all(&rig, rig.epoch, &steady(FIRST, STEP, 6));
    let standby = match rig
        .producer
        .begin_standby_stream(Arc::new(passport(RawFormat::Raw10, PixelSize::new(4096, 3072))))
    {
        StandbyBegin::Started(start) => start.epoch,
        other => panic!("тёплая эпоха должна начаться: {other:?}"),
    };
    // Тёплая камера остановила свой запрос: показываемая опора продолжает судить свои кадры.
    rig.producer.note_repeating_request_stopped(standby);
    deliver(&rig, rig.epoch, FIRST + 7 * STEP, 10);
    assert_eq!(
        rig.stream.camera_losses().lost_frames,
        1,
        "дыра показываемой эпохи видна"
    );
}

#[test]
fn each_delivered_lease_says_how_many_frames_the_camera_lost_right_before_it() {
    let rig = Rig::new(latest_wins_config());
    let mut timestamps = steady(FIRST, STEP, 5);
    timestamps.push(FIRST + 6 * STEP);
    timestamps.push(FIRST + 7 * STEP);
    let mut seen = Vec::new();
    for (position, timestamp) in timestamps.iter().enumerate() {
        rig.producer.offer_capture_result(
            rig.epoch,
            super::support::result_for(*timestamp),
            rig.at(position as u64),
        );
        rig.producer
            .offer_frame(rig.epoch, rig.frame(*timestamp), rig.at(position as u64));
        match rig.stream.viewfinder().poll_for_vsync(rig.at(position as u64)) {
            ViewfinderPoll::NewFrame(lease) => {
                seen.push(lease.camera_loss_before());
                lease.release_unused();
            }
            other => panic!("кадр {timestamp} не дошёл: {other:?}"),
        }
    }
    use crate::CameraLossBeforeFrame::{Lost, NotJudged, OnPace};
    assert_eq!(
        seen,
        vec![
            NotJudged,
            NotJudged,
            NotJudged,
            NotJudged,
            OnPace,
            Lost { frames: 1 },
            OnPace
        ]
    );
}

#[test]
fn a_new_epoch_restarts_the_pace_reference_but_keeps_the_count() {
    let mut rig = Rig::new(latest_wins_config());
    let mut timestamps = steady(FIRST, STEP, 6);
    timestamps.extend(steady(FIRST + 8 * STEP, STEP, 2));
    deliver_all(&rig, rig.epoch, &timestamps);
    assert_eq!(rig.stream.camera_losses().lost_frames, 2);

    // Перезапуск потока: новая сессия начинается через секунду и с другим темпом (60 к/с). Ни пауза между
    // эпохами, ни смена темпа потерей не считаются, а уже посчитанные потери не обнуляются.
    rig.restart();
    let later = FIRST + 2_000_000_000;
    deliver_all(&rig, rig.epoch, &steady(later, STEP / 2, 10));
    assert_eq!(
        rig.stream.camera_losses().lost_frames,
        2,
        "счёт монотонен, новых потерь нет"
    );

    // Опора новой эпохи — её собственный темп: дыра в 60 к/с видна (пропущен 1 кадр).
    deliver_all(&rig, rig.epoch, &[later + 11 * (STEP / 2)]);
    assert_eq!(rig.stream.camera_losses().lost_frames, 3);
}

#[test]
fn promoting_a_standby_camera_restarts_the_pace_reference() {
    let rig = Rig::new(latest_wins_config());
    deliver_all(&rig, rig.epoch, &steady(FIRST, STEP, 6));
    let standby = match rig
        .producer
        .begin_standby_stream(Arc::new(passport(RawFormat::Raw10, PixelSize::new(4096, 3072))))
    {
        StandbyBegin::Started(start) => start.epoch,
        other => panic!("тёплая эпоха должна начаться: {other:?}"),
    };
    // Кадры тёплой эпохи (вторая камера, свои метки и свой темп 15 к/с) показываемую опору не трогают.
    for timestamp in steady(FIRST + 5_000_000, 2 * STEP, 3) {
        rig.producer.offer_frame(standby, rig.frame(timestamp), rig.at(0));
    }
    assert!(matches!(
        rig.producer.promote_standby(standby),
        StandbyPromotion::Promoted { .. }
    ));
    // После обмена показываемой стала вторая камера с темпом 15 к/с: это её опора, а не опора первой.
    let after = FIRST + 400_000_000;
    deliver_all(&rig, standby, &steady(after, 2 * STEP, 10));
    assert_eq!(rig.stream.camera_losses().lost_frames, 0);
}

#[test]
fn frames_of_a_stale_epoch_do_not_disturb_the_pace() {
    let mut rig = Rig::new(latest_wins_config());
    let old_epoch = rig.epoch;
    rig.restart();
    deliver_all(&rig, rig.epoch, &steady(FIRST, STEP, 5));
    // Опоздавший кадр прошлой сессии с далёкой меткой отпускается как устаревший и опору не сбивает.
    rig.producer
        .offer_frame(old_epoch, rig.frame(FIRST + 50 * STEP), rig.at(10));
    deliver_all(&rig, rig.epoch, &steady(FIRST + 5 * STEP, STEP, 5));
    assert_eq!(rig.stream.camera_losses().lost_frames, 0);
    assert_eq!(rig.stream.counters().stale_epoch_frames, 1);
}
