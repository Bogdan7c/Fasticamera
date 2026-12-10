//! Решения «когда взводить превью»: склейка пачки, запись запирает, фон снимает и возврат возвращает.

use std::time::{Duration, Instant};

use camera_screen::video::PreviewArmCause;
use camera_screen::{VideoCommandId, VideoCommandKind};
use video_contract::VideoFps;

use super::{ArmAttempt, ArmRetryPolicy, PreviewArmingControl, PreviewCommandRef, PreviewConditions, PreviewStep};
use crate::camera_screen_video::VideoPortContext;

const SETTLE: Duration = Duration::from_millis(150);
const RETRY: ArmRetryPolicy = ArmRetryPolicy {
    first_delay: Duration::from_millis(500),
    max_attempts: 2,
};

fn new_control() -> PreviewArmingControl {
    PreviewArmingControl::new(SETTLE, RETRY)
}

const IDLE_DISARMED: PreviewConditions = PreviewConditions {
    recording_active: false,
    in_background: false,
    armed: false,
};

const IDLE_ARMED: PreviewConditions = PreviewConditions {
    armed: true,
    ..IDLE_DISARMED
};

fn context_with_fps(fps: VideoFps) -> VideoPortContext {
    let mut context = VideoPortContext::default();
    context.settings.fps = fps;
    context
}

fn arm_ref(raw: u64) -> PreviewCommandRef {
    PreviewCommandRef {
        id: VideoCommandId::from_raw(raw),
        kind: VideoCommandKind::ArmPreview,
    }
}

#[test]
fn a_burst_of_setting_changes_settles_into_one_arm_with_the_newest_context_answering_every_command() {
    let mut control = new_control();
    let start = Instant::now();
    let fps_sequence = [
        VideoFps::Fps24,
        VideoFps::Fps30,
        VideoFps::Fps50,
        VideoFps::Fps60,
        VideoFps::Fps30,
    ];
    for (index, fps) in fps_sequence.into_iter().enumerate() {
        let step = control.on_arm_requested(
            VideoCommandId::from_raw(index as u64 + 1),
            PreviewArmCause::SettingsChanged,
            &context_with_fps(fps),
            start + Duration::from_millis(index as u64 * 20),
            IDLE_ARMED,
        );
        assert_eq!(step, PreviewStep::Nothing, "правка {index} не должна взводить сразу");
    }
    // Срок отсчитывается от последней правки: раньше него — ничего.
    assert_eq!(
        control.settle_if_due(start + Duration::from_millis(100)),
        PreviewStep::Nothing
    );
    let step = control.settle_if_due(start + Duration::from_millis(80) + SETTLE);
    assert_eq!(
        step,
        PreviewStep::Arm {
            ids: (1..=5).map(arm_ref).collect(),
            context: context_with_fps(VideoFps::Fps30),
        }
    );
    assert_eq!(control.next_due(), None, "склейка исполнена — будить службу незачем");
}

#[test]
fn an_immediate_cause_flushes_pending_setting_changes_at_once() {
    let mut control = new_control();
    let now = Instant::now();
    control.on_arm_requested(
        VideoCommandId::from_raw(1),
        PreviewArmCause::SettingsChanged,
        &context_with_fps(VideoFps::Fps24),
        now,
        IDLE_ARMED,
    );
    let step = control.on_arm_requested(
        VideoCommandId::from_raw(2),
        PreviewArmCause::CameraFlipped,
        &context_with_fps(VideoFps::Fps30),
        now,
        IDLE_ARMED,
    );
    assert_eq!(
        step,
        PreviewStep::Arm {
            ids: vec![arm_ref(1), arm_ref(2)],
            context: context_with_fps(VideoFps::Fps30),
        }
    );
}

#[test]
fn another_command_runs_the_pending_arm_first_so_start_never_overtakes_it() {
    let mut control = new_control();
    control.on_arm_requested(
        VideoCommandId::from_raw(7),
        PreviewArmCause::SettingsChanged,
        &context_with_fps(VideoFps::Fps24),
        Instant::now(),
        IDLE_ARMED,
    );
    assert_eq!(
        control.flush_before_other_command(),
        PreviewStep::Arm {
            ids: vec![arm_ref(7)],
            context: context_with_fps(VideoFps::Fps24),
        }
    );
    assert_eq!(control.flush_before_other_command(), PreviewStep::Nothing);
}

#[test]
fn recording_defers_arm_and_disarm_until_it_ends_then_answers_them() {
    let mut control = new_control();
    let recording = PreviewConditions {
        recording_active: true,
        ..IDLE_ARMED
    };
    let step = control.on_arm_requested(
        VideoCommandId::from_raw(3),
        PreviewArmCause::SettingsChanged,
        &context_with_fps(VideoFps::Fps24),
        Instant::now(),
        recording,
    );
    assert_eq!(step, PreviewStep::Nothing);
    assert_eq!(
        control.reconcile_lifecycle(recording, Instant::now()),
        PreviewStep::Nothing,
        "пока пишем — ничего"
    );
    assert_eq!(
        control.reconcile_lifecycle(IDLE_ARMED, Instant::now()),
        PreviewStep::Arm {
            ids: vec![arm_ref(3)],
            context: context_with_fps(VideoFps::Fps24),
        }
    );
    assert_eq!(
        control.reconcile_lifecycle(IDLE_ARMED, Instant::now()),
        PreviewStep::Nothing,
        "один раз, не каждый тик"
    );
}

#[test]
fn background_disarms_after_the_recording_and_foreground_rearms_the_last_wish() {
    let mut control = new_control();
    let step = control.on_arm_requested(
        VideoCommandId::from_raw(1),
        PreviewArmCause::EnteredVideo,
        &context_with_fps(VideoFps::Fps60),
        Instant::now(),
        IDLE_DISARMED,
    );
    assert!(matches!(step, PreviewStep::Arm { .. }));
    let background_recording = PreviewConditions {
        recording_active: true,
        in_background: true,
        armed: true,
    };
    assert_eq!(
        control.reconcile_lifecycle(background_recording, Instant::now()),
        PreviewStep::Nothing,
        "сначала стоп записи"
    );
    let background_idle = PreviewConditions {
        recording_active: false,
        ..background_recording
    };
    assert_eq!(
        control.reconcile_lifecycle(background_idle, Instant::now()),
        PreviewStep::Disarm { ids: Vec::new() }
    );
    let background_disarmed = PreviewConditions {
        armed: false,
        ..background_idle
    };
    assert_eq!(
        control.reconcile_lifecycle(background_disarmed, Instant::now()),
        PreviewStep::Nothing
    );
    assert_eq!(
        control.reconcile_lifecycle(IDLE_DISARMED, Instant::now()),
        PreviewStep::Arm {
            ids: Vec::new(),
            context: context_with_fps(VideoFps::Fps60),
        }
    );
}

#[test]
fn a_failed_arm_is_retried_with_doubling_backoff_and_then_given_up_not_every_iteration() {
    let mut control = new_control();
    let start = Instant::now();
    let step = control.on_arm_requested(
        VideoCommandId::from_raw(1),
        PreviewArmCause::EnteredVideo,
        &context_with_fps(VideoFps::Fps60),
        start,
        IDLE_DISARMED,
    );
    assert!(matches!(step, PreviewStep::Arm { .. }));
    // Взвод не удался (камера после холодного открытия): до срока повтора — тишина, а не каждая итерация.
    control.note_arm_result(ArmAttempt::Failed, start);
    for _ in 0..3 {
        assert_eq!(
            control.reconcile_lifecycle(IDLE_DISARMED, start + Duration::from_millis(100)),
            PreviewStep::Nothing
        );
    }
    assert_eq!(
        control.next_due(),
        Some(start + RETRY.first_delay),
        "служба проснётся к повтору"
    );
    let first_retry = start + RETRY.first_delay;
    assert_eq!(
        control.reconcile_lifecycle(IDLE_DISARMED, first_retry),
        PreviewStep::Arm {
            ids: Vec::new(),
            context: context_with_fps(VideoFps::Fps60),
        }
    );
    // Второй отказ — пауза вдвое длиннее.
    control.note_arm_result(ArmAttempt::Failed, first_retry);
    assert_eq!(control.next_due(), Some(first_retry + RETRY.first_delay * 2));
    let second_retry = first_retry + RETRY.first_delay * 2;
    assert!(matches!(
        control.reconcile_lifecycle(IDLE_DISARMED, second_retry),
        PreviewStep::Arm { .. }
    ));
    // Попытки кончились: дальше ждём новой просьбы экрана.
    control.note_arm_result(ArmAttempt::Failed, second_retry);
    assert_eq!(control.next_due(), None);
    assert_eq!(
        control.reconcile_lifecycle(IDLE_DISARMED, second_retry + Duration::from_secs(60)),
        PreviewStep::Nothing
    );
}

#[test]
fn a_detached_screen_forgets_its_wish_so_the_preview_is_not_resumed_for_a_screen_that_did_not_ask() {
    let mut control = new_control();
    control.on_arm_requested(
        VideoCommandId::from_raw(1),
        PreviewArmCause::EnteredVideo,
        &context_with_fps(VideoFps::Fps60),
        Instant::now(),
        IDLE_DISARMED,
    );
    let detached = PreviewConditions {
        in_background: true,
        ..IDLE_ARMED
    };
    // Порядок службы: сначала «экран снят» (желание забыто), затем сверка итерации снимает взвод.
    control.forget_wish();
    assert_eq!(
        control.reconcile_lifecycle(detached, Instant::now()),
        PreviewStep::Disarm { ids: Vec::new() }
    );
    assert_eq!(
        control.reconcile_lifecycle(IDLE_DISARMED, Instant::now()),
        PreviewStep::Nothing
    );
}

#[test]
fn disarm_absorbs_pending_setting_changes_and_answers_them_with_its_outcome() {
    let mut control = new_control();
    control.on_arm_requested(
        VideoCommandId::from_raw(1),
        PreviewArmCause::SettingsChanged,
        &context_with_fps(VideoFps::Fps24),
        Instant::now(),
        IDLE_ARMED,
    );
    let step = control.on_disarm_requested(VideoCommandId::from_raw(2), IDLE_ARMED);
    assert_eq!(
        step,
        PreviewStep::Disarm {
            ids: vec![
                arm_ref(1),
                PreviewCommandRef {
                    id: VideoCommandId::from_raw(2),
                    kind: VideoCommandKind::DisarmPreview,
                },
            ],
        }
    );
    assert_eq!(control.next_due(), None);
}

#[test]
fn a_failed_arm_whose_retries_ran_out_is_attempted_again_on_return_from_background() {
    let mut control = new_control();
    let start = Instant::now();
    control.on_arm_requested(
        VideoCommandId::from_raw(1),
        PreviewArmCause::EnteredVideo,
        &context_with_fps(VideoFps::Fps60),
        start,
        IDLE_DISARMED,
    );
    // Взвод не удался и все повторы исчерпаны (`max_attempts: 2`): служба сдалась, превью не взведено.
    for _ in 0..=RETRY.max_attempts {
        control.note_arm_result(ArmAttempt::Failed, start);
    }
    assert_eq!(control.next_due(), None, "повторов больше нет");

    // Приложение ушло в фон и вернулось.
    let background = PreviewConditions {
        in_background: true,
        ..IDLE_DISARMED
    };
    assert_eq!(
        control.reconcile_lifecycle(background, start + Duration::from_secs(30)),
        PreviewStep::Nothing,
        "в фоне камеру не трогаем"
    );
    assert_eq!(
        control.reconcile_lifecycle(IDLE_DISARMED, start + Duration::from_secs(60)),
        PreviewStep::Arm {
            ids: Vec::new(),
            context: context_with_fps(VideoFps::Fps60),
        },
        "возврат из фона — новая попытка взвода по последней просьбе экрана"
    );
    // Серия попыток после возврата началась заново: первый же отказ снова планирует повтор.
    control.note_arm_result(ArmAttempt::Failed, start + Duration::from_secs(60));
    assert!(control.next_due().is_some());
}

#[test]
fn return_from_background_without_any_wish_does_not_arm_anything() {
    let mut control = new_control();
    let background = PreviewConditions {
        in_background: true,
        ..IDLE_DISARMED
    };
    control.reconcile_lifecycle(background, Instant::now());
    assert_eq!(
        control.reconcile_lifecycle(IDLE_DISARMED, Instant::now()),
        PreviewStep::Nothing,
        "экран ничего не просил — нечего и возвращать"
    );
}
