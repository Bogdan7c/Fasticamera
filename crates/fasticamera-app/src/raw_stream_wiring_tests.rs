use super::*;
use shell_contract::time_source::SystemTimeSource;

#[test]
fn valid_config_builds_the_stream_from_it_without_complaints() {
    let config = RawFrameStreamConfig {
        pairing_timeout_ms: 77,
        ..RawFrameStreamConfig::default()
    };
    let creation = create_raw_stream(&config);
    assert_eq!(creation.rejected_config, None);
    assert_eq!(creation.effective_config.pairing_timeout_ms, 77);
}

#[test]
fn invalid_config_does_not_stop_the_stream_but_is_reported_and_replaced_by_defaults() {
    let config = RawFrameStreamConfig {
        max_pending_frames: 0,
        ..RawFrameStreamConfig::default()
    };
    let creation = create_raw_stream(&config);
    let rejected = creation.rejected_config.expect("отказ конфига возвращён");
    assert!(rejected.to_string().contains("max_pending_frames"), "{rejected}");
    assert_eq!(creation.effective_config, RawFrameStreamConfig::default());
}

#[test]
fn observer_sees_exactly_what_the_producer_end_of_the_same_stream_writes() {
    let creation = create_raw_stream(&RawFrameStreamConfig::default());
    let probe = CpuAccessProbe::disarmed();
    let services = observe_stream(&creation, probe.clone(), SystemTimeSource::shared());
    assert_eq!(services.counters().cpu_copies, 0);

    // Камера (производитель) отметила копию через CPU — сценарий обязан её увидеть.
    creation.stream.producer().note_cpu_copy();
    creation.stream.producer().note_cpu_copy();
    assert_eq!(services.counters().cpu_copies, 2);

    // Рубильник пробы общий с тем, что держит бэкенд.
    services.arm_cpu_probe();
    assert!(probe.is_armed());
    services.disarm_cpu_probe();
    assert!(!probe.is_armed());
}

#[test]
fn services_plan_the_pool_from_the_effective_config_not_the_rejected_one() {
    let creation = create_raw_stream(&RawFrameStreamConfig {
        pool_slack: 99,
        ..RawFrameStreamConfig::default()
    });
    let services = observe_stream(&creation, CpuAccessProbe::disarmed(), SystemTimeSource::shared());
    assert_eq!(
        services.pool_plan_upper_bound().slack,
        RawFrameStreamConfig::default().pool_slack
    );
}

#[test]
fn the_journal_sink_is_attached_on_both_paths_of_stream_creation() {
    // Подключение разовое: если приёмник уже стоит, повторная попытка отвечает `AlreadyAttached`. Так видно, что
    // `create_journaled_raw_stream` подключил приёмник и при верном конфиге, и при откате на значения по умолчанию.
    let valid = create_journaled_raw_stream(&RawFrameStreamConfig::default(), JournalSink::disabled());
    assert_eq!(valid.rejected_config, None);
    assert_eq!(
        valid.stream.attach_journal(JournalSink::disabled()),
        JournalAttachment::AlreadyAttached,
        "верный конфиг: приёмник уже подключён при создании"
    );

    let rejected = create_journaled_raw_stream(
        &RawFrameStreamConfig {
            max_pending_frames: 0,
            ..RawFrameStreamConfig::default()
        },
        JournalSink::disabled(),
    );
    assert!(
        rejected.rejected_config.is_some(),
        "конфиг отвергнут, поток на значениях по умолчанию"
    );
    assert_eq!(
        rejected.stream.attach_journal(JournalSink::disabled()),
        JournalAttachment::AlreadyAttached,
        "откат на умолчания: приёмник тоже подключён"
    );
}
