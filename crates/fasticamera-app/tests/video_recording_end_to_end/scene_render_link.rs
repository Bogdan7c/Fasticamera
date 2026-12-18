//! Настоящая связь службы сцены с рендером (`RenderStatusLink`) над подделкой рендера: команды доходят ящиком, ответы
//! читаются из статуса и узнаются по номеру запроса, а отказы без номера — по росту счётчика (E98, E99).
//!
//! Подделка по умолчанию на любую команду пишет «принято» (`Applied`): для связи это «старый или чужой ответ», который
//! нельзя принять за ответ на границу. Настоящие ответы рендера тесты записывают в статус сами.

use std::sync::Arc;

use camera_contract::frame_passport::FrameSequence;
use fasticamera::scene_recording::{BoundaryAnswer, RenderLinkError, RenderStatusLink, SceneRenderLink};
use render_loop::viewfinder::{
    SceneFrameStamp, SceneMemoryOwner, SceneMemoryResetEvent, SceneOwnerReset, SceneRequestId,
    SceneSecondaryResetEvent, SceneStateMismatch, SecondaryResetTiming, VideoProbeCommandKind,
    VideoProbeCommandOutcome,
};

use super::fakes::{FakeRender, FakeShellPlatform};

const FIRST: SceneRequestId = SceneRequestId(1);
const SECOND: SceneRequestId = SceneRequestId(2);

fn link_over_fake_render() -> (RenderStatusLink, Arc<FakeRender>) {
    let platform = Arc::new(FakeShellPlatform::new(1024 * 1024 * 1024));
    let render = Arc::new(FakeRender::new(platform));
    let link = RenderStatusLink::new(render.clone(), render.clone());
    (link, render)
}

/// Рендер записывает свой ответ в статус, как делает поток рендера после обработки команды.
fn render_answers(render: &FakeRender, outcome: VideoProbeCommandOutcome) {
    render
        .status
        .lock()
        .expect("замок статуса")
        .video_probe_commands
        .note(VideoProbeCommandKind::SceneBoundary, outcome);
}

fn reset_event(request: SceneRequestId, from_sequence: u64) -> SceneMemoryResetEvent {
    let frame = SceneFrameStamp {
        sequence: from_sequence,
        sensor_timestamp_ns: 1_000,
    };
    SceneMemoryResetEvent {
        request,
        from_sequence,
        frame,
        owners: vec![SceneOwnerReset {
            owner: SceneMemoryOwner::DenoiseHistory,
            frame,
        }],
    }
}

#[test]
fn a_boundary_reaches_the_render_and_its_own_armed_answer_is_recognised_by_the_request() {
    let (link, render) = link_over_fake_render();
    let ticket = link
        .submit_boundary(FIRST, FrameSequence(40))
        .expect("команда доставлена");

    assert_eq!(render.video_command_count(VideoProbeCommandKind::SceneBoundary), 1);
    assert_eq!(
        link.boundary_answer(&ticket),
        None,
        "подделка записала лишь «принято»: это не ответ о границе"
    );

    render_answers(
        &render,
        VideoProbeCommandOutcome::SceneBoundaryArmed {
            request: FIRST,
            from_sequence: 40,
        },
    );
    assert_eq!(link.boundary_answer(&ticket), Some(BoundaryAnswer::Armed));
}

#[test]
fn an_answer_to_another_request_is_not_taken_for_ours() {
    let (link, render) = link_over_fake_render();
    render_answers(
        &render,
        VideoProbeCommandOutcome::SceneBoundaryArmed {
            request: FIRST,
            from_sequence: 10,
        },
    );
    let ticket = link
        .submit_boundary(SECOND, FrameSequence(90))
        .expect("команда доставлена");

    assert_eq!(
        link.boundary_answer(&ticket),
        None,
        "в статусе лежит ответ прошлой сцены: на новую границу рендер ещё не ответил"
    );
}

#[test]
fn a_late_boundary_is_reported_with_the_last_processed_frame() {
    let (link, render) = link_over_fake_render();
    let ticket = link
        .submit_boundary(FIRST, FrameSequence(5))
        .expect("команда доставлена");
    render_answers(
        &render,
        VideoProbeCommandOutcome::SceneBoundaryAlreadyPast {
            request: FIRST,
            last_processed: 12,
        },
    );

    assert_eq!(
        link.boundary_answer(&ticket),
        Some(BoundaryAnswer::AlreadyPast {
            last_processed: FrameSequence(12)
        })
    );
}

#[test]
fn a_stale_rejection_from_before_the_send_is_not_an_answer() {
    let (link, render) = link_over_fake_render();
    // Старый отказ прошлой сцены: счётчик отказов уже 1, он же — последний ответ о границе.
    render_answers(
        &render,
        VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::NoSceneToFinish),
    );
    let ticket = link
        .submit_boundary(FIRST, FrameSequence(40))
        .expect("команда доставлена");
    // Подделка на доставку пишет «принято» поверх; вернём старый отказ как последний ответ, не меняя счётчика:
    // рендер на нашу границу ещё не ответил.
    render
        .status
        .lock()
        .expect("замок статуса")
        .video_probe_commands
        .last_scene_boundary = Some(VideoProbeCommandOutcome::SceneStateMismatch(
        SceneStateMismatch::NoSceneToFinish,
    ));

    assert_eq!(
        link.boundary_answer(&ticket),
        None,
        "отказ, пришедший до отправки, не ответ на эту границу"
    );
}

#[test]
fn a_refusal_that_grew_the_counter_after_the_send_is_the_answer() {
    let (link, render) = link_over_fake_render();
    let ticket = link
        .submit_boundary(FIRST, FrameSequence(40))
        .expect("команда доставлена");
    render_answers(
        &render,
        VideoProbeCommandOutcome::SceneStateMismatch(SceneStateMismatch::NoSceneToFinish),
    );

    let Some(BoundaryAnswer::Refused { why }) = link.boundary_answer(&ticket) else {
        panic!("отказ после отправки — ответ");
    };
    assert!(why.contains("NoSceneToFinish"), "причина отказа названа: {why}");
}

#[test]
fn an_undelivered_command_is_an_error_not_a_silent_success() {
    let (link, render) = link_over_fake_render();
    render.make_undeliverable(Some(VideoProbeCommandKind::SceneBoundary));
    assert!(matches!(
        link.submit_boundary(FIRST, FrameSequence(40)),
        Err(RenderLinkError::NotDelivered(_))
    ));

    render.make_undeliverable(Some(VideoProbeCommandKind::SceneFinished));
    assert!(matches!(
        link.submit_finished(FIRST),
        Err(RenderLinkError::NotDelivered(_))
    ));

    render.make_undeliverable(None);
    link.submit_finished(FIRST).expect("конец сцены доставлен");
    assert_eq!(render.video_command_count(VideoProbeCommandKind::SceneFinished), 1);
}

#[test]
fn the_reset_event_is_given_only_for_the_request_that_asked() {
    let (link, render) = link_over_fake_render();
    assert_eq!(link.memory_reset_event(FIRST), None, "сброса ещё не было");

    render.status.lock().expect("замок статуса").video_probe_commands.note(
        VideoProbeCommandKind::SceneBoundary,
        VideoProbeCommandOutcome::SceneMemoryReset(reset_event(FIRST, 40)),
    );

    let event = link.memory_reset_event(FIRST).expect("событие своей сцены");
    assert_eq!(event.from_sequence, 40);
    assert_eq!(event.frame.sequence, 40);
    assert_eq!(
        link.memory_reset_event(SECOND),
        None,
        "событие прошлой сцены не выдаётся за событие новой"
    );
}

/// Событие второй камеры лежит в своём поле статуса и не подменяет событие основной: каждое читается своим методом и
/// только для своего запроса.
#[test]
fn the_secondary_reset_event_is_kept_apart_from_the_main_one_and_given_only_to_its_request() {
    let (link, render) = link_over_fake_render();
    let frame = SceneFrameStamp {
        sequence: 5,
        sensor_timestamp_ns: 2_000,
    };
    render.status.lock().expect("замок статуса").video_probe_commands.note(
        VideoProbeCommandKind::SceneBoundary,
        VideoProbeCommandOutcome::SceneSecondaryMemoryReset(SceneSecondaryResetEvent {
            request: FIRST,
            boundary_sensor_timestamp_ns: 1_000,
            frame,
            timing: SecondaryResetTiming::BeforeFirstSceneFrame,
            owners: vec![SceneOwnerReset {
                owner: SceneMemoryOwner::SecondaryWhiteStabilizer,
                frame,
            }],
        }),
    );

    let event = link
        .secondary_memory_reset_event(FIRST)
        .expect("событие второй камеры своей сцены");
    assert_eq!(event.frame, frame);
    assert_eq!(event.owners[0].owner, SceneMemoryOwner::SecondaryWhiteStabilizer);
    assert_eq!(
        link.secondary_memory_reset_event(SECOND),
        None,
        "событие прошлой сцены не выдаётся за новое"
    );
    assert_eq!(
        link.memory_reset_event(FIRST),
        None,
        "событие второй камеры — не событие основной"
    );
}
