//! Чтение тока батареи: показание доходит до НАСТОЯЩЕГО файла журнала с правильными числами и знаком; выключенный журнал
//! не запускает поток и не читает платформу; сбой чтения не рождает записей и не останавливает чтение; сценарии замера
//! тока и журнал не исключают друг друга.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use frame_journal::BeginOutcome;
use serde_json::Value;
use settings_contract::{DebugSettings, FlightRecorderSwitch};
use shell_contract::clock::MonotonicNanos;
use shell_contract::power::battery_sample::fake::FakeBatterySampleSource;
use shell_contract::power::fake::FakePowerSource;
use shell_contract::power::{
    BatteryCurrent, BatterySample, BatterySampleSource, BatteryStateError, ChargingState, CurrentNowUnit, DeciCelsius,
    DischargeSign, MicroAmpHours, MilliVolts, PowerPlug, PowerSamplingPeriod, PowerSamplingRequest, PowerSource,
    PowerSourceError,
};

use super::{BatteryCurrentSampler, BatteryCurrentSettings, DeviceCurrentConvention};
use crate::flight_recorder::FlightRecorder;
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, read_journal, sample_start, start_recorder};

const PERIOD: Duration = Duration::from_millis(20);
const WAIT_LIMIT: Duration = Duration::from_secs(10);

fn on_battery(current_ua: Option<i64>) -> BatterySample {
    BatterySample {
        at: MonotonicNanos::from_nanos(1),
        current: current_ua.map(BatteryCurrent::from_raw_microamps),
        charge_counter: Some(MicroAmpHours::from_microamp_hours(3_000_000)),
        charging: ChargingState::Discharging,
        plug: PowerPlug::Unplugged,
        temperature: Some(DeciCelsius::from_deci_celsius(312)),
        level_percent: Some(64),
        voltage: Some(MilliVolts::from_millivolts(4_011)),
    }
}

fn convention(declared_sign: Option<DischargeSign>) -> DeviceCurrentConvention {
    DeviceCurrentConvention {
        unit: CurrentNowUnit::Milliamps,
        declared_sign,
    }
}

fn settings(period: Duration, declared_sign: Option<DischargeSign>) -> BatteryCurrentSettings {
    BatteryCurrentSettings {
        period,
        convention: convention(declared_sign),
        warn_every: 1,
    }
}

/// Ждёт условие до `WAIT_LIMIT`; `true` — наступило.
fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + WAIT_LIMIT;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    condition()
}

/// Журнал над временным каталогом: включён на всё время теста (`on`), выключен (`off`) или решается настройками (`None`).
struct Rig {
    _directory: TempDirectory,
    recorder: FlightRecorder,
}

impl Rig {
    fn new(label: &str, launch_override: Option<&str>) -> Self {
        let directory = TempDirectory::new(label);
        let recorder = start_recorder(directory.path(), launch_override);
        if launch_override.is_some() {
            // Желаемое состояние по настройкам доходит до службы через управляющий поток; `launch_override` сильнее.
            recorder
                .link()
                .post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
            assert!(recorder.link().wait_until_idle(IDLE_TIMEOUT));
        }
        Self {
            _directory: directory,
            recorder,
        }
    }

    fn switch_journal(&self, switch: FlightRecorderSwitch) {
        self.recorder
            .link()
            .post_debug_settings(DebugSettings::default().with_recorder(switch));
        assert!(self.recorder.link().wait_until_idle(IDLE_TIMEOUT));
    }

    fn sampler(&self) -> BatteryCurrentSampler {
        BatteryCurrentSampler::new(self.recorder.link().sink().clone())
    }
}

fn current_lines(path: &Path) -> Vec<Value> {
    read_journal(path)
        .into_iter()
        .filter(|line| line["k"] == "battery_current")
        .collect()
}

#[test]
fn a_reading_reaches_the_journal_file_with_exact_numbers_and_sign() {
    let rig = Rig::new("current-file", Some("on"));
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-482_000))));
    let sampler = rig.sampler();
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };

    assert!(sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, Some(DischargeSign::NegativeWhenDischarging)),
    ));
    assert!(
        wait_until(|| sampler.counters().samples_emitted >= 3),
        "три отсчёта за пару периодов"
    );
    recording.end().expect("закрыт");

    let lines = current_lines(&path);
    assert!(lines.len() >= 3, "отсчёты в файле: {lines:?}");
    for line in &lines {
        assert_eq!(
            line["current_ua"], -482_000,
            "знак вендора и единица (мкА) как есть: {line}"
        );
        assert_eq!(line["discharge_sign"], "negative_when_discharging");
        assert_eq!(line["voltage_mv"], 4_011);
        assert_eq!(line["battery_temp_dc"], 312);
        assert_eq!(line["charging"], "discharging");
        assert_eq!(line["power_source"], "unplugged");
    }
    let times: Vec<i64> = lines
        .iter()
        .map(|line| line["t"].as_i64().expect("метка времени"))
        .collect();
    assert!(
        times.windows(2).all(|pair| pair[0] < pair[1]),
        "метки строго растут: {times:?}"
    );
    assert_eq!(
        source.last_requested_unit(),
        Some(CurrentNowUnit::Milliamps),
        "единица тока передана платформе из правил устройства"
    );
}

#[test]
fn an_inverted_vendor_declares_its_own_sign_and_the_current_is_not_flipped() {
    let rig = Rig::new("current-inverted", Some("on"));
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(733_000))));
    let sampler = rig.sampler();
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, Some(DischargeSign::PositiveWhenDischarging)),
    );
    assert!(wait_until(|| sampler.counters().samples_emitted >= 1));
    recording.end().expect("закрыт");

    let first = &current_lines(&path)[0];
    assert_eq!(first["current_ua"], 733_000);
    assert_eq!(first["discharge_sign"], "positive_when_discharging");
}

#[test]
fn without_a_declared_sign_the_line_has_no_sign_field() {
    let rig = Rig::new("current-undeclared", Some("on"));
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-482_000))));
    let sampler = rig.sampler();
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, None),
    );
    assert!(wait_until(|| sampler.counters().samples_emitted >= 1));
    recording.end().expect("закрыт");

    let first = &current_lines(&path)[0];
    assert_eq!(first["current_ua"], -482_000);
    assert!(
        first.get("discharge_sign").is_none(),
        "знак не объявлен — поля нет: {first}"
    );
}

#[test]
fn a_reading_without_current_writes_a_line_without_current_not_a_zero() {
    let rig = Rig::new("current-unknown", Some("on"));
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(None)));
    let sampler = rig.sampler();
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, Some(DischargeSign::NegativeWhenDischarging)),
    );
    assert!(wait_until(|| sampler.counters().samples_emitted >= 1));
    recording.end().expect("закрыт");

    let first = &current_lines(&path)[0];
    assert!(first.get("current_ua").is_none(), "платформа ток не дала: {first}");
    assert!(
        first.get("discharge_sign").is_none(),
        "соглашение — только вместе с током: {first}"
    );
    assert_eq!(first["voltage_mv"], 4_011, "остальное на месте");
}

#[test]
fn charging_on_external_power_is_visible_in_the_line() {
    let rig = Rig::new("current-charging", Some("on"));
    let mut charging = on_battery(Some(900_000));
    charging.charging = ChargingState::Charging;
    charging.plug = PowerPlug::Usb;
    let source = Arc::new(FakeBatterySampleSource::always(charging));
    let sampler = rig.sampler();
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, None),
    );
    assert!(wait_until(|| sampler.counters().samples_emitted >= 1));
    recording.end().expect("закрыт");

    let first = &current_lines(&path)[0];
    assert_eq!(first["charging"], "charging");
    assert_eq!(first["power_source"], "usb");
}

#[test]
fn readings_follow_the_configured_period() {
    let rig = Rig::new("current-period", Some("on"));
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-1_000))));
    let sampler = rig.sampler();
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    let period = Duration::from_millis(60);
    sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(period, None),
    );
    assert!(wait_until(|| sampler.counters().samples_emitted >= 6));
    recording.end().expect("закрыт");

    let times: Vec<i64> = current_lines(&path)
        .iter()
        .map(|line| line["t"].as_i64().expect("метка времени"))
        .collect();
    let mut gaps_ms: Vec<i64> = times.windows(2).map(|pair| (pair[1] - pair[0]) / 1_000_000).collect();
    gaps_ms.sort_unstable();
    let median = gaps_ms[gaps_ms.len() / 2];
    assert!(
        (45..=120).contains(&median),
        "медианный промежуток между отсчётами около периода 60 мс, а не «без паузы»: {gaps_ms:?}"
    );
}

#[test]
fn a_switched_off_journal_starts_no_thread_and_never_touches_the_platform() {
    let rig = Rig::new("current-off", Some("off"));
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-482_000))));
    let sampler = rig.sampler();
    assert!(sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, None)
    ));
    sampler.note_journal_active();
    std::thread::sleep(PERIOD * 10);

    assert_eq!(source.reads(), 0, "выключенный журнал — платформа не вызывается");
    let counters = sampler.counters();
    assert_eq!(counters.workers_started, 0, "потока не было вовсе");
    assert!(!counters.worker_running);
    assert_eq!(counters.samples_emitted, 0);
}

#[test]
fn without_a_source_nothing_starts_even_if_the_journal_is_on() {
    let rig = Rig::new("current-detached", Some("on"));
    let sampler = rig.sampler();
    sampler.note_journal_active();
    assert_eq!(sampler.counters().workers_started, 0, "читать нечего — потока нет");
}

#[test]
fn a_journal_that_was_already_on_starts_reading_the_moment_the_source_is_attached() {
    let rig = Rig::new("current-late-source", Some("on"));
    let sampler = rig.sampler();
    sampler.note_journal_active();
    assert_eq!(sampler.counters().workers_started, 0);

    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-1_000))));
    sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, None),
    );
    assert!(
        wait_until(|| source.reads() >= 2),
        "после подключения чтение пошло само"
    );
    assert_eq!(sampler.counters().workers_started, 1);
}

#[test]
fn switching_the_journal_on_through_settings_starts_reading_and_switching_it_off_stops_the_thread() {
    let rig = Rig::new("current-toggle", None);
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-482_000))));
    assert!(
        rig.recorder
            .link()
            .attach_battery_current(Arc::clone(&source) as Arc<dyn BatterySampleSource>, convention(None))
    );
    // Тумблер выключен: подключение источника ничего не читает.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(source.reads(), 0, "журнал выключен — читать нечего");
    assert_eq!(rig.recorder.link().battery_current_counters().workers_started, 0);

    // Включили тумблер в настройках: управляющий поток журнала сам запускает чтение.
    rig.switch_journal(FlightRecorderSwitch::On);
    assert!(wait_until(|| source.reads() >= 3), "чтение пошло без других вызовов");
    assert!(rig.recorder.link().battery_current_counters().worker_running);

    // Выключили: поток выходит сам и больше платформу не зовёт.
    rig.switch_journal(FlightRecorderSwitch::Off);
    assert!(
        wait_until(|| !rig.recorder.link().battery_current_counters().worker_running),
        "поток вышел после выключения журнала"
    );
    let reads_after_stop = source.reads();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(source.reads(), reads_after_stop, "после выхода потока чтений нет");

    // Включили снова: поток запускается заново.
    rig.switch_journal(FlightRecorderSwitch::On);
    assert!(wait_until(|| source.reads() > reads_after_stop), "чтение возобновилось");
    assert_eq!(rig.recorder.link().battery_current_counters().workers_started, 2);
}

#[test]
fn failed_reads_write_nothing_are_counted_and_reading_goes_on_after_recovery() {
    let rig = Rig::new("current-failing", Some("on"));
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-482_000))));
    source.push_answer(Err(BatteryStateError::PlatformCallFailed {
        reason: "binder".to_owned(),
    }));
    source.push_answer(Err(BatteryStateError::NotAttached));
    source.push_answer(Err(BatteryStateError::Malformed {
        reason: "слотов 3".to_owned(),
    }));
    let sampler = rig.sampler();
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, None),
    );
    assert!(
        wait_until(|| sampler.counters().samples_emitted >= 2),
        "после трёх сбоев отсчёты пошли"
    );
    recording.end().expect("закрыт");

    let counters = sampler.counters();
    assert_eq!(counters.read_failures, 3, "три сбоя разных видов посчитаны");
    let lines = current_lines(&path);
    assert!(
        lines.iter().all(|line| line["current_ua"] == -482_000),
        "сбой записи не даёт: в файле только настоящие отсчёты: {lines:?}"
    );
    assert!(
        u64::try_from(lines.len()).expect("число строк") <= counters.samples_emitted,
        "строк не больше, чем отдано приёмнику"
    );
}

#[test]
fn a_second_source_is_rejected_and_the_first_keeps_working() {
    let rig = Rig::new("current-second", Some("on"));
    let first = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-1_000))));
    let second = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-2_000))));
    let sampler = rig.sampler();
    assert!(sampler.attach_source(
        Arc::clone(&first) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, None)
    ));
    assert!(!sampler.attach_source(
        Arc::clone(&second) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, None)
    ));
    assert!(wait_until(|| first.reads() >= 2));
    assert_eq!(second.reads(), 0, "второй источник не читался");
}

#[test]
fn the_reading_thread_leaves_when_no_owner_is_left() {
    let rig = Rig::new("current-owner-gone", Some("on"));
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-1_000))));
    let sampler = rig.sampler();
    sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, None),
    );
    assert!(wait_until(|| source.reads() >= 2));

    drop(sampler);
    std::thread::sleep(PERIOD * 3);
    let reads_after_drop = source.reads();
    std::thread::sleep(PERIOD * 6);
    assert_eq!(
        source.reads(),
        reads_after_drop,
        "владельцев нет — поток вышел и не читает"
    );
}

/// Журнал не занимает датчик батареи: подписка сценария замера тока и чтение журнала не исключают друг друга ни в
/// одном порядке. Здесь журнал читает через `BatterySampleSource`, а подписка сценария — `PowerSource`: у них разные
/// порты, второй `start_sampling` журналом не провоцируется.
#[test]
fn a_scenario_power_subscription_and_the_journal_reading_do_not_exclude_each_other() {
    let rig = Rig::new("current-with-scenario", Some("on"));
    let scenario_power = FakePowerSource::new();
    let request = PowerSamplingRequest {
        period: PowerSamplingPeriod::new(Duration::from_millis(250)).expect("ненулевой период"),
        ring_capacity: std::num::NonZeroUsize::new(16).expect("ненулевая ёмкость"),
        current_now_unit: CurrentNowUnit::Milliamps,
    };

    // Порядок «журнал первым»: он уже читает, когда сценарий берёт подписку.
    let source = Arc::new(FakeBatterySampleSource::always(on_battery(Some(-482_000))));
    let sampler = rig.sampler();
    sampler.attach_source(
        Arc::clone(&source) as Arc<dyn BatterySampleSource>,
        settings(PERIOD, None),
    );
    assert!(wait_until(|| source.reads() >= 2), "журнал читает");
    let subscription = scenario_power
        .start_sampling(request)
        .expect("сценарий берёт подписку при работающем журнале");

    // Порядок «сценарий первым»: подписка жива, журнал продолжает читать.
    let reads_with_subscription = source.reads();
    assert!(
        wait_until(|| source.reads() > reads_with_subscription + 1),
        "журнал читает при живой подписке"
    );
    assert_eq!(
        scenario_power.start_sampling(request).err(),
        Some(PowerSourceError::AlreadySampling),
        "занятость датчика сценарием по-прежнему видна второму сценарию"
    );
    drop(subscription);
}
