//! Часы платформы на собранном приложении (`sim-09`): всё приложение получает подставные часы, у которых ВСЕ ТРИ
//! шкалы (`Instant`, `MONOTONIC`, `BOOTTIME`) уведены от настоящих на недели, а время идёт вдвое быстрее настоящего.
//! Пока идёт «насос», они идут; остановленный насос — стоящее время, как на паузе симулятора.
//!
//! Если какая-то часть приложения читает системные часы напрямую, это видно по результату: метка записи журнала
//! окажется в стороне, срок истечёт, пока часы стоят, или смешанный срок (поставлен по одним часам, проверен по
//! другим) не наступит никогда либо наступит сразу.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::{SystemTimeSource, TimeReadError, TimeSource};
use video_contract::PcmBitDepth;

use super::app::{AppSpec, LaunchedApp, launch_pc_app_with_time};
use super::config::ConfigSpec;
use super::gpu_lock::{lock_gpu, skip_if_gpu_missing};
use super::hevc::{ClipSize, generate_clip_sized};
use super::journal::{JournalFile, read_journals_when_complete};
use super::scratch::Scratch;
use super::video_file::{external_tools_missing, probe_video_stream};

/// Сдвиги шкал порта от настоящих. Они разные, чтобы не совпала и разность `BOOTTIME − MONOTONIC`; у `BOOTTIME`
/// сдвиг больше, потому что на настоящем устройстве он не отстаёт от `MONOTONIC`.
const INSTANT_SHIFT: Duration = Duration::from_secs(1_000_000);
const MONOTONIC_SHIFT_NS: i64 = 1_000_000_000_000_000;
const BOOTTIME_SHIFT_NS: i64 = 2_000_000_000_000_000;
/// Во сколько раз часы порта быстрее настоящих: срок, отмеренный мимо порта, кончится не тогда.
const TEMPO: u32 = 2;
/// Самый долгий настоящий сон ждущего: насос двигает время, никого не будя.
const RECHECK: Duration = Duration::from_millis(1);
/// Срок сторожа «камера молчит» в этих тестах — самый короткий из разрешённых конфигом.
const SILENCE_TIMEOUT: Duration = Duration::from_millis(2_500);
/// Сколько настоящего времени часы стоят: заведомо дольше срока сторожа.
const FROZEN_FOR: Duration = Duration::from_millis(3_500);
/// Интервал повторов строки итога (умолчание продукта `result_echo.interval_ms`).
const ECHO_INTERVAL: Duration = Duration::from_millis(1_000);
/// Длина записи сценария: заведомо дольше всего теста, чтобы запись не кончил сам сценарий.
const RECORDING_MS: u32 = 30_000;
/// Длина записи с действиями: пауза, продолжение и снимок успевают пройти.
const ACTIONS_RECORDING_MS: u32 = 6_000;
/// Сколько пакетов кодера значит «запись идёт».
const RECORDING_STARTED_PACKETS: u64 = 8;

/// Часы, уведённые от настоящих по всем трём шкалам; двигает их только тест.
#[derive(Debug)]
struct ShiftedTimeSource {
    instant_origin: Instant,
    monotonic_origin_ns: i64,
    boottime_origin_ns: i64,
    elapsed_ns: AtomicU64,
}

impl ShiftedTimeSource {
    fn start() -> Arc<Self> {
        let monotonic = SystemTimeSource.monotonic().expect("CLOCK_MONOTONIC").as_nanos();
        let boottime = SystemTimeSource.boottime().expect("CLOCK_BOOTTIME").as_nanos();
        Arc::new(Self {
            instant_origin: Instant::now() + INSTANT_SHIFT,
            monotonic_origin_ns: monotonic + MONOTONIC_SHIFT_NS,
            boottime_origin_ns: boottime + BOOTTIME_SHIFT_NS,
            elapsed_ns: AtomicU64::new(0),
        })
    }

    fn advance(&self, step: Duration) {
        let step_ns = u64::try_from(step.as_nanos()).expect("шаг часов помещается в u64");
        self.elapsed_ns.fetch_add(step_ns, Ordering::SeqCst);
    }

    fn elapsed_ns(&self) -> u64 {
        self.elapsed_ns.load(Ordering::SeqCst)
    }
}

impl TimeSource for ShiftedTimeSource {
    fn instant(&self) -> Instant {
        self.instant_origin + Duration::from_nanos(self.elapsed_ns())
    }

    fn monotonic(&self) -> Result<MonotonicNanos, TimeReadError> {
        Ok(MonotonicNanos::from_nanos(
            self.monotonic_origin_ns.saturating_add_unsigned(self.elapsed_ns()),
        ))
    }

    fn boottime(&self) -> Result<BoottimeNanos, TimeReadError> {
        Ok(BoottimeNanos::from_nanos(
            self.boottime_origin_ns.saturating_add_unsigned(self.elapsed_ns()),
        ))
    }

    fn real_wait(&self, remaining: Duration) -> Duration {
        remaining.min(RECHECK)
    }
}

/// Подставные часы и поток, который двигает их в [`TEMPO`] раз быстрее настоящих.
struct PumpedClock {
    time: Arc<ShiftedTimeSource>,
    /// Метка `BOOTTIME` начала часов: всё, что приложение метит по порту, не меньше неё.
    boottime_origin_ns: i64,
    stop: Arc<AtomicBool>,
    pump: Option<JoinHandle<()>>,
}

impl PumpedClock {
    fn start() -> Self {
        let time = ShiftedTimeSource::start();
        let mut clock = Self {
            boottime_origin_ns: time.boottime_origin_ns,
            time,
            stop: Arc::new(AtomicBool::new(false)),
            pump: None,
        };
        clock.run();
        clock
    }

    /// Пускает время.
    fn run(&mut self) {
        self.stop.store(false, Ordering::Release);
        let time = Arc::clone(&self.time);
        let stop = Arc::clone(&self.stop);
        self.pump = Some(thread::spawn(move || {
            let mut last = Instant::now();
            while !stop.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
                let now = Instant::now();
                time.advance((now - last) * TEMPO);
                last = now;
            }
        }));
    }

    /// Останавливает время.
    fn freeze(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(pump) = self.pump.take() {
            pump.join().expect("насос часов не падает");
        }
    }

    fn boottime_ns(&self) -> i64 {
        self.time.boottime().expect("ручные часы читаются").as_nanos()
    }
}

impl Drop for PumpedClock {
    fn drop(&mut self) {
        self.freeze();
    }
}

/// Приложение на часах `clock` с экраном. `None` — тест пропущен.
fn app_on_clock(
    label: &str,
    clock: &PumpedClock,
    clip_directory: &Scratch,
    adjust: impl FnOnce(&mut ConfigSpec),
) -> Option<LaunchedApp> {
    let clip = Arc::new(
        generate_clip_sized(
            clip_directory.path(),
            ClipSize {
                width: 1280,
                height: 720,
            },
        )
        .expect("клип HEVC собран ffmpeg"),
    );
    let mut config = ConfigSpec::new(label);
    config.no_camera_frames_timeout_ms =
        Some(u32::try_from(SILENCE_TIMEOUT.as_millis()).expect("срок помещается в u32"));
    config.video_budget_plan["duration_ms"] = json!(RECORDING_MS);
    adjust(&mut config);
    let app = launch_pc_app_with_time(
        label,
        AppSpec {
            config,
            shell_refusal: None,
            clip,
            wav_bit_depth: PcmBitDepth::Bits24,
        },
        clock.time.clone(),
    )
    .unwrap_or_else(|failed| panic!("приложение собрано на ручных часах: {}", failed.error));
    if skip_if_gpu_missing(app.gpu_failure()) {
        return None;
    }
    app.show_screen();
    Some(app)
}

/// То же приложение, уже пишущее видео (сценарий `video-budget`).
fn recording_app(label: &str, clock: &PumpedClock, clip_directory: &Scratch) -> Option<LaunchedApp> {
    let app = app_on_clock(label, clock, clip_directory, |_| {})?;
    app.start_scenario("video-budget");
    let deadline = Instant::now() + Duration::from_secs(60);
    while app.handles.recorder.packets_emitted() < RECORDING_STARTED_PACKETS {
        assert!(Instant::now() < deadline, "запись не началась за минуту");
        thread::sleep(Duration::from_millis(10));
    }
    Some(app)
}

/// Камера замолкает, уже отданные кадры доходят до рендера, и только потом время встаёт.
fn silence_camera_and_freeze(app: &LaunchedApp, clock: &mut PumpedClock) -> i64 {
    app.handles.operator.fall_silent();
    thread::sleep(Duration::from_millis(400));
    clock.freeze();
    clock.boottime_ns()
}

fn only_journal(app: &LaunchedApp) -> JournalFile {
    let mut journals = read_journals_when_complete(&app.journal_directory);
    assert_eq!(journals.len(), 1, "одна запись — один журнал");
    let journal = journals.remove(0);
    assert_eq!(
        journal.lines.last().map(|line| line["k"].clone()),
        Some(Value::from("footer")),
        "запись закрыта"
    );
    journal
}

fn number(line: &Value, key: &str) -> i64 {
    line[key].as_i64().unwrap_or_else(|| panic!("нет числа {key}: {line}"))
}

#[test]
fn recording_watchdog_waits_for_port_time_and_journal_is_on_the_port_scale() {
    if let Some(reason) = external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let _gpu = lock_gpu();
    let clip_directory = Scratch::new("port-clock-clip");
    let mut clock = PumpedClock::start();
    let Some(mut app) = recording_app("port-watchdog", &clock, &clip_directory) else {
        return;
    };

    let frozen_at_ns = silence_camera_and_freeze(&app, &mut clock);
    // Настоящего времени проходит больше срока сторожа, а по часам приложения — нисколько.
    thread::sleep(FROZEN_FOR);
    // Срок наступает на часах приложения; затем время снова идёт, чтобы файл дописался.
    clock.time.advance(SILENCE_TIMEOUT + Duration::from_millis(500));
    clock.run();
    let journal = only_journal(&app);
    app.shut_down().expect("приложение остановилось штатно");

    let auto_stops: Vec<&Value> = journal
        .of_kind("event")
        .into_iter()
        .filter(|line| line["event"] == "auto_stop")
        .collect();
    assert_eq!(auto_stops.len(), 1, "сторож остановил запись ровно раз: {auto_stops:?}");
    assert_eq!(auto_stops[0]["reason"], "camera_stream_error");
    let waited_ns = number(auto_stops[0], "t") - frozen_at_ns;
    assert!(
        waited_ns >= i64::try_from(SILENCE_TIMEOUT.as_nanos()).expect("срок"),
        "сторож сработал по часам приложения, а не по настоящим: через {waited_ns} нс после остановки времени"
    );

    // Все метки записей — на шкале порта.
    let stamped: Vec<i64> = journal.lines.iter().filter_map(|line| line["t"].as_i64()).collect();
    assert!(stamped.len() > 20, "в журнале есть записи: {}", stamped.len());
    let off_scale: Vec<&Value> = journal
        .lines
        .iter()
        .filter(|line| {
            line["t"]
                .as_i64()
                // Выше «сейчас» уезжает метка, сдвиг которой посчитан из часов разных источников.
                .is_some_and(|t| t < clock.boottime_origin_ns || t > clock.boottime_ns())
        })
        .collect();
    assert!(off_scale.is_empty(), "метки мимо часов приложения: {off_scale:?}");

    // Граница записи и метки кадров — на одной шкале: кадры есть и до границы (предыстория), и после неё.
    let start = journal
        .of_kind("action")
        .into_iter()
        .find(|line| line["action"] == "record_start")
        .expect("начало записи в журнале");
    let boundary_ns = number(start, "boundary_ns");
    assert!(
        boundary_ns >= clock.boottime_origin_ns,
        "граница по часам порта: {boundary_ns}"
    );
    let sensor_stamps: Vec<i64> = journal
        .of_kind("camera_frame")
        .iter()
        .map(|frame| number(frame, "sensor_ns"))
        .collect();
    assert!(
        sensor_stamps.iter().any(|stamp| *stamp < boundary_ns)
            && sensor_stamps.iter().any(|stamp| *stamp >= boundary_ns),
        "граница {boundary_ns} лежит внутри меток кадров {:?}…{:?}",
        sensor_stamps.first(),
        sensor_stamps.last()
    );

    let files = app.handles.recorder.files();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(probe_video_stream(&files[0]).decoded_frames > 0, "файл читается");
}

/// Пауза записи и фото во время неё идут по часам порта (срок снимка ставит приложение, а проверяет рендер), а
/// повторы итога маршрутизатор отсчитывает по тем же часам: на стоящих их нет, после сдвига — ровно один.
#[test]
fn pause_photos_and_result_repeats_follow_port_time() {
    if let Some(reason) = external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let _gpu = lock_gpu();
    let clip_directory = Scratch::new("port-clock-still-clip");
    let mut clock = PumpedClock::start();
    // Сценарий жмёт кнопки экрана: пауза, продолжение и снимок идут через службу видео и рекордер.
    let actions = |config: &mut ConfigSpec| {
        config.video_budget_plan["duration_ms"] = json!(ACTIONS_RECORDING_MS);
        config.video_budget_plan["actions"] = json!(["pause_resume", "still"]);
    };
    let Some(mut app) = app_on_clock("port-pause-still", &clock, &clip_directory, actions) else {
        return;
    };

    app.start_scenario("video-budget");
    let report = app.wait_scenario_result(Duration::from_secs(90));
    clock.freeze();
    assert_eq!(report["status"], "passed", "{report}");
    assert_eq!(report["report"]["violations"], json!([]), "{report}");

    let repeats_at_freeze = app.handles.output.result_repeats();
    assert_eq!(repeats_at_freeze, 0, "срок первого повтора ещё не наступил");
    thread::sleep(ECHO_INTERVAL + Duration::from_millis(500));
    assert_eq!(app.handles.output.result_repeats(), 0, "время стоит — повторов нет");

    clock.time.advance(ECHO_INTERVAL);
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.handles.output.result_repeats() == 0 {
        assert!(Instant::now() < deadline, "повтор итога не пришёл после сдвига часов");
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(100));
    assert_eq!(app.handles.output.result_repeats(), 1, "один срок — один повтор");
    app.shut_down().expect("приложение остановилось штатно");
}

#[test]
fn closing_the_app_while_time_stands_still_saves_the_recording() {
    if let Some(reason) = external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let _gpu = lock_gpu();
    let clip_directory = Scratch::new("port-clock-stop-clip");
    let mut clock = PumpedClock::start();
    let Some(mut app) = recording_app("port-frozen-exit", &clock, &clip_directory) else {
        return;
    };

    let frozen_at_ns = silence_camera_and_freeze(&app, &mut clock);
    app.shut_down().expect("приложение остановилось при стоящих часах");

    assert_eq!(clock.boottime_ns(), frozen_at_ns, "время так и стояло");
    let journal = only_journal(&app);
    let stop = journal
        .of_kind("action")
        .into_iter()
        .find(|line| line["action"] == "record_stop")
        .expect("стоп записи в журнале");
    assert_eq!(
        number(stop, "boundary_ns"),
        frozen_at_ns,
        "граница стопа — «сейчас» стоящих часов"
    );
    let files = app.handles.recorder.files();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(
        probe_video_stream(&files[0]).decoded_frames > 0,
        "файл дописан и читается"
    );
}
