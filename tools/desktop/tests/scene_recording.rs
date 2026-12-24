//! Запись на сцене в настоящем приложении (RADV): что получил приёмник, что об этом говорят журнал «чёрного ящика»
//! и журнал прогона, и что гироскоп сцены доходит до стабилизатора.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use camera_contract::geometry::PixelSize;
use desktop_platform::recorder::{RecordingReport, RecordingState};
use raw_series::scene::synthetic::{SyntheticAxis, SyntheticMatrix, SyntheticMotion};
use serde_json::{Value, json};
use support::picture::{Field, wait_moving};
use support::scene_app::{
    PAUSE_BUTTON, SHUTTER, SceneLaunch, VIDEO_TAB, json_lines, notice, replay_journal, send, start_scene_with,
    stop_quickly, tap,
};
use support::scenes::SceneSpec;
use support::{FIRST_FRAME_DEADLINE, InProcessApp, gpu_turn, poll_until};

/// Время «датчика» первого кадра синтетической сцены, нс.
const FIRST_FRAME_NANOS: i64 = 5_000_000_000;
/// Кадров в длинной сцене: запись кончается раньше витка.
const LONG: u32 = 1200;
/// Сколько длится пауза записи в проверке.
const PAUSE: Duration = Duration::from_millis(900);

/// Приложение в режиме видео на сцене `spec` с «чёрным ящиком» по слоям `layers`.
fn start_video(label: &str, spec: SceneSpec, layers: &[&str]) -> Option<InProcessApp> {
    let launch = SceneLaunch {
        config: Some(json!({"flight_recorder": {"launch_override": "on", "layers": layers}})),
        ..SceneLaunch::default()
    };
    let app = start_scene_with(label, spec, launch, |_| {})?;
    wait_moving(&app, "сцена идёт", Field::Red);
    tap(&app, VIDEO_TAB);
    wait_moving(&app, "режим видео", Field::Red);
    Some(app)
}

fn report(app: &InProcessApp) -> Option<RecordingReport> {
    app.session().recordings.reports().pop()
}

/// Ждёт, пока приёмник получит не меньше `frames` кадров.
fn wait_received(app: &InProcessApp, frames: usize) {
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(50), || {
        (report(app)?.frames.len() >= frames).then_some(())
    })
    .unwrap_or_else(|| {
        panic!(
            "приёмник не получил {frames} кадров: {:?}",
            report(app).map(|r| r.frames.len())
        )
    });
}

/// Стоп записи: отчёт закрытой сессии и журнал «чёрного ящика», дописанный до подвала.
fn stop_recording(app: &InProcessApp) -> (RecordingReport, Vec<Value>) {
    tap(app, SHUTTER);
    let finished = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(50), || {
        report(app).filter(|report| report.state == RecordingState::Finished)
    })
    .unwrap_or_else(|| panic!("запись не остановилась; пометки {}", app.command("notices")));
    assert_file_holds(&finished);
    let journal = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(200), || {
        let path = journal_path(app)?;
        let lines = json_lines(&path);
        lines.iter().any(|line| line["k"] == "footer").then_some(lines)
    })
    .expect("журнал записи не дописан");
    (finished, journal)
}

/// Опубликованный ролик декодируется без ошибок и держит ровно принятые кадры.
fn assert_file_holds(report: &RecordingReport) {
    let file = report.published_file.as_ref().expect("ролик опубликован");
    let output = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-count_frames"])
        .args(["-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"])
        .arg(file)
        .output()
        .expect("ffprobe запускается");
    let complaints = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && complaints.trim().is_empty(), "{complaints}");
    let frames = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        frames.trim(),
        report.frames.len().to_string(),
        "кадры файла и приёмника"
    );
}

fn journal_path(app: &InProcessApp) -> Option<PathBuf> {
    std::fs::read_dir(app.data_dir().join("journals"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.to_string_lossy().ends_with(".journal.jsonl"))
}

fn of_kind<'a>(journal: &'a [Value], kind: &'a str) -> impl Iterator<Item = &'a Value> {
    journal.iter().filter(move |line| line["k"] == kind)
}

fn number(line: &Value, key: &str) -> i64 {
    line[key].as_i64().unwrap_or_else(|| panic!("нет поля {key}: {line}"))
}

/// Кадры сцены, отданные приложению: время «датчика» → запись журнала прогона. Журнал идущего прогона пишется
/// пачками, поэтому ждём, пока он дойдёт до кадра `through`.
fn scene_frames(app: &InProcessApp, through: i64) -> BTreeMap<i64, Value> {
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        let frames: BTreeMap<i64, Value> = replay_journal(app)
            .into_iter()
            .filter(|line| line["kind"] == "frame" && line["outcome"] == "delivered" && line["role"] == "primary")
            .map(|line| (number(&line, "pc_ns"), line))
            .collect();
        frames
            .keys()
            .next_back()
            .is_some_and(|&last| last >= through)
            .then_some(frames)
    })
    .expect("журнал прогона не дописался")
}

/// Кадр «файла»: время «датчика» картинки и чем он был — живым кадром или копией на время смены потока.
struct FileFrame {
    sensor_ns: i64,
    held: bool,
}

/// Приёмник и журнал «чёрного ящика» говорят об одном и том же; возвращает кадры файла по порядку.
fn agreed_frames(receiver: &RecordingReport, journal: &[Value]) -> Vec<FileFrame> {
    assert_eq!(receiver.repeated_frames, 0);
    assert_eq!(receiver.missing_frames, 0);
    assert_eq!(receiver.frames_after_close, 0);
    assert_eq!(receiver.forced_pts_steps, 0);
    let received: Vec<(i64, i64)> = receiver
        .frames
        .iter()
        .map(|frame| (i64::from(frame.present_id), frame.pts_ns))
        .collect();
    let presented: Vec<(i64, i64)> = of_kind(journal, "encoder_present")
        .filter(|line| line["outcome"] == "presented")
        .map(|line| (number(line, "present_id"), number(line, "pts_ns")))
        .collect();
    assert_eq!(received, presented, "приёмник и encoder_present расходятся");
    let submitted: BTreeMap<i64, &Value> = of_kind(journal, "encoder_submit")
        .filter(|line| line["outcome"] == "queued")
        .map(|line| (number(line, "pts_ns"), line))
        .collect();
    receiver
        .frames
        .iter()
        .map(|frame| {
            let submit = submitted.get(&frame.pts_ns).expect("кадр файла без encoder_submit");
            FileFrame {
                sensor_ns: number(submit, "sensor_ns"),
                held: submit["kind"] == "held_transition",
            }
        })
        .collect()
}

/// Живые кадры файла; каждый кадр сцены среди них не больше одного раза.
fn live_once(frames: &[FileFrame]) -> Vec<i64> {
    let live: Vec<i64> = frames
        .iter()
        .filter(|frame| !frame.held)
        .map(|frame| frame.sensor_ns)
        .collect();
    assert_eq!(
        live.iter().collect::<BTreeSet<_>>().len(),
        live.len(),
        "кадр сцены в файле дважды"
    );
    live
}

/// Самый большой шаг между соседними значениями.
fn largest_step(values: &[i64]) -> i64 {
    values.windows(2).map(|pair| pair[1] - pair[0]).max().unwrap_or(0)
}

/// Запись с паузой: каждый кадр сцены вне паузы в файле ровно раз, шкала файла без разрыва, журнал согласен.
#[test]
fn a_recording_with_a_pause_holds_every_scene_frame_once_on_a_continuous_timeline() {
    let _turn = gpu_turn();
    let Some(app) = start_video("record", SceneSpec::plain(LONG), &["speed_encoder"]) else {
        return;
    };
    tap(&app, SHUTTER);
    wait_received(&app, 60);
    tap(&app, PAUSE_BUTTON);
    std::thread::sleep(PAUSE);
    let paused_at = report(&app).expect("сессия").frames.len();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        report(&app).expect("сессия").frames.len(),
        paused_at,
        "на паузе кадры идут в файл"
    );
    tap(&app, PAUSE_BUTTON);
    wait_received(&app, paused_at + 60);
    let silence = notice(&app, "recording.audio").expect("нет пометки о тишине вместо звука");
    assert!(silence.contains("тишина"), "{silence}");

    let (receiver, journal) = stop_recording(&app);

    let frames = agreed_frames(&receiver, &journal);
    assert!(frames.iter().all(|frame| !frame.held), "копии кадров без смены потока");
    let sensors = live_once(&frames);
    let scene = scene_frames(&app, sensors[sensors.len() - 1]);
    assert!(
        sensors.iter().all(|sensor| scene.contains_key(sensor)),
        "в файле не кадр сцены"
    );
    let file: Vec<i64> = receiver.frames.iter().map(|frame| frame.file_pts_us).collect();
    assert!(file.windows(2).all(|pair| pair[0] < pair[1]), "шкала файла не растёт");
    assert!(
        largest_step(&file) < 100_000,
        "пауза попала в файл: {} мкс",
        largest_step(&file)
    );
    let pause = largest_step(&sensors);
    assert!(pause > 500_000_000, "паузы не видно по времени кадров: {pause} нс");
    // Кадры сцены между первым и последним кадром файла, кроме паузы, в файле все (кроме краёв паузы).
    let paused_after = sensors
        .windows(2)
        .position(|pair| pair[1] - pair[0] == pause)
        .expect("пауза");
    let expected = scene
        .range(sensors[0]..=sensors[paused_after])
        .chain(scene.range(sensors[paused_after + 1]..=sensors[sensors.len() - 1]))
        .count();
    assert!(
        expected - sensors.len() <= expected / 50,
        "в файле {} из {expected}",
        sensors.len()
    );
    assert!(receiver.audio_sample_frames > 0, "дорожка звука пуста");
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Запись через стык витка: одна сессия, шкала файла без дыры, живые кадры обоих витков по разу.
///
/// Виток — новый поток, и приложение поступает как при смене камеры на телефоне: кадры, ещё стоявшие в окне
/// «взгляда вперёд», в файл не идут (журнал называет каждый), вместо них — копии последнего показанного.
#[test]
fn a_recording_runs_through_the_end_of_a_lap() {
    let _turn = gpu_turn();
    const FRAMES: i64 = 150;
    let Some(app) = start_video("record-lap", SceneSpec::plain(FRAMES as u32), &["speed_encoder"]) else {
        return;
    };
    let lap = |app: &InProcessApp| app.command("playback")["report"]["lap"].as_u64().unwrap_or(0);
    let first = lap(&app);
    tap(&app, SHUTTER);
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        (lap(&app) >= first + 2).then_some(())
    })
    .expect("витки не идут");

    let (receiver, journal) = stop_recording(&app);

    let live = live_once(&agreed_frames(&receiver, &journal));
    let scene = scene_frames(&app, live[live.len() - 1]);
    let laps: BTreeSet<i64> = live.iter().map(|sensor| number(&scene[sensor], "lap")).collect();
    assert!(laps.len() >= 2, "запись не перешла стык: {laps:?}");
    let file: Vec<i64> = receiver.frames.iter().map(|frame| frame.file_pts_us).collect();
    assert!(file.windows(2).all(|pair| pair[0] < pair[1]), "шкала файла не растёт");
    assert!(
        largest_step(&file) < 100_000,
        "дыра в файле на стыке: {} мкс",
        largest_step(&file)
    );
    // Чего нет среди живых кадров файла, то названо в журнале и стояло в хвосте витка.
    let named: BTreeSet<i64> = of_kind(&journal, "event")
        .filter(|line| line["event"] == "frame_discarded" && line["cause"] == "stream_ended")
        .map(|line| number(line, "sensor_ns"))
        .collect();
    let written: BTreeSet<i64> = live.iter().copied().collect();
    for (sensor, frame) in scene.range(live[0]..=live[live.len() - 1]) {
        if !written.contains(sensor) {
            assert!(
                number(frame, "index") >= FRAMES - 10,
                "потерян кадр не из хвоста витка: {frame}"
            );
            assert!(named.contains(sensor), "кадр пропал без имени: {frame}");
        }
    }
    assert_eq!(app.session().recordings.reports().len(), 1);
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Гироскоп сцены доходит до стабилизатора: на известную тряску вокруг оси X устройства поправка задней камеры —
/// вокруг оси Y камеры, того же знака и той величины, какую продукт считает для камеры с оптической стабилизацией.
#[test]
fn a_known_shake_in_the_scene_gyro_reaches_the_stabilizer_with_its_sign_and_size() {
    let _turn = gpu_turn();
    const FREQUENCY_HZ: f32 = 5.0;
    let motion = SyntheticMotion::TriangleShake {
        axis: SyntheticAxis::X,
        amplitude_rad: 0.004,
        frequency_hz: FREQUENCY_HZ,
    };
    let mut spec = SceneSpec::plain(LONG);
    spec.appearance.motion = motion;
    // Оптика и оси берутся из профиля телефона, а он считает в пикселях настоящей матрицы задней камеры.
    spec.appearance.matrix = SyntheticMatrix::Binned(PixelSize::new(4080, 3072));
    let Some(app) = start_video("gyro", spec, &["stabilization"]) else {
        return;
    };
    tap(&app, SHUTTER);
    wait_received(&app, 150);

    let (_, journal) = stop_recording(&app);

    let inputs: BTreeMap<i64, &Value> = of_kind(&journal, "stab_input")
        .map(|line| (number(line, "sensor_ns"), line))
        .collect();
    let scene = scene_frames(&app, *inputs.keys().next_back().expect("входы стабилизатора"));
    // Оси профиля задней камеры: поворот устройства вокруг X — это поворот камеры вокруг −Y.
    let geometry = &inputs.values().next().expect("входы стабилизатора")["geometry"];
    assert_eq!(
        geometry["gyro_axes"],
        json!([0.0, -1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, -1.0])
    );
    assert_eq!(geometry["source"], "profile");
    assert_eq!(geometry["ois"], "active_unreported");
    // Для каждой поправки — угол тряски в середине экспозиции кадра.
    let pairs: Vec<(f64, [f64; 3])> = of_kind(&journal, "stab_frame")
        .filter(|line| line["outcome"] == "ready")
        .map(|line| {
            let sensor = number(line, "sensor_ns");
            let timing = &inputs[&sensor]["timing"];
            let half = (number(timing, "exposure_ns") + number(timing, "readout_skew_ns")) / 2;
            let frame = &scene[&sensor];
            let middle = number(frame, "scene_ns") + half - FIRST_FRAME_NANOS;
            let angle = motion.shake_angle_rad(middle as f64 * 1e-9).expect("тряска задана");
            let correction = std::array::from_fn(|axis| line["correction"][axis].as_f64().expect("поправка"));
            (angle, correction)
        })
        .skip(30)
        .collect();
    assert!(pairs.len() > 60, "готовых поправок {}", pairs.len());
    let power: f64 = pairs.iter().map(|(angle, _)| angle * angle).sum();
    let slope = |axis: usize| {
        pairs
            .iter()
            .map(|(angle, correction)| angle * correction[axis])
            .sum::<f64>()
            / power
    };
    // Что останется на поправку (независимый вывод): окно сглаживания пропускает долю K тряски (формула окна
    // 3(sin x − x cos x)/x³, x = ω·полуширина), а оптический стабилизатор камеры 2 гасит 93 % мелкой дрожи сам.
    const OIS_PASSTHROUGH: f64 = 0.07;
    let half_width_ns = of_kind(&journal, "stab_frame")
        .last()
        .map(|line| number(&line["look_ahead"], "half_width_ns"))
        .expect("кадры стабилизатора");
    let x = std::f64::consts::TAU * f64::from(FREQUENCY_HZ) * half_width_ns as f64 * 1e-9;
    let window_gain = 3.0 * (x.sin() - x * x.cos()) / x.powi(3);
    let expected = (1.0 - window_gain) * OIS_PASSTHROUGH;
    assert!(
        (slope(1) / expected - 1.0).abs() < 0.3,
        "поправка по Y: наклон {}, ожидался {expected}",
        slope(1)
    );
    assert!(
        slope(0).abs() < 0.005 && slope(2).abs() < 0.005,
        "чужие оси: {} {}",
        slope(0),
        slope(2)
    );
    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Запись через стоп-кадр: приёмник получает кадры и на нём, шкала файла без разрыва, ничего не потеряно, а после
/// «играть» сцена идёт со следующего кадра. Остановка быстрая и на медленном темпе.
#[test]
fn a_recording_runs_through_a_still_frame_on_a_continuous_timeline() {
    let _turn = gpu_turn();
    let Some(app) = start_video("record-still", SceneSpec::plain(LONG), &["speed_encoder"]) else {
        return;
    };
    tap(&app, SHUTTER);
    wait_received(&app, 60);
    send(&app, "pause");
    let still_from = report(&app).expect("сессия").frames.len();
    wait_received(&app, still_from + 90);
    assert_eq!(app.command("playback")["report"]["state"], "still_frame");
    send(&app, "resume");
    let resumed_at = report(&app).expect("сессия").frames.len();
    wait_received(&app, resumed_at + 60);

    let (receiver, journal) = stop_recording(&app);

    let sensors = live_once(&agreed_frames(&receiver, &journal));
    let scene = scene_frames(&app, sensors[sensors.len() - 1]);
    let file: Vec<i64> = receiver.frames.iter().map(|frame| frame.file_pts_us).collect();
    assert!(file.windows(2).all(|pair| pair[0] < pair[1]), "шкала файла не растёт");
    assert!(
        largest_step(&file) < 100_000,
        "дыра в файле на стоп-кадре: {} мкс",
        largest_step(&file)
    );
    // Индексы кадров сцены в файле: повторы стоп-кадра — один и тот же индекс подряд, дальше — следующий за ним.
    let indices: Vec<i64> = sensors.iter().map(|sensor| number(&scene[sensor], "index")).collect();
    let longest_hold = indices.chunk_by(|left, right| left == right).map(<[i64]>::len).max();
    assert!(longest_hold >= Some(60), "стоп-кадра в файле нет: {longest_hold:?}");
    assert!(
        indices
            .windows(2)
            .all(|pair| pair[1] == pair[0] || pair[1] == pair[0] + 1),
        "кадры сцены потеряны или идут не по порядку"
    );

    send(&app, "speed 0.25");
    stop_quickly(app);
}
