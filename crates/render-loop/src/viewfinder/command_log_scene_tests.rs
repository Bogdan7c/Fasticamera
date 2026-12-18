//! Журнал команд видеопробы: ответы и события границы RAW-сцены (sim-04).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в тестах падение — сигнал провала"
)]

use super::{
    SceneFrameStamp, SceneMemoryResetEvent, SceneRequestId, SceneSecondaryResetEvent, SceneStateMismatch,
    SecondaryResetTiming, VideoProbeCommandKind, VideoProbeCommandLog, VideoProbeCommandOutcome,
};

fn reset_event(request: u64) -> SceneMemoryResetEvent {
    SceneMemoryResetEvent {
        request: SceneRequestId(request),
        from_sequence: 30,
        frame: SceneFrameStamp {
            sequence: 30,
            sensor_timestamp_ns: 500,
        },
        owners: Vec::new(),
    }
}

/// Событие сброса сцены приходит позже ответа на команду: оно не затирает ни `last`, ни ответ о границе, не
/// попадает в счётчики исходов команд и лежит в собственном поле.
#[test]
fn the_scene_reset_event_is_kept_apart_from_command_answers() {
    let mut log = VideoProbeCommandLog::default();
    let armed = VideoProbeCommandOutcome::SceneBoundaryArmed {
        request: SceneRequestId(7),
        from_sequence: 30,
    };
    log.note(VideoProbeCommandKind::SceneBoundary, armed.clone());
    log.note(VideoProbeCommandKind::SetViewAssist, VideoProbeCommandOutcome::Applied);
    let applied_before_event = log.applied;

    log.note(
        VideoProbeCommandKind::SceneBoundary,
        VideoProbeCommandOutcome::SceneMemoryReset(reset_event(7)),
    );

    assert_eq!(log.last_scene_memory_reset, Some(reset_event(7)));
    assert_eq!(log.scene_memory_resets, 1);
    assert_eq!(log.last_scene_boundary, Some(armed), "ответ о границе остался ответом");
    assert_eq!(
        log.last.as_ref().map(|record| record.kind),
        Some(VideoProbeCommandKind::SetViewAssist),
        "событие не заняло `last`"
    );
    assert_eq!(log.applied, applied_before_event, "событие не командный исход");
}

/// Ответы границы считаются раздельно: взведена — применена, опоздала — своим счётчиком, несовпадение состояния — отказ.
#[test]
fn scene_boundary_answers_are_counted_apart() {
    let mut log = VideoProbeCommandLog::default();
    log.note(
        VideoProbeCommandKind::SceneBoundary,
        VideoProbeCommandOutcome::SceneBoundaryArmed {
            request: SceneRequestId(1),
            from_sequence: 10,
        },
    );
    log.note(
        VideoProbeCommandKind::SceneBoundary,
        VideoProbeCommandOutcome::SceneBoundaryAlreadyPast {
            request: SceneRequestId(2),
            last_processed: 12,
        },
    );
    log.note(
        VideoProbeCommandKind::SceneFinished,
        VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::NoSceneToFinish),
    );
    assert_eq!(
        (log.applied, log.scene_boundaries_already_past, log.rejected),
        (1, 1, 1)
    );
    assert_eq!(
        log.last_scene_boundary,
        Some(VideoProbeCommandOutcome::SceneBoundaryAlreadyPast {
            request: SceneRequestId(2),
            last_processed: 12
        }),
        "ответ на `SceneFinished` ответом о границе не становится"
    );
}

/// Событие второй камеры лежит в своём поле и не затирает ни событие основной, ни ответы команд; считается вместе с ним.
#[test]
fn the_secondary_reset_event_has_its_own_field_and_does_not_overwrite_the_main_one() {
    let mut log = VideoProbeCommandLog::default();
    log.note(
        VideoProbeCommandKind::SceneBoundary,
        VideoProbeCommandOutcome::SceneMemoryReset(reset_event(7)),
    );
    log.note(VideoProbeCommandKind::SetViewAssist, VideoProbeCommandOutcome::Applied);
    let applied_before_event = log.applied;
    let secondary = SceneSecondaryResetEvent {
        request: SceneRequestId(7),
        boundary_sensor_timestamp_ns: 500,
        frame: SceneFrameStamp {
            sequence: 3,
            sensor_timestamp_ns: 520,
        },
        timing: SecondaryResetTiming::BeforeFirstSceneFrame,
        owners: Vec::new(),
    };

    log.note(
        VideoProbeCommandKind::SceneBoundary,
        VideoProbeCommandOutcome::SceneSecondaryMemoryReset(secondary.clone()),
    );

    assert_eq!(log.last_scene_secondary_memory_reset, Some(secondary));
    assert_eq!(
        log.last_scene_memory_reset,
        Some(reset_event(7)),
        "событие основной цело"
    );
    assert_eq!(log.scene_memory_resets, 2);
    assert_eq!(log.applied, applied_before_event, "событие не командный исход");
    assert_eq!(
        log.last.as_ref().map(|record| record.kind),
        Some(VideoProbeCommandKind::SetViewAssist),
        "событие не заняло `last`"
    );
}
