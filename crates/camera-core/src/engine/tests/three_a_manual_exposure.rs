//! Тесты точечной ручной экспозиции (сессия 08e): `AdjustExposure`, режимы `AUTO / S / ISO / M`,
//! поджатие при смене камеры, пауза в CALIBRATE, защита `Video` и тап-фокус в полном `M`.

use std::time::Duration;

use camera_contract::auto_exposure::{ExposureAuthority, ExposureTrackingPause, ProposalConvergence};
use camera_contract::control::{Control, ExposureBias, ExposureTime, Iso, ManualExposureAdjustment};
use camera_contract::ids::LensRole;
use camera_contract::three_a::{AeAfLock, PointOfInterest, ThreeAProfile};

use super::three_a_own::OwnRig;
use super::three_a_support::{center, triggers};
use crate::command::{CameraCommand, CommandOutcome};
use crate::request_controls::FocusPlan;

fn shutter(ms: u64) -> ExposureTime {
    ExposureTime::new(Duration::from_millis(ms)).expect("выдержка")
}

fn iso(value: u32) -> Iso {
    Iso::new(value).expect("ISO")
}

#[test]
fn adjust_exposure_cycles_auto_s_iso_m_without_touching_bias_or_focus() {
    let mut own = OwnRig::new();
    let frame = own.feed_repeating(None);
    own.propose(frame, 4.0, ProposalConvergence::Settled);

    // Настраиваем ненулевой EV и точку тапа, чтобы убедиться, что `AdjustExposure` их не затирает.
    let bias = ExposureBias::from_ev(1.0).expect("EV");
    assert_eq!(
        own.rig.send(CameraCommand::SetExposureBias { bias }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        own.rig.send(CameraCommand::FocusAndExposeAt { point: center() }),
        CommandOutcome::Accepted
    );
    let point_before = own.rig.engine.status().three_a.point;
    own.rig.fake.take_calls();

    // AUTO → S (ручная выдержка 100 мс, ISO остаётся Auto).
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(100)),
            },
        }),
        CommandOutcome::Accepted
    );
    let status = own.rig.engine.status().three_a;
    assert_eq!(status.controls.shutter, Control::Manual(shutter(100)));
    assert_eq!(status.controls.iso, Control::Auto);
    assert_eq!(status.controls.exposure_bias, bias);
    assert_eq!(status.point, point_before);
    assert_eq!(own.directive().1.authority, ExposureAuthority::SemiAutomatic);
    assert_eq!(own.sensor().0, Duration::from_millis(100));
    assert!(triggers(&own.rig.fake.take_calls()).is_empty());

    // Повтор той же выдержки — `AlreadyInState`.
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(100)),
            },
        }),
        CommandOutcome::AlreadyInState
    );

    // S → M (добавляем ручное ISO 800).
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Iso {
                value: Control::Manual(iso(800)),
            },
        }),
        CommandOutcome::Accepted
    );
    let status = own.rig.engine.status().three_a;
    assert_eq!(status.controls.shutter, Control::Manual(shutter(100)));
    assert_eq!(status.controls.iso, Control::Manual(iso(800)));
    assert_eq!(status.controls.exposure_bias, bias);
    assert_eq!(own.directive().1.authority, ExposureAuthority::Manual);
    assert_eq!(own.sensor(), (Duration::from_millis(100), 800));

    // M → ISO (отпускаем выдержку в Auto, ISO остаётся 800).
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter { value: Control::Auto },
        }),
        CommandOutcome::Accepted
    );
    let status = own.rig.engine.status().three_a;
    assert_eq!(status.controls.shutter, Control::Auto);
    assert_eq!(status.controls.iso, Control::Manual(iso(800)));
    assert_eq!(own.directive().1.authority, ExposureAuthority::SemiAutomatic);
    assert_eq!(own.sensor().1, 800);

    // ISO → ResetToAuto (обе оси в Auto, EV и точка всё ещё целы).
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::ResetToAuto,
        }),
        CommandOutcome::Accepted
    );
    let status = own.rig.engine.status().three_a;
    assert_eq!(status.controls.shutter, Control::Auto);
    assert_eq!(status.controls.iso, Control::Auto);
    assert_eq!(status.controls.exposure_bias, bias);
    assert_eq!(status.point, point_before);
    assert_eq!(own.directive().1.authority, ExposureAuthority::Automatic);
}

#[test]
fn adjust_exposure_works_while_paused_and_keeps_manual_values_after_unpause() {
    let mut own = OwnRig::new();
    let frame = own.feed_repeating(None);
    own.propose(frame, 4.0, ProposalConvergence::Settled);

    // Входим в CALIBRATE: ставим AE на паузу.
    assert_eq!(
        own.rig.send(CameraCommand::SetExposurePause {
            pause: ExposureTrackingPause::Paused,
        }),
        CommandOutcome::Accepted
    );

    // Крутим выдержку 1 с (предел превью) и ISO 1600 прямо на паузе — запрос обновляется сразу.
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(1_000)),
            },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Iso {
                value: Control::Manual(iso(1600)),
            },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(own.sensor(), (Duration::from_millis(1_000), 1600));

    // Выходим из CALIBRATE: ручные значения сохраняются и после снятия паузы.
    assert_eq!(
        own.rig.send(CameraCommand::SetExposurePause {
            pause: ExposureTrackingPause::Running,
        }),
        CommandOutcome::Accepted
    );
    let status = own.rig.engine.status().three_a;
    assert_eq!(status.controls.shutter, Control::Manual(shutter(1_000)));
    assert_eq!(status.controls.iso, Control::Manual(iso(1600)));
    assert_eq!(own.sensor(), (Duration::from_millis(1_000), 1600));
}

#[test]
fn camera_switch_clamps_manual_values_and_keeps_auto_axis_auto() {
    let mut own = OwnRig::new();
    let frame = own.feed_repeating(None);
    own.propose(frame, 4.0, ProposalConvergence::Settled);

    // На основной камере: длинная выдержка 1 с (превью) и ISO 6400 (только ISO вручную или оба).
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Iso {
                value: Control::Manual(iso(6400)),
            },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(1_000)),
            },
        }),
        CommandOutcome::Accepted
    );

    // Переключаемся на фронтальную камеру: её предел в фикстуре — ISO 1600 и выдержка ~601 мс (или 1 с → clamp).
    assert_eq!(
        own.rig.send(CameraCommand::SwitchTo { role: LensRole::Front }),
        CommandOutcome::Accepted
    );
    let front_caps = own
        .rig
        .engine
        .status()
        .catalog
        .camera(&camera_contract::fixtures::camera_id("1"))
        .expect("фронтальная")
        .capabilities
        .manual_sensor;
    let front_iso_range = match front_caps {
        camera_contract::capabilities::ManualSensorRanges::Supported { iso, .. } => iso,
        camera_contract::capabilities::ManualSensorRanges::NotSupported => panic!("ожидался ручной сенсор фронталки"),
    };
    let status = own.rig.engine.status().three_a;
    assert_eq!(status.controls.iso, Control::Manual(iso(front_iso_range.max)));
    // В статической фикстуре у фронталки длинный предел ≥ 1 с, поэтому потолок превью 1 с сохраняется.
    assert_eq!(status.controls.shutter, Control::Manual(shutter(1_000)));

    // Если новая камера (в кастомных возможностях) имеет выдержку короче 1 с (например, 600 мс), она тоже поджимается.
    // Проверим ось `Auto`: она обязана остаться `Auto` при смене камеры (S на основной → ширик).
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Iso { value: Control::Auto },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        own.rig.send(CameraCommand::SwitchTo {
            role: LensRole::UltraWide
        }),
        CommandOutcome::Accepted
    );
    let status = own.rig.engine.status().three_a;
    assert_eq!(status.controls.iso, Control::Auto);
    assert!(matches!(status.controls.shutter, Control::Manual(_)));
}

#[test]
fn camera_switch_clamps_shutter_to_narrower_camera_maximum() {
    let mut cameras = camera_contract::fixtures::oneplus11_visible_cameras();
    for camera in &mut cameras {
        if camera.id.as_str() == "1"
            && let camera_contract::capabilities::ManualSensorRanges::Supported {
                iso,
                mut exposure_time,
                max_frame_duration,
            } = camera.capabilities.manual_sensor
        {
            exposure_time.longest = Duration::from_millis(600);
            camera.capabilities.manual_sensor = camera_contract::capabilities::ManualSensorRanges::Supported {
                iso,
                exposure_time,
                max_frame_duration,
            };
        }
    }
    let fake = super::FakeBackendControl::new();
    fake.set_cameras(cameras);
    let mut rig = super::Rig::over_fake(
        crate::config::CameraEngineConfig::default(),
        crate::status::AppPresence::Foreground,
        fake,
    );
    rig.engine.load_catalog(rig.now);
    rig.pump();
    rig.start_streaming_on_wide();

    // На основной ставим 1 с и ISO 400.
    assert_eq!(
        rig.send(CameraCommand::ApplyControls {
            controls: camera_contract::control::ManualControl {
                iso: Control::Manual(iso(400)),
                shutter: Control::Manual(shutter(1_000)),
                ..camera_contract::control::ManualControl::AUTOMATIC
            },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SwitchTo { role: LensRole::Front }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.engine.status().three_a.controls.shutter,
        Control::Manual(shutter(600))
    );
}

#[test]
fn video_profile_keeps_strict_frame_duration_even_with_manual_one_second_shutter() {
    let mut own = OwnRig::new();
    let frame = own.feed_repeating(None);
    own.propose(frame, 4.0, ProposalConvergence::Settled);

    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(1_000)),
            },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(own.sensor().0, Duration::from_millis(1_000));

    assert_eq!(
        own.rig.send(CameraCommand::SetThreeAProfile {
            profile: ThreeAProfile::Video,
        }),
        CommandOutcome::Accepted
    );
    let frame_cap = own
        .rig
        .engine
        .status()
        .configured
        .expect("поток")
        .stream
        .frame_rate
        .frame_duration()
        .as_duration();
    assert!(
        own.sensor().0 <= frame_cap,
        "видео обязано зажимать выдержку до длительности кадра: {:?} > {:?}",
        own.sensor().0,
        frame_cap
    );
}

#[test]
fn tap_and_long_press_in_full_manual_move_focus_without_altering_shutter_or_iso() {
    let mut own = OwnRig::new();
    let frame = own.feed_repeating(None);
    own.propose(frame, 4.0, ProposalConvergence::Settled);

    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(250)),
            },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Iso {
                value: Control::Manual(iso(400)),
            },
        }),
        CommandOutcome::Accepted
    );
    own.rig.fake.take_calls();

    // Тап по кадру двигает фокус, не трогая ручные выдержку и ISO.
    assert_eq!(
        own.rig.send(CameraCommand::FocusAndExposeAt { point: center() }),
        CommandOutcome::Accepted
    );
    let calls = own.rig.fake.take_calls();
    assert!(!triggers(&calls).is_empty(), "тап запускает AF");
    let status = own.rig.engine.status().three_a;
    assert_eq!(status.controls.shutter, Control::Manual(shutter(250)));
    assert_eq!(status.controls.iso, Control::Manual(iso(400)));
    assert_eq!(status.lock, AeAfLock::Unlocked);
    assert!(matches!(status.point, PointOfInterest::Point { .. }));
    assert_eq!(own.sensor(), (Duration::from_millis(250), 400));

    // Долгий тап блокирует AF, сохраняя ручные выдержку и ISO.
    assert_eq!(
        own.rig.send(CameraCommand::LockFocusAndExposureAt { point: center() }),
        CommandOutcome::Accepted
    );
    let status = own.rig.engine.status().three_a;
    assert_eq!(status.lock, AeAfLock::Locked);
    assert_eq!(status.controls.shutter, Control::Manual(shutter(250)));
    assert_eq!(status.controls.iso, Control::Manual(iso(400)));
    assert_eq!(own.sensor(), (Duration::from_millis(250), 400));
    assert!(matches!(
        own.rig.fake.repeating_request().expect("запрос").1.focus,
        FocusPlan::SingleShot { .. }
    ));
}

#[test]
fn slow_shutter_return_flushes_pipeline_on_auto_and_halving_steps() {
    let mut own = OwnRig::new();
    let frame = own.feed_repeating(None);
    own.propose(frame, 4.0, ProposalConvergence::Settled);
    own.rig.fake.take_calls();

    // Короткая 1/60s -> 1/1000s не рвёт конвейер.
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(ExposureTime::new(Duration::from_millis(16)).expect("16ms")),
            },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(1)),
            },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        super::call_names(&own.rig.fake.take_calls()),
        vec!["set_repeating_request", "set_repeating_request"]
    );

    // Удлинение 1ms -> 1s идёт без сброса.
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(1_000)),
            },
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        super::call_names(&own.rig.fake.take_calls()),
        vec!["set_repeating_request"]
    );

    // Резкий возврат 1s -> Auto сбрасывает застрявшие кадры до нового запроса.
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::ResetToAuto,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        super::call_names(&own.rig.fake.take_calls()),
        vec!["abort_captures", "set_repeating_request"]
    );

    // Ступенчатое сокращение: 1s -> 800ms -> 600ms -> 500ms -> 250ms.
    for ms in [1_000, 800, 600, 500, 250] {
        assert_eq!(
            own.rig.send(CameraCommand::AdjustExposure {
                adjustment: ManualExposureAdjustment::Shutter {
                    value: Control::Manual(shutter(ms)),
                },
            }),
            CommandOutcome::Accepted
        );
    }
    assert_eq!(
        super::call_names(&own.rig.fake.take_calls()),
        vec![
            "set_repeating_request", // 1000ms
            "set_repeating_request", // 800ms
            "set_repeating_request", // 600ms
            "abort_captures",        // 500ms <= 1000ms / 2
            "set_repeating_request",
            "abort_captures", // 250ms <= 500ms / 2
            "set_repeating_request",
        ]
    );
}

#[test]
fn abort_captures_failure_is_propagated_and_bracket_suppresses_flush() {
    let mut own = OwnRig::new();
    let frame = own.feed_repeating(None);
    own.propose(frame, 4.0, ProposalConvergence::Settled);

    // Ставим 1s и запускаем серию: пока брекет активен, возврат в Auto не вызывает abort_captures.
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(1_000)),
            },
        }),
        CommandOutcome::Accepted
    );
    let bracket = camera_contract::three_a::ExposureBracket::new(
        vec![
            camera_contract::three_a::BracketExposure {
                exposure_time: shutter(10),
                iso: iso(400),
            },
            camera_contract::three_a::BracketExposure {
                exposure_time: shutter(20),
                iso: iso(400),
            },
        ],
        32,
    )
    .expect("bracket");
    assert_eq!(
        own.rig.send(CameraCommand::CaptureBracket { bracket }),
        CommandOutcome::Accepted
    );
    let burst = camera_contract::three_a::BurstId(own.rig.last_command_id().0);
    own.rig.fake.take_calls();
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::ResetToAuto,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        super::call_names(&own.rig.fake.take_calls()),
        vec!["set_repeating_request"]
    );

    // Завершаем серию, ставим 1s и проверяем отказ abort_captures при отключении устройства.
    own.rig.fake.complete_bracket_frames(burst, &[0, 1]);
    own.rig.pump();
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::Shutter {
                value: Control::Manual(shutter(1_000)),
            },
        }),
        CommandOutcome::Accepted
    );
    own.rig
        .fake
        .push_abort_result(Err(crate::backend::RequestFailure::DeviceDisconnected));
    // Новая команда возврата на Auto дергает abort_captures -> ошибка не глотается, камера выходит из Streaming.
    assert_eq!(
        own.rig.send(CameraCommand::AdjustExposure {
            adjustment: ManualExposureAdjustment::ResetToAuto,
        }),
        CommandOutcome::Accepted
    );
    assert!(matches!(
        own.rig.engine.status().state,
        crate::CameraState::Error { .. } | crate::CameraState::Closed { .. } | crate::CameraState::Opening { .. }
    ));
}
