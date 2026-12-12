//! Выборка питания и батареи: показание монитора → `power_sample` с запасом из показания и батареей из источника;
//! выключенный журнал — ноль работы; сбой батареи — запись с `unknown` и счётчик; питание для заголовка.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use frame_journal::BeginOutcome;
use serde_json::Value;
use settings_contract::{DebugSettings, FlightRecorderSwitch};
use shell_contract::power::battery_state::fake::FakeBatteryStateSource;
use shell_contract::power::{
    BatteryState, BatteryStateError, BatteryStateSource, ChargingState, DeciCelsius, PowerPlug,
};
use shell_contract::thermal::{ThermalHeadroom, ThermalReading, ThermalStatus};

use super::{EnvironmentSampler, EnvironmentSettings, warn_turn};
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, read_journal, sample_start, start_recorder};

const FLUSH_TIMEOUT: Duration = Duration::from_secs(10);

fn on_battery() -> BatteryState {
    BatteryState {
        charging: ChargingState::Discharging,
        plug: PowerPlug::Unplugged,
        temperature: Some(DeciCelsius::from_deci_celsius(312)),
        level_percent: Some(64),
    }
}

fn charging_on_usb() -> BatteryState {
    BatteryState {
        charging: ChargingState::Charging,
        plug: PowerPlug::Usb,
        temperature: Some(DeciCelsius::from_deci_celsius(358)),
        level_percent: Some(65),
    }
}

fn reading(status: ThermalStatus, headroom: ThermalHeadroom) -> ThermalReading {
    ThermalReading { status, headroom }
}

fn settings() -> EnvironmentSettings {
    EnvironmentSettings {
        mailbox_capacity: 8,
        max_cache_age: Duration::from_secs(60),
        warn_every: 1,
    }
}

/// Журнал включён на всё время теста (`launch_override = on`), запись открыта; возвращает путь файла.
struct Rig {
    _directory: TempDirectory,
    recorder: crate::flight_recorder::FlightRecorder,
}

impl Rig {
    fn new(label: &str, launch_override: Option<&str>) -> Self {
        let directory = TempDirectory::new(label);
        let recorder = start_recorder(directory.path(), launch_override);
        // Желаемое состояние по настройкам доходит до службы через управляющий поток; `launch_override` сильнее.
        recorder
            .link()
            .post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
        assert!(recorder.link().wait_until_idle(IDLE_TIMEOUT));
        Self {
            _directory: directory,
            recorder,
        }
    }

    /// Подключает источник БЕЗ ожидания: журнал уже включён, поэтому поток чтения сразу получает прогрев кэша.
    fn sampler_attached(
        &self,
        source: Arc<dyn BatteryStateSource>,
        settings: EnvironmentSettings,
    ) -> EnvironmentSampler {
        let sampler = EnvironmentSampler::new(self.recorder.link().sink().clone());
        assert!(sampler.attach_source(source, settings), "источник принят");
        sampler
    }

    /// То же, но дожидается прогрева кэша: дальше тест видит «журнал включён, кэш тёплый».
    fn sampler_with(&self, source: Arc<dyn BatteryStateSource>, settings: EnvironmentSettings) -> EnvironmentSampler {
        let sampler = self.sampler_attached(source, settings);
        assert!(sampler.flush(FLUSH_TIMEOUT));
        sampler
    }
}

fn power_samples(path: &std::path::Path) -> Vec<Value> {
    read_journal(path)
        .into_iter()
        .filter(|line| line["k"] == "power_sample")
        .collect()
}

#[test]
fn every_monitor_reading_becomes_one_power_sample_with_the_battery_of_that_moment() {
    let rig = Rig::new("env-samples", Some("on"));
    let source = Arc::new(FakeBatteryStateSource::always(on_battery()));
    let sampler = rig.sampler_with(Arc::clone(&source) as Arc<dyn BatteryStateSource>, settings());
    assert_eq!(source.reads(), 1, "включённый журнал прогрел кэш одним чтением");
    assert_eq!(
        sampler.counters().samples_emitted,
        0,
        "прогрев записей `power_sample` не пишет"
    );
    source.push_answer(Ok(charging_on_usb()));
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };

    sampler.note_thermal_reading(&reading(ThermalStatus::Severe, ThermalHeadroom::Measured(0.75)));
    sampler.note_thermal_reading(&reading(ThermalStatus::None, ThermalHeadroom::Unavailable));
    assert!(sampler.flush(FLUSH_TIMEOUT));
    recording.end().expect("закрыт");

    let samples = power_samples(&path);
    assert_eq!(samples.len(), 2, "два показания — две записи: {samples:?}");
    let first = &samples[0];
    assert_eq!(first["thermal_status"], "severe");
    assert_eq!(first["headroom"], 0.75);
    assert_eq!(first["battery_temp_dc"], 358, "первое чтение — зарядка по USB");
    assert_eq!(first["charging"], "charging");
    assert_eq!(first["power_source"], "usb");
    assert_eq!(first["battery_level_pct"], 65);
    assert!(
        first["t"].as_i64().is_some_and(|t| t > 0),
        "время записи поставил приёмник: {first}"
    );
    let second = &samples[1];
    assert_eq!(second["thermal_status"], "none");
    assert!(
        second.get("headroom").is_none(),
        "платформа не дала запас — поля нет: {second}"
    );
    assert_eq!(
        second["battery_temp_dc"], 312,
        "второе чтение — постоянный ответ: на батарее"
    );
    assert_eq!(second["charging"], "discharging");
    assert_eq!(second["power_source"], "unplugged");
    assert!(
        second["t"].as_i64() >= first["t"].as_i64(),
        "порядок записей совпадает с порядком показаний"
    );
    assert_eq!(source.reads(), 3, "прогрев + ровно по чтению на показание");
    assert_eq!(sampler.counters().samples_emitted, 2);
}

#[test]
fn a_switched_off_journal_never_reads_the_battery_and_writes_nothing() {
    let rig = Rig::new("env-off", Some("off"));
    let source = Arc::new(FakeBatteryStateSource::always(on_battery()));
    let sampler = rig.sampler_with(Arc::clone(&source) as Arc<dyn BatteryStateSource>, settings());

    for _ in 0..3 {
        sampler.note_thermal_reading(&reading(ThermalStatus::Light, ThermalHeadroom::Unavailable));
    }
    assert!(sampler.flush(FLUSH_TIMEOUT));

    assert_eq!(source.reads(), 0, "выключенный журнал — батарея не читается");
    assert_eq!(sampler.counters().samples_emitted, 0);
    assert_eq!(sampler.counters().readings_dropped, 0, "передачи не было вовсе");
}

#[test]
fn without_a_battery_source_nothing_is_written_and_nothing_breaks() {
    let rig = Rig::new("env-detached", Some("on"));
    let sampler = EnvironmentSampler::new(rig.recorder.link().sink().clone());
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };

    sampler.note_thermal_reading(&reading(ThermalStatus::Light, ThermalHeadroom::Unavailable));
    assert!(sampler.flush(FLUSH_TIMEOUT), "потока нет — ждать нечего");
    assert_eq!(
        sampler.power_at_start(),
        None,
        "источника нет — питания для заголовка нет"
    );
    recording.end().expect("закрыт");

    assert!(power_samples(&path).is_empty());
}

#[test]
fn a_failed_battery_read_still_writes_the_sample_with_unknown_fields_and_counts_the_failure() {
    let rig = Rig::new("env-failing", Some("on"));
    let source = Arc::new(FakeBatteryStateSource::always_failing(
        BatteryStateError::PlatformCallFailed {
            reason: "binder".to_owned(),
        },
    ));
    let sampler = rig.sampler_with(Arc::clone(&source) as Arc<dyn BatteryStateSource>, settings());
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };

    sampler.note_thermal_reading(&reading(ThermalStatus::Moderate, ThermalHeadroom::Measured(0.5)));
    // Источник «выздоровел»: следующая запись снова с батареей.
    assert!(sampler.flush(FLUSH_TIMEOUT));
    source.set_steady(Ok(on_battery()));
    sampler.note_thermal_reading(&reading(ThermalStatus::Moderate, ThermalHeadroom::Measured(0.6)));
    assert!(sampler.flush(FLUSH_TIMEOUT));
    recording.end().expect("закрыт");

    let samples = power_samples(&path);
    assert_eq!(samples.len(), 2, "сбой батареи запись не отменяет");
    let failed = &samples[0];
    assert_eq!(failed["thermal_status"], "moderate", "нагрев из показания на месте");
    assert_eq!(failed["headroom"], 0.5);
    assert_eq!(failed["charging"], "unknown");
    assert_eq!(failed["power_source"], "unknown");
    assert!(
        failed.get("battery_temp_dc").is_none(),
        "нет чтения — нет числа, а не 0: {failed}"
    );
    assert!(failed.get("battery_level_pct").is_none(), "{failed}");
    assert_eq!(
        samples[1]["charging"], "discharging",
        "после восстановления поля вернулись"
    );
    assert_eq!(samples[1]["battery_level_pct"], 64);
    let counters = sampler.counters();
    assert_eq!(
        counters.battery_read_failures, 2,
        "сбой прогрева и сбой на показании — по счёту"
    );
    assert_eq!(counters.samples_emitted, 2);
}

#[test]
fn the_failure_log_speaks_on_the_first_occurrence_and_then_every_nth() {
    let turns: Vec<u64> = (1..=70).filter(|occurrence| warn_turn(*occurrence, 30)).collect();
    assert_eq!(turns, [1, 31, 61], "первое всегда, потом каждое 30-е");
    assert!(!warn_turn(0, 30), "нулевого повторения не бывает");
    assert!(warn_turn(5, 1), "every = 1 — каждое");
    assert!(warn_turn(7, 0), "every = 0 не делит на ноль и означает «каждое»");
}

/// Источник, чтение которого ждёт разрешения теста: имитирует зависший вызов системы.
pub(crate) struct GatedSource {
    started: Mutex<Sender<()>>,
    gate: Mutex<Receiver<()>>,
}

impl GatedSource {
    pub(crate) fn new() -> (Arc<Self>, Receiver<()>, Sender<()>) {
        let (started_tx, started_rx) = channel();
        let (gate_tx, gate_rx) = channel();
        let source = Arc::new(Self {
            started: Mutex::new(started_tx),
            gate: Mutex::new(gate_rx),
        });
        (source, started_rx, gate_tx)
    }
}

impl BatteryStateSource for GatedSource {
    fn battery_state_now(&self) -> Result<BatteryState, BatteryStateError> {
        self.started
            .lock()
            .expect("замок")
            .send(())
            .expect("тест ждёт начала чтения");
        // Ждём разрешения теста; отпущенный тестом отправитель = «читаем без задержки».
        let _ = self.gate.lock().expect("замок").recv();
        Ok(on_battery())
    }
}

#[test]
fn a_stuck_battery_read_never_blocks_the_sender_and_overflow_is_counted_not_lost_silently() {
    let rig = Rig::new("env-overflow", Some("on"));
    let (source, started, gate) = GatedSource::new();
    // Журнал уже включён: поток чтения сразу застревает в прогреве кэша — это и есть «зависший вызов системы».
    let sampler = rig.sampler_attached(
        source,
        EnvironmentSettings {
            mailbox_capacity: 2,
            ..settings()
        },
    );
    let recording = rig.recorder.link().recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    let steady = reading(ThermalStatus::Light, ThermalHeadroom::Unavailable);

    started
        .recv_timeout(FLUSH_TIMEOUT)
        .expect("поток чтения застрял в первом чтении");
    // Ящик на двоих: два показания встают в очередь, остальные теряются со счётчиком, отправитель не ждёт.
    for _ in 0..5 {
        sampler.note_thermal_reading(&steady);
    }
    assert_eq!(
        sampler.counters().readings_dropped,
        3,
        "5 отправлено, 2 влезли, 3 потеряны"
    );

    drop(gate); // чтения больше не ждут разрешения
    assert!(sampler.flush(FLUSH_TIMEOUT));
    recording.end().expect("закрыт");
    assert_eq!(
        power_samples(&path).len(),
        2,
        "записаны 2 принятых показания; прогрев записи не даёт"
    );
}

#[test]
fn the_header_power_comes_from_the_cache_of_the_sampler_without_a_new_read() {
    let rig = Rig::new("env-cache", Some("on"));
    let source = Arc::new(FakeBatteryStateSource::always(charging_on_usb()));
    let sampler = rig.sampler_with(Arc::clone(&source) as Arc<dyn BatteryStateSource>, settings());

    sampler.note_thermal_reading(&reading(ThermalStatus::None, ThermalHeadroom::Unavailable));
    assert!(sampler.flush(FLUSH_TIMEOUT));
    let reads_before = source.reads();
    let at_start = sampler.power_at_start().expect("кэш свежий");

    assert_eq!(at_start.charging, frame_journal::record::ChargingState::Charging);
    assert_eq!(at_start.power_source, frame_journal::record::PowerSource::Usb);
    assert_eq!(at_start.battery_temp_dc, Some(358));
    assert_eq!(at_start.battery_level_pct, Some(65));
    assert_eq!(source.reads(), reads_before, "заголовок взял кэш, систему не звал");
}

#[test]
fn an_empty_cache_never_blocks_the_start_and_the_header_simply_has_no_power() {
    let rig = Rig::new("env-nonblocking", Some("on"));
    let (stuck, started, gate) = GatedSource::new();
    // Прогрев кэша застрял в «вызове системы»: кэш пуст, пока тест не отпустит чтение.
    let sampler = rig.sampler_attached(stuck, settings());
    started.recv_timeout(FLUSH_TIMEOUT).expect("прогрев начался");

    let began = Instant::now();
    let at_start = sampler.power_at_start();
    let waited = began.elapsed();

    assert_eq!(at_start, None, "кэша нет — поля нет");
    assert!(
        waited < Duration::from_secs(1),
        "старт записи не ждёт чтения: {waited:?}"
    );
    assert_eq!(
        sampler.counters().headers_without_power,
        1,
        "заголовок без питания посчитан"
    );
    drop(gate);
    assert!(sampler.flush(FLUSH_TIMEOUT));
    assert!(
        sampler.power_at_start().is_some(),
        "прогрев закончился — следующий заголовок берёт кэш"
    );
}

#[test]
fn a_stale_cache_is_not_trusted_and_is_not_refreshed_by_the_start() {
    let rig = Rig::new("env-stale", Some("on"));
    let source = Arc::new(FakeBatteryStateSource::always(on_battery()));
    let short_memory = EnvironmentSettings {
        max_cache_age: Duration::from_millis(1),
        ..settings()
    };
    let sampler = rig.sampler_with(Arc::clone(&source) as Arc<dyn BatteryStateSource>, short_memory);
    assert_eq!(source.reads(), 1);
    // Журнал мог час быть выключен: кэш старше допустимого — старое состояние в заголовок не идёт.
    std::thread::sleep(Duration::from_millis(30));

    assert_eq!(sampler.power_at_start(), None);
    assert_eq!(
        source.reads(),
        1,
        "старт записи систему не читает и чтение не заказывает"
    );
}

#[test]
fn a_failed_warm_up_leaves_the_header_without_power_and_is_counted() {
    let rig = Rig::new("env-header-fail", Some("on"));
    let failing = Arc::new(FakeBatteryStateSource::always_failing(BatteryStateError::NotAttached));
    let sampler = rig.sampler_with(Arc::clone(&failing) as Arc<dyn BatteryStateSource>, settings());

    assert_eq!(sampler.power_at_start(), None, "сбой чтения — поля нет");
    assert_eq!(sampler.counters().battery_read_failures, 1);
    assert_eq!(sampler.counters().headers_without_power, 1);
}

#[test]
fn enabling_the_journal_warms_the_cache_with_exactly_one_read_and_no_sample_then_the_start_uses_it() {
    let directory = TempDirectory::new("env-enable");
    let recorder = start_recorder(directory.path(), Some("on"));
    let link = recorder.link().clone();
    let source = Arc::new(FakeBatteryStateSource::always(charging_on_usb()));
    // Журнал ещё не включён настройками: источник подключён, чтений нет (ноль работы).
    assert!(link.attach_battery_source(
        Arc::clone(&source) as Arc<dyn BatteryStateSource>,
        Duration::from_secs(2)
    ));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert_eq!(source.reads(), 0, "журнал выключен — батарея не читается");
    assert_eq!(link.recording_journal().start_environment().power_at_start, None);

    // Включение: служба применила желаемое состояние — поток чтения прогревает кэш.
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert_eq!(source.reads(), 1, "ровно одно чтение ради кэша");
    // Ещё одна настройка (кэш свежий): повторных чтений нет.
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert_eq!(source.reads(), 1, "свежий кэш не перечитывается");

    let recording = link.recording_journal();
    let at_start = recording.start_environment().power_at_start.expect("кэш тёплый");
    assert_eq!(at_start.power_source, frame_journal::record::PowerSource::Usb);
    assert_eq!(at_start.battery_level_pct, Some(65));
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    recording.end().expect("закрыт");
    assert!(
        power_samples(&path).is_empty(),
        "прогрев не пишет power_sample: запись только на показание монитора"
    );
    assert_eq!(source.reads(), 1, "старт записи систему не читал");
}

#[test]
fn a_journal_that_stays_off_never_reads_the_battery_even_when_settings_are_posted() {
    let directory = TempDirectory::new("env-stays-off");
    let recorder = start_recorder(directory.path(), Some("off"));
    let link = recorder.link().clone();
    let source = Arc::new(FakeBatteryStateSource::always(on_battery()));
    assert!(link.attach_battery_source(
        Arc::clone(&source) as Arc<dyn BatteryStateSource>,
        Duration::from_secs(2)
    ));
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::On));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));

    assert_eq!(source.reads(), 0, "launch_override=off сильнее настройки: ноль чтений");
    assert_eq!(link.recording_journal().start_environment().power_at_start, None);
}
