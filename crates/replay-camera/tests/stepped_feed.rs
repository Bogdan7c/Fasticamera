//! Подача по шагам (`sim-10`): два прогона одной сцены дают одно и то же, как бы ни тормозил диск.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "тесты: отказ роняет тест с причиной"
)]

mod playback_support;
mod stepped_support;

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;

use camera_contract::control::CaptureIntent;
use camera_core::backend::DeviceGeneration;
use camera_core::backend_secondary::SecondarySupport;
use camera_source::{MaterialSegment, OrderOutcome, PhoneTempoError, TakeControlError, UpcomingFrame};
use playback_support::{
    Scene, auto_controls, camera, config, every_frame_stream, lines, plain, recorded, scene, scene_with, stream,
};
use raw_series::crc32c::crc32c;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticFrame, SyntheticFrameLayout};
use raw_series::scene::{SceneStream, SensorKind};
use replay_camera::device::VirtualDevicePlan;
use replay_camera::open_scene_source;
use shell_contract::audio_capture::AudioCaptureSpec;
use shell_contract::clock::BoottimeNanos;
use shell_contract::turns;
use stepped_support::{Driver, Run, Step, Tempo};

/// Диск, заметно более медленный, чем темп кадров.
const SLOW_DISK: Duration = Duration::from_millis(25);
const MS: i64 = 1_000_000;

/// Байты, которые сцена положила на диск для этого кадра.
fn written_bytes(frame: &SyntheticFrame) -> Vec<u8> {
    SyntheticFrameLayout::SMALL.frame_bytes(SceneStream::Main, frame.header.frame.sequence)
}

fn delivered_indices(steps: &[Step]) -> Vec<u64> {
    steps
        .iter()
        .map(|step| match &step.outcome {
            OrderOutcome::Delivered { frame, .. } => frame.index,
            other => panic!("кадр {:?} не доставлен: {other:?}", step.ordered),
        })
        .collect()
}

/// Весь прогон сцены камерой «2»: шаги и журнал.
fn whole_run(scene: &Scene, label: &str, read_delay: Duration) -> (Vec<Step>, Vec<serde_json::Value>) {
    let driver = Driver::start(
        scene,
        label,
        &Run {
            read_delay,
            ..Run::default()
        },
    );
    driver.start_camera("2");
    let steps = driver.play();
    (steps, driver.finish())
}

#[test]
fn a_slow_disk_changes_neither_frames_nor_sensors_nor_the_journal() {
    let scene = scene("stepped-same", plain(20));
    let written = recorded(&scene.truth, SceneStream::Main);

    let (fast, fast_journal) = whole_run(&scene, "fast", Duration::ZERO);
    let (slow, slow_journal) = whole_run(&scene, "slow", SLOW_DISK);

    assert_eq!(delivered_indices(&fast), (0..20).collect::<Vec<u64>>());
    for (step, record) in fast.iter().zip(&written) {
        let [frame] = step.frames.as_slice() else {
            panic!("на заказ приходит ровно один кадр: {}", step.frames.len());
        };
        assert_eq!(
            frame.bytes,
            written_bytes(record),
            "байты кадра {}",
            step.ordered.0.index
        );
        assert!(frame.full_result.is_some(), "ответ камеры пришёл с кадром");
    }
    assert!(
        fast.iter().skip(1).all(|step| !step.gyro.is_empty()),
        "гироскоп идёт перед каждым кадром"
    );
    assert_eq!(fast, slow, "медленный диск изменил то, что увидело приложение");
    assert_eq!(lines(&fast_journal, "frame").len(), 20);
    assert_eq!(fast_journal, slow_journal, "медленный диск изменил журнал прогона");
}

/// Переписывает длину и сумму всех печатей файла `name` в манифесте.
fn reseal(value: &mut serde_json::Value, name: &str, bytes: &[u8]) {
    match value {
        serde_json::Value::Object(fields) => {
            if fields.get("name").and_then(serde_json::Value::as_str) == Some(name) {
                fields.insert("bytes".to_owned(), bytes.len().into());
                fields.insert("crc32c".to_owned(), format!("{:08x}", crc32c(bytes)).into());
            }
            fields.values_mut().for_each(|field| reseal(field, name, bytes));
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|item| reseal(item, name, bytes)),
        _ => {}
    }
}

/// Кладёт в сцену журнал с этим заголовком и строками и перепечатывает манифест, как это делает приложение, закрывая
/// сцену.
fn write_journal(scene: &Scene, header: &str, lines: &[serde_json::Value]) {
    let manifest_path = scene.directory().join("series.json");
    let manifest = std::fs::read_to_string(&manifest_path).expect("манифест");
    let mut manifest: serde_json::Value = serde_json::from_str(&manifest).expect("манифест — JSON");
    let mut journal = format!("{header}\n");
    for (number, line) in lines.iter().enumerate() {
        let mut line = line.clone();
        let fields = line.as_object_mut().expect("объект");
        fields.insert("t".to_owned(), number.into());
        fields.insert("n".to_owned(), number.into());
        journal.push_str(&format!("{line}\n"));
    }
    let name = manifest["journal"]["file"]["name"]
        .as_str()
        .expect("имя журнала")
        .to_owned();
    // Печать журнала лежит и в связи, и в общем списке файлов сцены.
    reseal(&mut manifest, &name, journal.as_bytes());
    std::fs::write(scene.directory().join(name), journal).expect("журнал");

    let fields = manifest.as_object_mut().expect("объект");
    fields.remove("text_crc32c");
    let body = serde_json::to_string(&manifest).expect("манифест");
    let sealed = &body[1..];
    let text = format!("{{\"text_crc32c\":\"{:08x}\",{sealed}", crc32c(sealed.as_bytes()));
    std::fs::write(manifest_path, text).expect("манифест пишется");
}

/// Отметки доставки гироскопа `(метка кадра, потребитель, до какой метки)`.
fn delivery_lines(marks: &[(i64, &str, i64)]) -> Vec<serde_json::Value> {
    marks
        .iter()
        .enumerate()
        .map(|(number, (sensor_ns, consumer, until_ns))| {
            serde_json::json!({
                "k": "sensor_delivery", "consumer": consumer, "seq": number,
                "sensor_ns": sensor_ns, "gyro_until_ns": until_ns, "window": "complete",
            })
        })
        .collect()
}

#[test]
fn the_gyro_is_delivered_exactly_up_to_the_mark_of_the_phone() {
    let scene = scene("stepped-marks", plain(12));
    let written = recorded(&scene.truth, SceneStream::Main);
    let gyro: Vec<i64> = scene
        .truth
        .sensors
        .iter()
        .find(|sensor| sensor.descriptor.kind == SensorKind::Gyroscope)
        .expect("гироскоп в сцене")
        .samples
        .iter()
        .map(|sample| sample.time.as_nanos())
        .collect();
    let driver = Driver::start(&scene, "without-marks", &Run::default());
    driver.start_camera("2");
    let without_marks = driver.play();
    driver.finish();
    // Отметки намеренно и раньше, и позже кадра: «до сейчас» не может совпасть с ними случайно.
    let frame_times: Vec<i64> = without_marks.iter().map(|step| step.ordered.0.scene_ns).collect();
    assert_eq!(frame_times.len(), written.len());
    let mark = |index: usize| frame_times[index] + if index.is_multiple_of(2) { -5 * MS } else { 6 * MS };
    let marks: Vec<(i64, &str, i64)> = frame_times
        .iter()
        .enumerate()
        .flat_map(|(index, &sensor_ns)| {
            // Два потребителя на кадре, как на телефоне: шумодав обрабатывает кадр позже стабилизатора и видит дальше,
            // но отсчёты кадра отдаются по стабилизатору. У последнего кадра стабилизатор не читал: тогда по шумодаву.
            let stabilizer = (index + 1 < written.len()).then(|| (sensor_ns, "stabilizer", mark(index)));
            let denoise_later = if stabilizer.is_some() { 12 * MS } else { 0 };
            stabilizer
                .into_iter()
                .chain([(sensor_ns, "denoise", mark(index) + denoise_later)])
        })
        .collect();
    write_journal(&scene, r#"{"k":"header","schema":3}"#, &delivery_lines(&marks));

    let driver = Driver::start(&scene, "with-marks", &Run::default());
    driver.start_camera("2");
    let steps = driver.play();
    driver.finish();

    let mut last_seen = i64::MIN;
    for (index, step) in steps.iter().enumerate() {
        assert_eq!(
            step.frames[0].timestamp_ns, frame_times[index],
            "первый проход без сдвига"
        );
        last_seen = step.gyro.last().map_or(last_seen, |sample| sample.0);
        let expected = gyro.iter().copied().take_while(|&time| time <= mark(index)).last();
        assert_eq!(Some(last_seen), expected, "гироскоп перед кадром {index}");
    }
    assert_ne!(
        without_marks.iter().map(|step| step.gyro.clone()).collect::<Vec<_>>(),
        steps.iter().map(|step| step.gyro.clone()).collect::<Vec<_>>()
    );
}

/// Блок звука, как его получил поток приложения: метка, байты и момент часов сцены, когда чтение вернулось.
type Sound = (i64, Vec<u8>, i64);

/// Весь прогон с включённым «микрофоном»: поток звука — участник приложения, как поток записи.
fn run_with_microphone(scene: &Scene, label: &str, read_delay: Duration) -> (Vec<Step>, Vec<Sound>) {
    let driver = Driver::start(
        scene,
        label,
        &Run {
            read_delay,
            ..Run::default()
        },
    );
    driver.start_camera("2");
    let stop = Arc::new(AtomicBool::new(false));
    let (heard, sounds) = channel::<Sound>();
    let stop_microphone = Arc::clone(&stop);
    driver.on_app(move |app| {
        let service = app.rig.source.services().audio.expect("звук сцены");
        let spec = AudioCaptureSpec {
            sample_rate_hz: 8_000,
            ..AudioCaptureSpec::default()
        };
        let mut stream = service.open_stream(&spec).expect("поток звука");
        let time = app.rig.source.time();
        turns::spawn(std::thread::Builder::new().name("microphone".to_owned()), move || {
            let mut bytes = Vec::new();
            while !stop_microphone.load(Ordering::SeqCst) {
                let status = stream.read_chunk(&mut bytes).expect("чтение");
                if status.frames_read > 0 {
                    let now = time.boottime().expect("часы").as_nanos();
                    heard
                        .send((status.timestamp_boottime_ns, bytes.clone(), now))
                        .expect("тест слушает");
                }
            }
        })
        .expect("поток микрофона");
    });
    let steps = driver.play();
    stop.store(true, Ordering::SeqCst);
    // Чтению, начатому перед остановкой, нужно дойти до своего предела по часам сцены.
    driver
        .feed
        .advance_clock(BoottimeNanos::from_nanos(driver.now_ns() + 500 * MS));
    driver.settle();
    driver.finish();
    (steps, sounds.try_iter().collect())
}

#[test]
fn sound_on_driven_clock_is_the_same_in_every_run() {
    let scene = scene_with("stepped-sound", |plan| {
        plan.acts = plain(30);
        plan.with_audio = true;
    });

    let (fast_steps, fast) = run_with_microphone(&scene, "fast", Duration::ZERO);
    let (slow_steps, slow) = run_with_microphone(&scene, "slow", SLOW_DISK);

    assert_eq!(fast_steps, slow_steps);
    assert!(fast.len() >= 10, "звук идёт: блоков {}", fast.len());
    assert!(
        fast.iter().any(|(_, bytes, _)| bytes.iter().any(|&byte| byte != 0)),
        "звук сцены, а не тишина"
    );
    assert_eq!(fast, slow, "медленный диск изменил звук");
}

#[test]
fn holes_of_the_scene_stay_in_the_same_place() {
    let acts = vec![
        SyntheticAct::Frames(4),
        SyntheticAct::CameraLoss(NonZeroU32::new(3).expect("кадры")),
        SyntheticAct::Frames(4),
        SyntheticAct::Pause { steps: 12 },
        SyntheticAct::Frames(4),
    ];
    let scene = scene("stepped-holes", acts);
    let written = recorded(&scene.truth, SceneStream::Main);

    let (fast, fast_journal) = whole_run(&scene, "fast", Duration::ZERO);
    let (slow, slow_journal) = whole_run(&scene, "slow", SLOW_DISK);

    assert_eq!(fast, slow);
    assert_eq!(fast_journal, slow_journal);
    assert_eq!(delivered_indices(&fast).len(), written.len());
    // Метки внутри отрезков те же интервалы, что записаны: дыра осталась дырой там же.
    let delivered: Vec<i64> = fast.iter().map(|step| step.frames[0].timestamp_ns).collect();
    let recorded_times: Vec<i64> = fast.iter().map(|step| step.ordered.0.scene_ns).collect();
    let loss_at = 4;
    assert_eq!(
        delivered[loss_at] - delivered[loss_at - 1],
        recorded_times[loss_at] - recorded_times[loss_at - 1]
    );
    assert!(recorded_times[loss_at] - recorded_times[loss_at - 1] > 60 * MS);
    let gaps = lines(&fast_journal, "gap");
    assert_eq!(gaps.len(), 2, "потеря камеры и пауза записи: {gaps:?}");
}

#[test]
fn a_segment_is_played_exactly_once() {
    let scene = scene("stepped-segment", plain(20));
    let written = recorded(&scene.truth, SceneStream::Main);
    let driver = Driver::start(
        &scene,
        "segment",
        &Run {
            segment: MaterialSegment::Frames { first: 5, last: 11 },
            ..Run::default()
        },
    );
    driver.start_camera("2");

    let steps = driver.play();

    assert_eq!(delivered_indices(&steps), (5..=11).collect::<Vec<u64>>());
    assert_eq!(steps[0].frames[0].bytes, written_bytes(&written[5]));
    // Конец отрезка окончателен: ни витка, ни повторов.
    driver
        .feed
        .advance_clock(BoottimeNanos::from_nanos(driver.now_ns() + 1_000 * MS));
    driver.settle();
    assert_eq!(driver.feed.upcoming(), UpcomingFrame::Finished);
    assert!(driver.on_app(|app| app.take_frames()).is_empty());
    let journal = driver.finish();
    assert_eq!(lines(&journal, "frame").len(), 7);
}

#[test]
fn two_cameras_interleave_the_same_way_every_time() {
    let acts = vec![
        SyntheticAct::Frames(1),
        SyntheticAct::OpenSecondary,
        SyntheticAct::Frames(10),
    ];
    let scene = scene("stepped-two", acts);
    let run = |label: &str, read_delay: Duration| {
        let driver = Driver::start(
            &scene,
            label,
            &Run {
                read_delay,
                ..Run::default()
            },
        );
        driver.start_camera("2");
        driver.on_app(|app| {
            let generation = app.rig.next_generation();
            let ticket = app.rig.next_ticket();
            let SecondarySupport::Available(secondary) = app.rig.backend.secondary() else {
                panic!("вторая камера поддерживается")
            };
            secondary
                .open_secondary_device(&camera("1"), DeviceGeneration(2))
                .expect("вторая открылась");
            secondary
                .configure_secondary_session(&stream("1", 60), generation)
                .expect("вторая настроена");
            secondary
                .set_secondary_repeating_request(CaptureIntent::Preview, &auto_controls(), ticket)
                .expect("запрос");
        });
        let steps = driver.play();
        (steps, driver.finish())
    };

    let (fast, fast_journal) = run("fast", Duration::ZERO);
    let (slow, slow_journal) = run("slow", SLOW_DISK);

    assert_eq!(fast, slow);
    assert_eq!(fast_journal, slow_journal);
    let cameras: Vec<&str> = fast.iter().map(|step| step.ordered.1.as_str()).collect();
    assert_eq!(cameras.iter().filter(|camera| **camera == "2").count(), 11);
    assert!(
        cameras.iter().filter(|camera| **camera == "1").count() >= 9,
        "вторая камера играет рядом с основной: {cameras:?}"
    );
    assert!(
        cameras.windows(2).filter(|pair| pair[0] != pair[1]).count() >= 16,
        "камеры чередуются: {cameras:?}"
    );
}

#[test]
fn a_full_queue_is_no_room_and_a_stopped_camera_is_lost() {
    let scene = scene("stepped-room", plain(20));
    let driver = Driver::start(&scene, "room", &Run::default());
    driver.start_camera("2");

    // Приложение перестаёт забирать кадры: очередь видоискателя кончается.
    let mut delivered = Vec::new();
    let refused = loop {
        let (at, frame, _) = driver.next_due().expect("кадры есть");
        driver.feed.advance_clock(at);
        driver.settle();
        driver.feed.order_frame().expect("кадр ждёт");
        driver.settle();
        match driver.feed.last_order() {
            OrderOutcome::Delivered { .. } => delivered.push(frame.index),
            outcome => break (outcome, frame.index),
        }
        assert!(delivered.len() < 20, "очередь обязана кончиться");
    };
    assert_eq!(refused.0, OrderOutcome::NoRoom);
    assert_eq!(
        refused.1,
        delivered.len() as u64,
        "отказанный кадр — следующий по порядку"
    );

    driver.on_app(|app| app.take_frames());
    let step = driver.step().expect("после освобождения кадр идёт");
    assert_eq!(step.ordered.0.index, refused.1, "кадр без места не потерян");
    assert!(matches!(step.outcome, OrderOutcome::Delivered { .. }));

    // Камеру остановили между заказом и ходом потока подачи.
    let (at, _, _) = driver.next_due().expect("кадры есть");
    driver.feed.advance_clock(at);
    driver.settle();
    driver.feed.order_frame().expect("кадр ждёт");
    assert_eq!(driver.feed.last_order(), OrderOutcome::Pending);
    driver.on_app(|app| app.rig.backend.stop_repeating().expect("остановлено"));
    assert_eq!(driver.feed.last_order(), OrderOutcome::Lost);
    driver.finish();
}

#[test]
fn preparation_repeats_the_first_frame_and_the_material_starts_over() {
    let scene = scene("stepped-prepare", plain(12));
    let written = recorded(&scene.truth, SceneStream::Main);
    let run = |label: &str, preparation: usize| {
        let driver = Driver::start(
            &scene,
            label,
            &Run {
                segment: MaterialSegment::Frames { first: 3, last: 8 },
                ..Run::default()
            },
        );
        driver.feed.hold_before_material();
        driver.start_camera("2");
        let held: Vec<Step> = (0..preparation).map(|_| driver.step().expect("стоп-кадр")).collect();
        driver.feed.begin_material();
        let material = driver.play();
        driver.finish();
        (held, material)
    };

    let (held, material) = run("first", 5);
    let (_, again) = run("second", 5);

    assert!(
        held.iter()
            .all(|step| step.frames[0].bytes == written_bytes(&written[3]))
    );
    assert!(
        held.windows(2)
            .all(|pair| pair[1].frames[0].timestamp_ns > pair[0].frames[0].timestamp_ns),
        "метки стоп-кадра растут"
    );
    assert_eq!(delivered_indices(&material), (3..=8).collect::<Vec<u64>>());
    assert_eq!(material, again, "после подготовки прогоны совпадают");
}

#[test]
fn a_time_span_plays_exactly_the_frames_shot_in_it() {
    let scene = scene("stepped-span", plain(12));
    let written = recorded(&scene.truth, SceneStream::Main);
    let since_first = |index: usize| {
        let stamp = |index: usize| written[index].header.frame.sensor_timestamp.as_nanos();
        std::time::Duration::from_nanos(u64::try_from(stamp(index) - stamp(0)).expect("метки растут"))
    };
    let driver = Driver::start(
        &scene,
        "span",
        &Run {
            // Начало входит, конец — нет.
            segment: MaterialSegment::Span {
                from: since_first(4),
                to: since_first(9),
            },
            ..Run::default()
        },
    );
    driver.start_camera("2");
    let material = driver.play();
    driver.finish();
    assert_eq!(delivered_indices(&material), (4..=8).collect::<Vec<u64>>());

    let journal = scene.root.0.join("empty-span.jsonl");
    let source =
        open_scene_source(&VirtualDevicePlan::single(scene.directory()), config(&journal)).expect("сцена открывается");
    let nowhere = MaterialSegment::Span {
        from: std::time::Duration::from_secs(100),
        to: std::time::Duration::from_secs(200),
    };
    assert!(matches!(
        source.stepped_feed().expect("по шагам").take_control(nowhere),
        Err(TakeControlError::EmptySpan { .. })
    ));
}

#[test]
fn control_is_taken_only_before_the_application_and_only_inside_the_material() {
    let scene = scene("stepped-refusals", plain(6));
    let journal = scene.root.0.join("replay.jsonl");
    let source =
        open_scene_source(&VirtualDevicePlan::single(scene.directory()), config(&journal)).expect("сцена открывается");
    let feed = source.stepped_feed().expect("по шагам");
    assert_eq!(
        feed.take_control(MaterialSegment::Frames { first: 2, last: 6 }),
        Err(TakeControlError::SegmentOutOfRange {
            first: 2,
            last: 6,
            frames: 6
        })
    );
    assert_eq!(feed.upcoming(), UpcomingFrame::NotRequested);
    assert!(feed.order_frame().is_err(), "заказывать нечего");
    assert_eq!(feed.last_order(), OrderOutcome::NotOrdered);
    let _backend = source.backend(camera_source::SourceFrames {
        primary: every_frame_stream().producer(),
        secondary: every_frame_stream().producer(),
        memory: std::sync::Arc::new(playback_support::HeapMemory::default()),
    });
    assert_eq!(
        feed.take_control(MaterialSegment::Whole),
        Err(TakeControlError::AlreadyRunning)
    );
}

#[test]
fn a_frame_the_phone_dropped_reaches_no_viewfinder_and_moves_no_gyro() {
    const DROPPED: usize = 5;
    let scene = scene("stepped-phone-drop", plain(12));
    let frame_times: Vec<i64> = recorded(&scene.truth, SceneStream::Main)
        .iter()
        .map(|frame| frame.header.frame.sensor_timestamp.as_nanos())
        .collect();
    // Телефон отметил гироскоп у всех кадров, кроме вытесненного: его он не обрабатывал.
    let marks: Vec<(i64, &str, i64)> = frame_times
        .iter()
        .enumerate()
        .filter(|&(index, _)| index != DROPPED)
        .map(|(_, &sensor_ns)| (sensor_ns, "stabilizer", sensor_ns))
        .collect();
    let mut lines = delivery_lines(&marks);
    lines.push(serde_json::json!({
        "k": "event", "event": "frame_lost", "reason": "queue_overflow",
        "seq": DROPPED, "sensor_ns": frame_times[DROPPED],
    }));
    write_journal(&scene, r#"{"k":"header","schema":3,"pace_records":1}"#, &lines);

    let run = |label: &str, tempo: Tempo| {
        let driver = Driver::start(
            &scene,
            label,
            &Run {
                tempo,
                ..Run::default()
            },
        );
        driver.start_camera("2");
        let steps = driver.play();
        let report = driver.feed.phone_tempo_report();
        driver.finish();
        (steps, report)
    };
    let (even, even_report) = run("even", Tempo::Even);
    let (phone, phone_report) = run("phone", Tempo::Phone);

    assert_eq!(even_report, None);
    assert_eq!(phone_report.map(|report| report.frames_dropped), Some(1));
    for (index, (even, phone)) in even.iter().zip(&phone).enumerate() {
        assert!(matches!(phone.outcome, OrderOutcome::Delivered { .. }), "{index}");
        assert_eq!(even.frames.len(), 1, "кадр {index}");
        if index == DROPPED {
            assert_eq!(phone.frames, [], "вытесненный кадр приложению не выдаётся");
            assert_eq!(phone.gyro, [], "вытесненный кадр датчики не продвигает");
            assert_ne!(even.gyro, [], "а без темпа телефона продвинул бы");
        } else {
            assert_eq!(phone.frames, even.frames, "кадр {index} тот же");
        }
    }
    // Отсчёты не потеряны: следующий кадр отдаёт всё до своей отметки.
    let seen = |steps: &[Step]| -> Vec<i64> {
        steps[..=DROPPED + 1]
            .iter()
            .flat_map(|step| step.gyro.iter().map(|sample| sample.0))
            .collect()
    };
    assert_eq!(seen(&phone), seen(&even));
}

#[test]
fn a_scene_without_pace_records_refuses_the_phone_tempo() {
    let scene = scene("stepped-no-pace", plain(4));
    write_journal(&scene, r#"{"k":"header","schema":3}"#, &[]);
    let source = open_scene_source(
        &VirtualDevicePlan::single(scene.directory()),
        config(&scene.root.0.join("replay.jsonl")),
    )
    .expect("сцена открывается");
    let feed = source.stepped_feed().expect("по шагам");
    assert_eq!(
        feed.follow_phone_tempo().map(|_| ()),
        Err(PhoneTempoError::ControlNotTaken)
    );
    feed.take_control(MaterialSegment::Whole).expect("управление отдано");
    assert_eq!(feed.follow_phone_tempo().map(|_| ()), Err(PhoneTempoError::NotRecorded));
    assert_eq!(feed.phone_tempo_report(), None);
}
