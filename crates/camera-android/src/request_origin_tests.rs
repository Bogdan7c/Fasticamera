use camera_contract::control::ExposureBias;
use camera_contract::three_a::{BurstId, PointRequestId};

use super::*;

fn trigger(request: u64) -> RequestOrigin {
    RequestOrigin::FocusTrigger {
        request: PointRequestId(request),
    }
}

fn table(one_shot_requests: usize, repeating_requests: usize) -> RequestOriginTable {
    RequestOriginTable::new(OriginTableCapacity {
        one_shot_requests,
        repeating_requests,
    })
}

/// Повторяющийся запрос, принятый NDK: запись до отправки и принятие после успеха (как `set_repeating_request`).
fn install_repeating(table: &RequestOriginTable, stamp: ExposureStamp) -> (RequestKey, RepeatingCommit) {
    let key = table.begin_repeating(stamp);
    (key, table.commit_repeating(key))
}

/// Метка «наш AE, компенсация `ev`».
fn at_ev(ev: f32) -> ExposureStamp {
    ExposureStamp::FromTarget {
        compensation: ExposureBias::from_ev(ev).expect("конечная компенсация"),
    }
}

#[test]
fn a_repeating_key_resolves_as_repeating_and_returns_its_own_stamp() {
    let table = table(4, 4);
    let (repeating, _) = install_repeating(&table, at_ev(-1.0));
    assert_eq!(
        table.resolve(repeating.as_raw()),
        OriginLookup::Known(RequestOrigin::Repeating)
    );
    assert_eq!(
        table.exposure_stamp(repeating.as_raw()),
        FrameExposureStamp::echoed(at_ev(-1.0))
    );
    assert_eq!(table.pending(), 0, "повторяющийся не считается ждущим разовым");
}

#[test]
fn frames_of_a_replaced_repeating_request_keep_its_stamp_while_the_new_one_has_its_own() {
    // Смена EV: кадры старого запроса ещё в пути (отставание 7–8 кадров) и обязаны нести старую метку.
    let table = table(4, 4);
    let (before, _) = install_repeating(&table, at_ev(0.0));
    let (after, _) = install_repeating(&table, at_ev(-1.0));
    assert_ne!(before, after);
    assert_eq!(
        table.exposure_stamp(before.as_raw()),
        FrameExposureStamp::echoed(at_ev(0.0))
    );
    assert_eq!(
        table.exposure_stamp(after.as_raw()),
        FrameExposureStamp::echoed(at_ev(-1.0))
    );
}

#[test]
fn an_evicted_repeating_request_stays_repeating_but_loses_its_stamp_and_the_current_one_never_does() {
    let table = table(4, 2);
    let (oldest, oldest_commit) = install_repeating(&table, at_ev(1.0));
    let (middle, middle_commit) = install_repeating(&table, at_ev(0.0));
    assert_eq!((oldest_commit.evicted, middle_commit.evicted), (0, 0));
    let (current, current_commit) = install_repeating(&table, at_ev(-1.0));
    assert_eq!(current_commit.evicted, 1, "переполнение названо");
    assert_eq!(
        table.resolve(oldest.as_raw()),
        OriginLookup::Known(RequestOrigin::Repeating),
        "происхождение читается из ключа"
    );
    assert_eq!(table.exposure_stamp(oldest.as_raw()), FrameExposureStamp::Lost);
    assert_eq!(
        table.exposure_stamp(middle.as_raw()),
        FrameExposureStamp::echoed(at_ev(0.0))
    );
    assert_eq!(
        table.exposure_stamp(current.as_raw()),
        FrameExposureStamp::echoed(at_ev(-1.0))
    );
}

#[test]
fn a_failed_send_withdraws_only_its_own_record_and_the_running_request_stays_current() {
    // Отправка не удалась: запроса нет, а идущий остаётся текущим — его кадры не «заменённые» и не теряют метку,
    // даже при ёмкости 1 (запись не вытесняет никого до принятия).
    let table = table(4, 1);
    let (running, _) = install_repeating(&table, at_ev(0.0));
    let failed = table.begin_repeating(at_ev(-1.0));
    table.withdraw_repeating(failed);
    assert_eq!(table.exposure_stamp(failed.as_raw()), FrameExposureStamp::Lost);
    assert_eq!(
        table.exposure_stamp(running.as_raw()),
        FrameExposureStamp::echoed(at_ev(0.0)),
        "идущий запрос не вытеснен неудачной попыткой"
    );
    assert_eq!(
        table.note_repeating_result(running.as_raw()),
        RepeatingResultAge::Current
    );
}

#[test]
fn a_frame_arriving_before_the_send_returns_already_has_its_stamp() {
    // Колбэк на потоке looper-а может опередить возврат вызова отправки: запись есть уже до принятия.
    let table = table(4, 4);
    let key = table.begin_repeating(at_ev(-2.0));
    assert_eq!(
        table.exposure_stamp(key.as_raw()),
        FrameExposureStamp::echoed(at_ev(-2.0))
    );
    assert_eq!(table.commit_repeating(key).evicted, 0);
}

#[test]
fn zero_repeating_capacity_still_keeps_the_current_stamp() {
    let table = table(4, 0);
    install_repeating(&table, at_ev(2.0));
    let (current, _) = install_repeating(&table, at_ev(-2.0));
    assert_eq!(
        table.exposure_stamp(current.as_raw()),
        FrameExposureStamp::echoed(at_ev(-2.0))
    );
}

#[test]
fn settling_a_repeating_key_keeps_its_stamp_for_the_next_frames() {
    // `settle` зовётся на КАЖДОМ результате; повторяющийся даёт много результатов.
    let table = table(4, 4);
    let (repeating, _) = install_repeating(&table, at_ev(-1.0));
    table.settle(repeating.as_raw());
    assert_eq!(
        table.exposure_stamp(repeating.as_raw()),
        FrameExposureStamp::echoed(at_ev(-1.0))
    );
}

#[test]
fn null_context_is_not_mistaken_for_the_repeating_request_and_has_no_stamp() {
    let table = table(4, 4);
    install_repeating(&table, at_ev(0.0));
    let lookup = table.resolve(0);
    assert_eq!(lookup, OriginLookup::NoContext);
    assert_eq!(lookup.origin(), RequestOrigin::Unknown);
    assert_eq!(
        table.exposure_stamp(0),
        FrameExposureStamp::Lost,
        "метку текущего не подставляем"
    );
}

#[test]
fn registered_one_shot_requests_resolve_to_their_own_origin_and_stamp_with_distinct_keys() {
    let table = table(8, 4);
    let first = table.register(
        RequestOrigin::Burst {
            burst: BurstId(3),
            index: 0,
        },
        ExposureStamp::Explicit,
    );
    let second = table.register(
        RequestOrigin::Burst {
            burst: BurstId(3),
            index: 1,
        },
        ExposureStamp::Explicit,
    );
    let tap = table.register(trigger(9), at_ev(-1.0));
    assert_ne!(first.key, second.key);
    assert_ne!(second.key, tap.key);
    assert_eq!(
        table.resolve(second.key.as_raw()),
        OriginLookup::Known(RequestOrigin::Burst {
            burst: BurstId(3),
            index: 1
        })
    );
    assert_eq!(table.resolve(tap.key.as_raw()), OriginLookup::Known(trigger(9)));
    assert_eq!(
        table.exposure_stamp(tap.key.as_raw()),
        FrameExposureStamp::echoed(at_ev(-1.0))
    );
    assert_eq!(
        table.exposure_stamp(first.key.as_raw()),
        FrameExposureStamp::echoed(ExposureStamp::Explicit)
    );
    assert!(first.key.as_raw() >= FIRST_ONE_SHOT_KEY, "0 зарезервирован");
    assert!(!is_repeating_key(first.key.as_raw()), "разовый ключ без старшего бита");
}

#[test]
fn settle_removes_only_that_request_and_a_second_settle_is_harmless() {
    let table = table(8, 4);
    let (repeating, _) = install_repeating(&table, at_ev(0.0));
    let first = table.register(trigger(1), at_ev(0.0));
    let second = table.register(trigger(2), at_ev(0.0));
    table.settle(first.key.as_raw());
    assert_eq!(table.resolve(first.key.as_raw()), OriginLookup::Unregistered);
    assert_eq!(table.exposure_stamp(first.key.as_raw()), FrameExposureStamp::Lost);
    assert_eq!(table.resolve(second.key.as_raw()), OriginLookup::Known(trigger(2)));
    table.settle(first.key.as_raw());
    table.settle(0);
    table.settle(repeating.as_raw());
    assert_eq!(table.pending(), 1, "лишние снятия ничего не задели");
    assert_eq!(
        table.exposure_stamp(repeating.as_raw()),
        FrameExposureStamp::echoed(at_ev(0.0))
    );
}

#[test]
fn failed_submit_unregisters_the_key() {
    let table = table(8, 4);
    let registration = table.register(trigger(5), ExposureStamp::Explicit);
    table.unregister(registration.key);
    assert_eq!(table.resolve(registration.key.as_raw()), OriginLookup::Unregistered);
    assert_eq!(table.pending(), 0);
}

#[test]
fn full_table_evicts_the_oldest_and_says_so() {
    let table = table(2, 4);
    let oldest = table.register(trigger(1), ExposureStamp::Explicit);
    let middle = table.register(trigger(2), ExposureStamp::Explicit);
    assert!(!oldest.evicted_oldest && !middle.evicted_oldest);
    let newest = table.register(trigger(3), ExposureStamp::Explicit);
    assert!(newest.evicted_oldest);
    assert_eq!(table.resolve(oldest.key.as_raw()), OriginLookup::Unregistered);
    assert_eq!(table.resolve(oldest.key.as_raw()).origin(), RequestOrigin::Unknown);
    assert_eq!(table.resolve(middle.key.as_raw()), OriginLookup::Known(trigger(2)));
    assert_eq!(table.resolve(newest.key.as_raw()), OriginLookup::Known(trigger(3)));
    assert_eq!(table.pending(), 2);
}

#[test]
fn one_shot_eviction_does_not_touch_repeating_stamps() {
    let table = table(1, 4);
    let (repeating, _) = install_repeating(&table, at_ev(-1.0));
    table.register(trigger(1), ExposureStamp::Explicit);
    table.register(trigger(2), ExposureStamp::Explicit);
    assert_eq!(
        table.exposure_stamp(repeating.as_raw()),
        FrameExposureStamp::echoed(at_ev(-1.0))
    );
}

#[test]
fn unknown_key_is_unregistered_not_repeating() {
    let table = table(2, 2);
    assert_eq!(table.resolve(12345), OriginLookup::Unregistered);
    assert_eq!(table.exposure_stamp(12345), FrameExposureStamp::Lost);
}

#[test]
fn zero_capacity_still_keeps_the_latest_request() {
    let table = table(0, 0);
    let only = table.register(trigger(1), ExposureStamp::Explicit);
    assert_eq!(table.resolve(only.key.as_raw()), OriginLookup::Known(trigger(1)));
}

#[test]
fn key_counters_wrap_without_crossing_into_the_other_kind_or_null() {
    let last_one_shot = REPEATING_KEY_FLAG - 1;
    assert_eq!(next_one_shot_key(last_one_shot), FIRST_ONE_SHOT_KEY);
    assert_eq!(next_one_shot_key(usize::MAX), FIRST_ONE_SHOT_KEY);
    assert_eq!(next_repeating_number(REPEATING_KEY_FLAG - 1), 1);
    assert_eq!(next_one_shot_key(41), 42);
    assert_eq!(next_repeating_number(41), 42);
}

#[test]
fn flash_still_origin_resolves_by_its_shot_and_is_settled_like_any_one_shot() {
    use camera_contract::flash::FlashShotId;

    let table = table(4, 4);
    let first = table.register(
        RequestOrigin::FlashStill { shot: FlashShotId(7) },
        ExposureStamp::Explicit,
    );
    let second = table.register(
        RequestOrigin::FlashStill { shot: FlashShotId(8) },
        ExposureStamp::Explicit,
    );
    assert_eq!(
        table.resolve(first.key.as_raw()),
        OriginLookup::Known(RequestOrigin::FlashStill { shot: FlashShotId(7) })
    );
    assert_eq!(
        table.resolve(second.key.as_raw()).origin(),
        RequestOrigin::FlashStill { shot: FlashShotId(8) }
    );
    table.settle(first.key.as_raw());
    assert_eq!(table.resolve(first.key.as_raw()), OriginLookup::Unregistered);
    assert_eq!(table.pending(), 1, "соседний снимок не задет");
}

#[test]
fn results_tell_whether_they_belong_to_the_current_or_a_replaced_repeating_request() {
    let table = table(4, 4);
    let (before, _) = install_repeating(&table, at_ev(0.0));
    assert_eq!(
        table.note_repeating_result(before.as_raw()),
        RepeatingResultAge::Current
    );
    let (after, _) = install_repeating(&table, at_ev(-1.0));
    assert_eq!(
        table.note_repeating_result(before.as_raw()),
        RepeatingResultAge::Replaced {
            first: true,
            stamp: at_ev(0.0)
        },
        "первый отставший кадр — со своей прежней меткой"
    );
    assert_eq!(
        table.note_repeating_result(before.as_raw()),
        RepeatingResultAge::Replaced {
            first: false,
            stamp: at_ev(0.0)
        }
    );
    assert_eq!(table.note_repeating_result(after.as_raw()), RepeatingResultAge::Current);
    let one_shot = table.register(trigger(1), ExposureStamp::Explicit);
    assert_eq!(
        table.note_repeating_result(one_shot.key.as_raw()),
        RepeatingResultAge::NotTracked
    );
    assert_eq!(table.note_repeating_result(0), RepeatingResultAge::NotTracked);
}
