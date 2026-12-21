//! Журнал тестовой сцены: настоящая служба журнала пишет по сценарию записи-входы и записи-не-входы.
//!
//! Сценарий привязан к кадрам тестовой сцены (`super::write_scene`): приходы кадров идут с теми же метками и номерами,
//! что кадры сцены, плюс один приход кадра ДО сцены (его в сцене нет). Каждое действие-проба несёт своё число `ev`,
//! по нему тест находит строку; смысл проб описан у шагов ниже.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use frame_journal::record::{
    ActionRecord, AnchoredAction, BaseRecord, CameraFrameRecord, EventRecord, FrameAnchor, InputCause, MetaState,
    RawJsonPayload, SensorConsumer, SensorDeliveryRecord, SensorWindow, SettingChangeEntry, SettingsChangeRecord,
    SettingsStateRecord, StaticLabel, ThermalLevel, VideoStepOutcome, VideoStepRecord,
};
use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalService,
    LayerSet, RecordingJournalEnd, SceneJournalStart, SettingsSnapshot,
};

use super::{FRAME_COUNT, FRAME_STEP_NS, SCENE_ID, frame_time, journal_file_name, sequence_of};

/// Проба до первого прихода кадра.
pub const EV_BEFORE_ANY_FRAME: f32 = 1.0;
/// Проба, чей владелец назвал кадр 4, а принята она после прихода кадра 5: `after` и порядок по `n` расходятся.
pub const EV_OWNER_LAGS_ONE_FRAME: f32 = 2.0;
/// Состояние в силе, повторённое в начале файла, с кадром 7.
pub const EV_REPEATED_AT_FILE_START: f32 = 3.0;
/// Проба с кадром, которого в сцене нет (метка между кадрами).
pub const EV_ANCHOR_TO_ABSENT_FRAME: f32 = 4.0;
/// Проба с верной меткой кадра 5 и чужим номером кадра камеры.
pub const EV_ANCHOR_WITH_WRONG_SEQUENCE: f32 = 5.0;
/// Проба с верной меткой кадра 5 и без номера кадра камеры.
pub const EV_ANCHOR_WITHOUT_SEQUENCE: f32 = 6.0;
/// Номер кадра камеры, которого у кадра 5 нет.
pub const WRONG_SEQUENCE: u64 = 777;

fn anchor_of_frame(index: i64) -> FrameAnchor {
    FrameAnchor {
        sensor_ns: frame_time(index),
        seq: Some(sequence_of(index)),
        frame_number: Some(7_000 + index),
    }
}

fn camera_frame(index: i64) -> BaseRecord {
    BaseRecord::CameraFrame(CameraFrameRecord {
        seq: sequence_of(index),
        sensor_ns: frame_time(index),
        frame_number: Some(7_000 + index),
        exposure_ns: Some(8_000_000),
        iso: Some(400),
        frame_duration_ns: Some(FRAME_STEP_NS as u64),
        meta: MetaState::Paired,
        missing_reason: None,
    })
}

/// Запись, которая входом НЕ является (решение конвейера): читатель входов не должен её отдавать.
fn decision_record(index: i64) -> BaseRecord {
    BaseRecord::VideoStep(VideoStepRecord {
        seq: sequence_of(index),
        sensor_ns: frame_time(index),
        slot: 0,
        route: StaticLabel::new("direct"),
        wait_ns: 1,
        cpu_ns: 2,
        outcome: VideoStepOutcome::Submitted,
    })
}

fn probe(ev: f32, after: FrameAnchor) -> BaseRecord {
    BaseRecord::AnchoredAction(AnchoredAction::after_frame(ActionRecord::ExposureBias { ev }, after))
}

/// Пишет журнал сцены настоящей службой во вспомогательный каталог и возвращает ТЕКСТ файла. Текст потом кладут в
/// каталог настоящей сцены (до её закрытия), в том числе в две сцены сразу: порча одной из них не должна менять
/// метки `t` и номера `n` второй, а два прогона службы дали бы разные.
pub fn record_scene_journal(work_directory: &Path) -> String {
    let scene_directory = work_directory.join("journal-scene");
    std::fs::create_dir_all(&scene_directory).expect("каталог сцены для службы журнала");
    let service = JournalService::new(
        JournalConfig {
            drain_interval_ms: 5,
            flush_interval_ms: 20,
            prehistory_ms: 500,
            ..JournalConfig::default()
        },
        JournalDirectory::new(work_directory.join("journals")),
    )
    .expect("служба журнала");
    service.set_desired(JournalDesired::enabled(LayerSet::empty()));
    let started = service.begin_scene_recording(SceneJournalStart {
        app: AppInfo {
            version: "0.1.0".to_owned(),
            build_type: "release".to_owned(),
        },
        device: DeviceInfo {
            model: "test-phone".to_owned(),
        },
        settings: SettingsSnapshot::new().with_flag("raw_scene", true),
        thermal_at_start: None,
        power_at_start: None,
        performance_hint: None,
        scene_id: frame_journal::record::SceneJournalId::new(SCENE_ID).expect("номер сцены"),
        scene_directory: scene_directory.clone(),
    });
    assert!(matches!(started, BeginOutcome::Started { .. }), "{started:?}");

    let sink = service.sink();
    // Проба до первого прихода кадра: ни `after`, ни предшествующего `camera_frame`.
    sink.emit_base(|| {
        BaseRecord::Action(ActionRecord::ExposureBias {
            ev: EV_BEFORE_ANY_FRAME,
        })
    });
    // Приход кадра, которого в сцене нет (предыстория), и запись без ключа сразу после него.
    sink.emit_base(|| camera_frame(-1));
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::ThermalChanged {
            from: ThermalLevel::Light,
            to: ThermalLevel::Severe,
        })
    });
    for index in 0..i64::try_from(FRAME_COUNT).expect("число умещается") {
        sink.emit_base(|| camera_frame(index));
        sink.emit_base(|| decision_record(index));
        match index {
            2 => sink.emit_base(|| {
                BaseRecord::AnchoredAction(AnchoredAction::after_frame(
                    ActionRecord::RecordStart {
                        boundary_ns: Some(frame_time(2)),
                    },
                    anchor_of_frame(2),
                ))
            }),
            3 => sink.emit_base(|| {
                BaseRecord::SettingsChange(Box::new(SettingsChangeRecord {
                    changes: vec![SettingChangeEntry {
                        path: "video.stabilization".to_owned(),
                        value: RawJsonPayload::from_json_text(r#""high""#).expect("JSON"),
                    }],
                }))
            }),
            5 => sink.emit_base(|| probe(EV_OWNER_LAGS_ONE_FRAME, anchor_of_frame(4))),
            6 => sink.emit_base(|| {
                BaseRecord::SettingsState(Box::new(SettingsStateRecord {
                    settings: RawJsonPayload::from_json_text(r#"{"video":{"fps":60}}"#).expect("JSON"),
                    pinned: vec!["video.fps".to_owned()],
                    cause: InputCause::JournalFileStart,
                }))
            }),
            7 => sink.emit_base(|| {
                BaseRecord::AnchoredAction(AnchoredAction::repeated_at_file_start(
                    ActionRecord::ExposureBias {
                        ev: EV_REPEATED_AT_FILE_START,
                    },
                    Some(anchor_of_frame(7)),
                ))
            }),
            8 => sink.emit_base(|| {
                BaseRecord::SensorDelivery(SensorDeliveryRecord {
                    consumer: SensorConsumer::Denoise,
                    seq: sequence_of(8),
                    sensor_ns: frame_time(8),
                    gyro_until_ns: Some(frame_time(8) - 1_000),
                    gravity_t_ns: None,
                    window: SensorWindow::Complete,
                })
            }),
            9 => {
                sink.emit_base(|| {
                    probe(
                        EV_ANCHOR_TO_ABSENT_FRAME,
                        FrameAnchor {
                            sensor_ns: frame_time(9) + 5_000,
                            seq: None,
                            frame_number: None,
                        },
                    )
                });
                sink.emit_base(|| {
                    probe(
                        EV_ANCHOR_WITH_WRONG_SEQUENCE,
                        FrameAnchor {
                            seq: Some(WRONG_SEQUENCE),
                            ..anchor_of_frame(5)
                        },
                    )
                });
                sink.emit_base(|| {
                    probe(
                        EV_ANCHOR_WITHOUT_SEQUENCE,
                        FrameAnchor {
                            seq: None,
                            ..anchor_of_frame(5)
                        },
                    )
                });
            }
            _ => {}
        }
    }
    let ended = service.end_recording(RecordingJournalEnd::now());
    assert!(matches!(ended, EndOutcome::Finished(_)), "{ended:?}");
    std::fs::read_to_string(scene_directory.join(journal_file_name())).expect("файл журнала")
}
