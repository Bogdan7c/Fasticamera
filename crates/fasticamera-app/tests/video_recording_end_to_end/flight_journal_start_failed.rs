//! Журнал «чёрный ящик»: неудачный старт записи оставляет закрытый журнал с итогом `start_failed{reason}`, а
//! заголовок записи несёт уровень нагрева на старте (`thermal_at_start`), когда показание есть.
//!
//! Стенд — тот же, что у остальных тестов журнала: настоящий `ProductVideoRecorder`, настоящий журнал во временном
//! каталоге, поддельные платформа и рендер. Каждый тест подстраивает ровно одну причину отказа.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use fasticamera::video_recording::{RecordingStartParams, VideoStartFailure, VideoStopOutcome};
use serde_json::Value;
use shell_contract::thermal::{ThermalHeadroom, ThermalReading, ThermalStatus};
use shell_contract::thermal_policy::{ThermalPolicy, ThermalPolicyConfig};
use shell_contract::video_recorder::VideoRecorderFailure;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, Mp4MuxerBackend, StorageDestination, VideoDeviceLimits,
    VideoProfileRequest, VideoStopReason, resolve_video_profile,
};

use super::flight_journal::{
    FailingStart, IDLE_TIMEOUT, closed_journal_of_a_failed_start, failing_start_rig, journal_paths, read_lines,
    try_start_system_mp4,
};

/// Свободное место ниже резерва старта (900 МиБ при пороге в 5 ГиБ).
const BELOW_RESERVE_BYTES: u64 = 900 * 1024 * 1024;

/// Событие `start_failed` закрытого журнала: ровно одно, с меткой причины.
fn start_failed_reason(lines: &[Value]) -> String {
    let events: Vec<&Value> = lines.iter().filter(|line| line["event"] == "start_failed").collect();
    assert_eq!(events.len(), 1, "итог неудачного старта записан один раз: {lines:?}");
    // Журнал закрыт итогом, который считает это событие.
    assert_eq!(lines.last().expect("итог")["events"]["start_failed"], 1);
    events[0]["reason"].as_str().expect("метка причины").to_owned()
}

/// `start_failed` стоит ПЕРЕД итогом и после заголовка: это строка тела журнала, а не предыстории чужой записи.
fn assert_start_failed_precedes_footer(lines: &[Value]) {
    let position = lines
        .iter()
        .position(|line| line["event"] == "start_failed")
        .expect("start_failed в журнале");
    assert!(position > 0 && position < lines.len() - 1, "позиция {position}");
}

#[test]
fn a_storage_refusal_closes_the_journal_with_start_failed_storage_full() {
    let mut rig = failing_start_rig("start-failed-storage");
    rig.platform.set_free_bytes(BELOW_RESERVE_BYTES);

    let failure = try_start_system_mp4(&mut rig).expect_err("места не хватает");

    assert_eq!(failure, VideoStartFailure::StorageFull);
    let lines = closed_journal_of_a_failed_start(&rig);
    assert_eq!(start_failed_reason(&lines), "storage_full");
    assert_start_failed_precedes_footer(&lines);
}

#[test]
fn an_encoder_that_will_not_open_closes_the_journal_with_start_failed_encoder_failed() {
    let mut rig = failing_start_rig("start-failed-encoder");
    rig.platform.fail_next_open(VideoRecorderFailure::EncoderStartFailed {
        reason: "кодер занят другим приложением".to_owned(),
    });

    let failure = try_start_system_mp4(&mut rig).expect_err("кодер не открылся");

    assert!(
        matches!(failure, VideoStartFailure::EncoderFailed { .. }),
        "{failure:?}"
    );
    let lines = closed_journal_of_a_failed_start(&rig);
    assert_eq!(start_failed_reason(&lines), "encoder_failed");
    assert_start_failed_precedes_footer(&lines);
}

#[test]
fn a_render_that_never_receives_the_encoder_closes_the_journal_with_start_failed_preview_chain_rejected() {
    let mut rig = failing_start_rig("start-failed-render");
    // Рендеру перестаёт доставляться именно подключение кодера (взвод проходит).
    rig.render
        .make_undeliverable(Some(render_loop::viewfinder::VideoProbeCommandKind::AttachEncoder));

    let failure = try_start_system_mp4(&mut rig).expect_err("рендер не принял кодер");

    assert!(
        matches!(failure, VideoStartFailure::PreviewChainRejected { .. }),
        "{failure:?}"
    );
    let lines = closed_journal_of_a_failed_start(&rig);
    assert_eq!(start_failed_reason(&lines), "preview_chain_rejected");
}

/// Сбои, которые уже отдают их владельцы (`arm_failed`, `attach_timeout`), остаются как были, и к ним добавляется
/// итог старта: оба события есть, и каждое ровно по разу.
#[test]
fn start_failed_comes_on_top_of_arm_failed_and_attach_timeout_without_duplicating_them() {
    let mut arm_rig = failing_start_rig("start-failed-arm");
    arm_rig.render.reject_arm_outcome.store(true, Ordering::SeqCst);
    try_start_system_mp4(&mut arm_rig).expect_err("рендер отказал во взводе");
    let arm_lines = closed_journal_of_a_failed_start(&arm_rig);
    assert_eq!(start_failed_reason(&arm_lines), "preview_arm_failed");
    assert_eq!(arm_lines.iter().filter(|line| line["event"] == "arm_failed").count(), 1);

    let mut attach_rig = failing_start_rig("start-failed-attach");
    attach_rig.render.unanswered_attach.store(true, Ordering::SeqCst);
    try_start_system_mp4(&mut attach_rig).expect_err("рендер не подтвердил подключение");
    let attach_lines = closed_journal_of_a_failed_start(&attach_rig);
    assert_eq!(start_failed_reason(&attach_lines), "preview_chain_rejected");
    assert_eq!(
        attach_lines
            .iter()
            .filter(|line| line["event"] == "attach_timeout")
            .count(),
        1
    );
}

#[test]
fn a_start_without_an_armed_preview_closes_the_journal_with_start_failed_preview_not_armed() {
    let mut rig = failing_start_rig("start-failed-not-armed");
    let profile = resolve_video_profile(&VideoProfileRequest::default(), &VideoDeviceLimits::oneplus_cph2447());

    let failure = rig
        .recorder
        .start_on_armed_preview(
            &profile,
            RecordingStartParams {
                destination: StorageDestination::DefaultMediaStore,
                warning_threshold: LowSpaceWarningThreshold::Gb5,
                orientation_hint_degrees: 90,
                audio_config: AudioRecordingConfig::default(),
                mp4_muxer: Mp4MuxerBackend::SystemMediaMuxer,
                target_override: None,
            },
        )
        .expect_err("превью не взведено");

    assert_eq!(failure, VideoStartFailure::PreviewNotArmed);
    let lines = closed_journal_of_a_failed_start(&rig);
    assert_eq!(start_failed_reason(&lines), "preview_not_armed");
}

/// Удачный старт `start_failed` не пишет.
#[test]
fn a_successful_start_writes_no_start_failed() {
    let mut rig = failing_start_rig("start-ok");
    try_start_system_mp4(&mut rig).expect("запись стартовала");
    finish_recording(&mut rig);

    let lines = only_journal(&rig);
    assert!(
        lines.iter().all(|line| line["event"] != "start_failed"),
        "успешная запись итога неудачи не несёт: {lines:?}"
    );
}

fn finish_recording(rig: &mut FailingStart) {
    let outcome = rig
        .recorder
        .stop_and_finalize(
            VideoStopReason::UserStopped,
            rig.render.as_ref(),
            Duration::from_secs(5),
        )
        .expect("стоп");
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)), "{outcome:?}");
    assert!(rig.link.wait_until_idle(IDLE_TIMEOUT));
}

fn only_journal(rig: &FailingStart) -> Vec<Value> {
    let paths = journal_paths(&rig.journals);
    assert_eq!(paths.len(), 1, "один журнал на запись: {paths:?}");
    read_lines(&paths[0])
}

fn observe(policy: &ThermalPolicy, status: ThermalStatus) {
    policy.observe(ThermalReading {
        status,
        headroom: ThermalHeadroom::Unavailable,
    });
}

#[test]
fn the_header_carries_the_thermal_level_of_the_start_when_a_reading_exists() {
    let mut rig = failing_start_rig("thermal-known");
    let policy = Arc::new(ThermalPolicy::new(ThermalPolicyConfig::default()).expect("конфиг верен"));
    assert!(rig.link.attach_thermal_policy(Arc::clone(&policy)));
    observe(&policy, ThermalStatus::Light);
    // Рекордер строился ДО подключения политики и ДО показания: источник общий, ничего не копировалось при сборке.
    observe(&policy, ThermalStatus::Moderate);

    try_start_system_mp4(&mut rig).expect("запись стартовала");
    // Нагрев после старта в заголовок уже не попадает: он описывает момент старта.
    observe(&policy, ThermalStatus::Severe);
    finish_recording(&mut rig);

    let lines = only_journal(&rig);
    assert_eq!(lines[0]["k"], "header");
    assert_eq!(lines[0]["thermal_at_start"], "moderate");
}

#[test]
fn the_header_has_no_thermal_field_while_no_reading_has_arrived() {
    let mut rig = failing_start_rig("thermal-unknown");
    // Политика подключена, но ни одного показания она не видела: уровня нет, поле не пишется.
    let policy = Arc::new(ThermalPolicy::new(ThermalPolicyConfig::default()).expect("конфиг верен"));
    assert!(rig.link.attach_thermal_policy(policy));

    try_start_system_mp4(&mut rig).expect("запись стартовала");
    finish_recording(&mut rig);

    let lines = only_journal(&rig);
    assert_eq!(lines[0]["k"], "header");
    assert!(
        lines[0].get("thermal_at_start").is_none(),
        "без показаний ключа нет: {}",
        lines[0]
    );
}

/// Состояние батареи, которое отдаёт поддельная оболочка: телефон на зарядке по USB.
fn charging_on_usb() -> shell_contract::power::BatteryState {
    shell_contract::power::BatteryState {
        charging: shell_contract::power::ChargingState::Charging,
        plug: shell_contract::power::PowerPlug::Usb,
        temperature: Some(shell_contract::power::DeciCelsius::from_deci_celsius(358)),
        level_percent: Some(65),
    }
}

#[test]
fn the_header_carries_the_power_state_and_the_hint_mode_of_the_start() {
    let mut rig = failing_start_rig("power-and-hint");
    let battery =
        Arc::new(shell_contract::power::battery_state::fake::FakeBatteryStateSource::always(charging_on_usb()));
    assert!(
        rig.link
            .attach_battery_source(Arc::clone(&battery) as _, Duration::from_secs(2))
    );
    let hint = render_loop::config::VideoPerformanceHint::VideoStep {
        target_fraction: render_loop::config::VideoStepTargetFraction::new(0.5).expect("доля в диапазоне"),
    };
    assert!(rig.link.attach_performance_hint(hint));
    // Журнал включён: источник сразу греет кэш на своём потоке; старт записи кэш берёт, а не ждёт.
    assert!(rig.link.wait_until_idle(IDLE_TIMEOUT));

    try_start_system_mp4(&mut rig).expect("запись стартовала");
    finish_recording(&mut rig);

    let lines = only_journal(&rig);
    assert_eq!(lines[0]["k"], "header");
    assert_eq!(
        lines[0]["power_at_start"],
        serde_json::json!({
            "charging": "charging",
            "power_source": "usb",
            "battery_temp_dc": 358,
            "battery_level_pct": 65
        }),
        "питание на старте доехало до заголовка: {}",
        lines[0]
    );
    assert_eq!(
        lines[0]["performance_hint"],
        serde_json::json!({"mode": "video_step", "target_fraction": 0.5})
    );
    assert_eq!(
        battery.reads(),
        1,
        "одно чтение ради кэша (прогрев); старт записи систему не читал"
    );
}

#[test]
fn a_disabled_hint_is_visible_in_the_header_and_unknown_power_leaves_no_field() {
    let mut rig = failing_start_rig("hint-off");
    assert!(
        rig.link
            .attach_performance_hint(render_loop::config::VideoPerformanceHint::Off)
    );

    try_start_system_mp4(&mut rig).expect("запись стартовала");
    finish_recording(&mut rig);

    let lines = only_journal(&rig);
    assert_eq!(
        lines[0]["performance_hint"],
        serde_json::json!({"mode": "off"}),
        "«подсказка выключена» отличима от «слой выключен»: {}",
        lines[0]
    );
    assert!(
        lines[0].get("power_at_start").is_none(),
        "источник батареи не подключён — поля нет: {}",
        lines[0]
    );
}

/// Источник батареи, чтение которого висит, пока тест не отпустит его (зависший вызов системы).
struct HangingBattery {
    started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl shell_contract::power::BatteryStateSource for HangingBattery {
    fn battery_state_now(
        &self,
    ) -> Result<shell_contract::power::BatteryState, shell_contract::power::BatteryStateError> {
        self.started
            .lock()
            .expect("замок")
            .send(())
            .expect("тест ждёт начала чтения");
        let _ = self.release.lock().expect("замок").recv();
        Ok(charging_on_usb())
    }
}

#[test]
fn a_recording_start_does_not_wait_for_a_hanging_battery_read_and_the_header_has_no_power() {
    let mut rig = failing_start_rig("power-hanging");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let battery = Arc::new(HangingBattery {
        started: std::sync::Mutex::new(started_tx),
        release: std::sync::Mutex::new(release_rx),
    });
    assert!(rig.link.attach_battery_source(battery, Duration::from_secs(2)));
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("прогрев кэша начался и завис");

    // Кэш пуст, чтение висит: старт записи обязан пройти без ожидания (E10), заголовок — без питания.
    let began = std::time::Instant::now();
    try_start_system_mp4(&mut rig).expect("запись стартовала");
    let start_took = began.elapsed();
    // Чтение отпускаем до конца записи: `wait_until_idle` ждёт и поток чтения батареи.
    drop(release_tx);
    finish_recording(&mut rig);

    assert!(
        start_took < Duration::from_secs(5),
        "старт не ждал зависшего чтения: {start_took:?}"
    );
    let lines = only_journal(&rig);
    assert_eq!(lines[0]["k"], "header");
    assert!(
        lines[0].get("power_at_start").is_none(),
        "кэша нет — поля нет: {}",
        lines[0]
    );
}
